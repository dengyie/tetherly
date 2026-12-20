<script lang="ts">
  import { onMount, untrack } from "svelte";
  import type {
    ActionHistoryEntry,
    AirPlayStatus,
    Device,
    DisplayVirtualStatus,
    LinkPath,
    LocalActionDto,
    MediaStateDto,
    PeerProfilePatch,
    RemoteActionDto,
  } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import type { Transport } from "../lib/transport/transport";
  import { deviceDisplayName, effectiveAlias, validateDisplayName } from "../lib/stores/devices";
  import { normalizeDialRequest, parsePairDialTargets, parsePairingUri } from "../lib/pairing";
  import { supportsPhoneMirror } from "../lib/remote/phoneMirror";
  import { openPhoneMirrorWindow } from "../lib/shell/bridge";
  import { pushToast, withAdminToast, withToast } from "../lib/ui/toast";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import EditableHeading from "../lib/ui/EditableHeading.svelte";
  import SideDrawer from "../lib/ui/SideDrawer.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import SegmentedControl from "../lib/ui/SegmentedControl.svelte";
  import StatusIndicator from "../lib/ui/StatusIndicator.svelte";

  let {
    list,
    api,
    transport = null,
    mediaStates = undefined,
    airplayEvent = undefined,
    onRemote,
    onOpenPairing,
    initialDeviceId = null,
    onDeviceConsumed,
  }: {
    list: Device[];
    api: Api;
    transport?: Transport | null;
    mediaStates?: Record<string, { peer_id: string; peer_alias?: string; state: Partial<MediaStateDto>; seq: number }>;
    airplayEvent?: { seq: number; payload: Partial<AirPlayStatus> } | null;
    onRemote?: (peerId: string) => void;
    onOpenPairing?: (tab?: "scan" | "dial") => void;
    initialDeviceId?: string | null;
    onDeviceConsumed?: () => void;
  } = $props();
  const trusted = $derived(list.filter((d) => d.trusted && !d.blocked));
  const untrusted = $derived(list.filter((d) => !d.trusted && !d.blocked));
  const blocked = $derived(list.filter((d) => d.blocked));

  let busyIds = $state(new Set<string>());
  let query = $state("");
  let statusFilter = $state("all");
  let lastProbe: Record<string, unknown> | null = $state(null);
  let dialTarget = $state("");
  let dialCandidateTargets = $state<string[]>([]);
  let dialPin = $state("");
  let dialPinEl: HTMLInputElement | undefined = $state();
  let dialBusy = $state(false);

  let airplay = $state<AirPlayStatus | null>(null);
  let airplayBusy = $state(false);
  let airplayNameDraft = $state("");
  let airplayBinaryPathDraft = $state("");
  let airplayNameSynced = $state(false);
  let airplayPathSynced = $state(false);

  let fetchedMediaByPeer = $state<Record<string, MediaStateDto | null>>({});
  let sseMediaByPeer = $state<Record<string, { state: Partial<MediaStateDto>; seq: number }>>({});
  let standaloneMediaSeq = 0;
  let mediaBusyPeer = $state<string | null>(null);
  const queriedMediaPeers = new Set<string>();

  let virtualDisplay = $state<DisplayVirtualStatus | null>(null);
  let virtualDisplayBusy = $state(false);
  let virtualDisplayEdge = $state("right");

  const onlineTrustedPeers = $derived(list.filter((d) => d.trusted && !d.blocked && d.online));
  let actionPeer = $state("");
  let remoteActionsList = $state<RemoteActionDto[]>([]);
  let localActionsList = $state<LocalActionDto[]>([]);
  let actionHistoryList = $state<ActionHistoryEntry[]>([]);
  let actionsBusy = $state(false);
  let newActionId = $state("");
  let newActionName = $state("");
  let newActionCmd = $state("");
  let newActionArgs = $state("");

  function isDesktopPeer(d: Device): boolean {
    if (supportsPhoneMirror(d)) return false;
    const ty = d.device_type?.toLowerCase() ?? "";
    return ty !== "phone" && ty !== "tablet";
  }

  async function refreshVirtualDisplay() {
    try {
      const st = await api.virtualDisplayStatus();
      if (st && typeof st.active === "boolean") virtualDisplay = st;
    } catch {
      // Optional endpoint.
    }
  }

  async function attachVirtualDisplayForPeer(d: Device) {
    if (virtualDisplayBusy) return;
    virtualDisplayBusy = true;
    try {
      await withToast(async () => {
        const res = await api.attachVirtualDisplay({ peer: d.id, edge: virtualDisplayEdge });
        await refreshVirtualDisplay();
        return res;
      }, `已向 ${deviceDisplayName(d)} 扩展虚拟屏幕`);
    } finally {
      virtualDisplayBusy = false;
    }
  }

  async function detachVirtualDisplaySession() {
    if (virtualDisplayBusy) return;
    virtualDisplayBusy = true;
    try {
      await withToast(async () => {
        const res = await api.detachVirtualDisplay({ reason: "user detached" });
        await refreshVirtualDisplay();
        return res;
      }, "已断开虚拟扩展屏幕");
    } finally {
      virtualDisplayBusy = false;
    }
  }

  async function refreshActionsPanel(forceRemote = false) {
    try {
      const [la, ah] = await Promise.all([
        api.localActions().catch(() => null),
        api.actionHistory().catch(() => null),
      ]);
      if (la && Array.isArray(la.actions)) localActionsList = la.actions;
      if (ah && Array.isArray(ah.results)) actionHistoryList = ah.results;
      if (actionPeer) {
        const ra = forceRemote
          ? await api.refreshRemoteActions({ peer: actionPeer }).catch(() => null)
          : await api.remoteActions(actionPeer).catch(() => null);
        if (ra && Array.isArray(ra.actions)) remoteActionsList = ra.actions;
      } else {
        remoteActionsList = [];
      }
    } catch {
      // Keep non-blocking when action endpoints are mocked away.
    }
  }

  async function triggerPeerAction(act: RemoteActionDto) {
    if (!actionPeer || actionsBusy) return;
    actionsBusy = true;
    try {
      await withToast(async () => {
        const rep = await api.triggerRemoteAction({ peer: actionPeer, action_id: act.id });
        await refreshActionsPanel(false);
        return rep;
      }, `已触发远端动作：${act.name}`);
    } finally {
      actionsBusy = false;
    }
  }

  async function addLocalActionEntry() {
    const id = newActionId.trim();
    const command = newActionCmd.trim();
    if (!id || !command || actionsBusy) return;
    const name = newActionName.trim() || id;
    const args = newActionArgs.trim() ? newActionArgs.trim().split(/\s+/) : [];
    actionsBusy = true;
    try {
      await withAdminToast(
        async () => {
          const rep = await api.addLocalAction({ id, name, command, args });
          if (rep && Array.isArray(rep.actions)) localActionsList = rep.actions;
          newActionId = "";
          newActionName = "";
          newActionCmd = "";
          newActionArgs = "";
          return rep;
        },
        `已添加本机动作：${name}`,
        "添加本机快捷键动作",
      );
    } finally {
      actionsBusy = false;
    }
  }

  async function removeLocalActionEntry(id: string) {
    if (actionsBusy) return;
    actionsBusy = true;
    try {
      await withAdminToast(
        async () => {
          const rep = await api.removeLocalAction(id);
          if (rep && Array.isArray(rep.actions)) localActionsList = rep.actions;
          return rep;
        },
        `已移除本机动作 ${id}`,
        "移除本机快捷键动作",
      );
    } finally {
      actionsBusy = false;
    }
  }

  $effect(() => {
    if (actionPeer && !onlineTrustedPeers.some((d) => d.id === actionPeer)) {
      actionPeer = onlineTrustedPeers[0]?.id ?? "";
    } else if (!actionPeer && onlineTrustedPeers.length > 0) {
      actionPeer = onlineTrustedPeers[0].id;
    }
  });

  $effect(() => {
    const peer = actionPeer;
    if (!peer) {
      remoteActionsList = [];
      return;
    }
    void api
      .remoteActions(peer)
      .then((ra) => {
        if (ra && Array.isArray(ra.actions) && actionPeer === peer) {
          remoteActionsList = ra.actions;
        }
      })
      .catch(() => {});
  });

  function applyAirplayStatus(st: AirPlayStatus) {
    airplay = st;
    if (!airplayNameSynced && typeof st.service_name === "string") {
      airplayNameDraft = st.service_name;
      airplayNameSynced = true;
    }
    if (!airplayPathSynced && typeof st.binary_path === "string" && st.binary_path) {
      airplayBinaryPathDraft = st.binary_path;
      airplayPathSynced = true;
    }
  }

  function applyAirplayEventPayload(payload: Partial<AirPlayStatus>) {
    applyAirplayStatus({
      available: Boolean(airplay?.available),
      running: false,
      service_name: airplayNameDraft.trim() || "Tetherly AirPlay",
      frames_rx: 0,
      width: 0,
      height: 0,
      ...airplay,
      ...payload,
    });
  }

  async function loadAirplay(syncName = false) {
    try {
      const st = await api.airplayStatus();
      if (syncName) {
        airplayNameSynced = false;
        airplayPathSynced = false;
      }
      applyAirplayStatus(st);
    } catch {
      // Keep non-blocking when sidecar endpoint is unavailable.
    }
  }

  onMount(() => {
    void loadAirplay(true);
    void refreshVirtualDisplay();
    void refreshActionsPanel(false);
  });

  let prevAirplayEventSeq = 0;
  $effect(() => {
    const ev = airplayEvent;
    if (!ev || ev.seq === prevAirplayEventSeq) return;
    prevAirplayEventSeq = ev.seq;
    applyAirplayEventPayload(ev.payload);
  });

  $effect(() => {
    if (airplayEvent !== undefined || !transport) return;
    let disposed = false;
    const unsub = transport.subscribe(
      null,
      (ev) => {
        if (disposed || ev.type !== "diagnostic" || !ev.data || typeof ev.data !== "object") return;
        const diag = ev.data as { kind?: unknown; payload?: unknown };
        const payload =
          diag.payload && typeof diag.payload === "object"
            ? (diag.payload as Record<string, unknown>)
            : null;
        if (!payload) return;
        if (diag.kind === "airplay_status") {
          applyAirplayEventPayload(payload as Partial<AirPlayStatus>);
        } else if (diag.kind === "media_state_changed") {
          const peerId = typeof payload.peer_id === "string" ? payload.peer_id : "";
          if (!peerId) return;
          standaloneMediaSeq += 1;
          sseMediaByPeer = {
            ...sseMediaByPeer,
            [peerId]: {
              seq: standaloneMediaSeq,
              state: {
                player_id: typeof payload.player_id === "string" ? payload.player_id : undefined,
                state: typeof payload.state === "string" ? payload.state : undefined,
                title: typeof payload.title === "string" ? payload.title : undefined,
                artist: typeof payload.artist === "string" ? payload.artist : undefined,
                volume_percent: typeof payload.volume_percent === "number" ? payload.volume_percent : undefined,
                muted: typeof payload.muted === "boolean" ? payload.muted : undefined,
                timestamp_ms: typeof payload.timestamp_ms === "number" ? payload.timestamp_ms : undefined,
              },
            },
          };
        }
      },
      () => {},
    );
    return () => {
      disposed = true;
      unsub();
    };
  });

  $effect(() => {
    if (typeof api.mediaState !== "function") return;
    for (const d of trusted) {
      if (!d.online || queriedMediaPeers.has(d.id)) continue;
      queriedMediaPeers.add(d.id);
      void api
        .mediaState(d.id)
        .then((rep) => {
          if (rep && rep.state && typeof rep.state === "object") {
            fetchedMediaByPeer = { ...fetchedMediaByPeer, [d.id]: rep.state };
          }
        })
        .catch(() => {});
    }
  });

  function mediaForPeer(peerId: string): Partial<MediaStateDto> | null {
    const base = fetchedMediaByPeer[peerId];
    const fromProp = mediaStates?.[peerId]?.state;
    const fromLocal = sseMediaByPeer[peerId]?.state;
    const overlay = fromProp ?? fromLocal;
    if (!base && !overlay) return null;
    return { ...(base ?? {}), ...(overlay ?? {}) };
  }

  async function sendPeerMedia(
    peerId: string,
    command: "play" | "pause" | "play_pause" | "prev" | "next" | "volume" | "toggle_mute",
    volume?: number,
  ) {
    if (mediaBusyPeer === peerId || typeof api.sendMediaCommand !== "function") return;
    mediaBusyPeer = peerId;
    try {
      const ok = await withToast(
        () => api.sendMediaCommand({ peer: peerId, command, ...(volume !== undefined ? { volume } : {}) }),
      );
      if (ok && typeof api.mediaState === "function") {
        const rep = await api.mediaState(peerId).catch(() => null);
        if (rep?.state) {
          fetchedMediaByPeer = { ...fetchedMediaByPeer, [peerId]: rep.state };
        }
      }
    } finally {
      mediaBusyPeer = null;
    }
  }

  async function handleStartAirplay() {
    if (airplayBusy) return;
    airplayBusy = true;
    try {
      const name = airplayNameDraft.trim();
      const binPath = airplayBinaryPathDraft.trim();
      await withToast(async () => {
        const st = await api.startAirplay({
          ...(name ? { service_name: name } : {}),
          ...(binPath ? { binary_path: binPath } : {}),
        });
        airplayNameSynced = false;
        airplayPathSynced = false;
        applyAirplayStatus(st);
      }, "AirPlay 2 接收器已启动");
    } finally {
      airplayBusy = false;
    }
  }

  async function handleStopAirplay() {
    if (airplayBusy) return;
    airplayBusy = true;
    try {
      await withToast(async () => {
        airplay = await api.stopAirplay();
      }, "AirPlay 2 接收器已停止");
    } finally {
      airplayBusy = false;
    }
  }

  const visibleTrusted = $derived.by(() => {
    const q = query.trim().toLowerCase();
    return trusted.filter((d) => {
      if (statusFilter === "online" && !d.online) return false;
      if (statusFilter === "offline" && d.online) return false;
      if (!q) return true;
      return (
        d.name.toLowerCase().includes(q) ||
        (effectiveAlias(d) ?? "").toLowerCase().includes(q) ||
        d.id.toLowerCase().includes(q) ||
        (d.addr ?? "").toLowerCase().includes(q)
      );
    });
  });

  let detailId: string | null = $state(null);
  const selectedDevice = $derived(detailId ? (list.find((d) => d.id === detailId) ?? null) : null);
  let aliasDraftId: string | null = null;
  let aliasEditing = $state(false);
  let groupDraft = $state("");
  let deviceTypeDraft = $state("other");
  let confirmForget: Device | null = $state(null);

  $effect(() => {
    if (initialDeviceId) {
      detailId = initialDeviceId;
      onDeviceConsumed?.();
    }
  });

  // Keyed solely on detailId change so periodic SSE RTT/status refreshes never overwrite user drafts.
  $effect(() => {
    const id = detailId;
    if (id !== aliasDraftId) {
      aliasDraftId = id;
      aliasEditing = false;
      lastProbe = null;
      const dev = id ? untrack(() => list.find((d) => d.id === id) ?? null) : null;
      groupDraft = dev?.group ?? "";
      deviceTypeDraft = dev?.device_type ?? "other";
    }
  });

  function handleDialTargetInput(raw: string) {
    const parsed = parsePairingUri(raw);
    if (!parsed) return;
    dialCandidateTargets = parsed.targets;
    dialTarget = parsed.primaryTarget || parsed.device_id || "";
    if (parsed.pin) {
      dialPin = parsed.pin;
    }
    pushToast("已解析配对链接，请核对地址与 PIN 后点击连接", "info");
  }

  async function submitDial() {
    const t = dialTarget.trim();
    if (!t || dialBusy) return;
    dialBusy = true;
    const parsedUri = parsePairingUri(t);
    const effectivePin = dialPin.trim() || parsedUri?.pin || "";
    let candidates: string[];
    if (parsedUri && parsedUri.targets.length > 0) {
      candidates = parsedUri.targets;
      dialCandidateTargets = parsedUri.targets;
    } else {
      const manualTargets = parsePairDialTargets(t);
      const baseTargets = manualTargets.length > 0 ? manualTargets : [t];
      candidates =
        baseTargets.length === 1 &&
        dialCandidateTargets.length > 1 &&
        baseTargets[0] === dialCandidateTargets[0]
          ? dialCandidateTargets
          : baseTargets;
    }
    let connectedTarget = candidates[0];
    try {
      const ok = await withToast(async () => {
        let lastError: unknown;
        for (const candidate of candidates) {
          const req = normalizeDialRequest(candidate, effectivePin);
          const label = req.addr ?? req.peer ?? candidate;
          try {
            const rep = await api.dial(req);
            connectedTarget = label;
            dialTarget = candidate;
            dialPin = "";
            return rep;
          } catch (err) {
            lastError = err;
          }
        }
        throw lastError instanceof Error ? lastError : new Error(String(lastError ?? "配对连接失败"));
      });
      if (ok) {
        pushToast(`已向 ${connectedTarget} 发起配对连接`, "success");
      }
    } finally {
      dialBusy = false;
    }
  }

  function fillDiscovered(d: Device) {
    dialCandidateTargets = [];
    dialTarget = d.addr ?? d.id;
    queueMicrotask(() => dialPinEl?.focus());
  }
  function setBusy(id: string, on: boolean) {
    const next = new Set(busyIds);
    if (on) next.add(id);
    else next.delete(id);
    busyIds = next;
  }
  async function run(id: string, op: () => Promise<unknown>, ok: string) {
    setBusy(id, true);
    try {
      await withToast(op, ok);
    } finally {
      setBusy(id, false);
    }
  }
  const connect = (d: Device) => run(d.id, () => api.connectDevice(d.id), `正在连接 ${deviceDisplayName(d)}…`);
  const disconnect = (d: Device) => run(d.id, () => api.disconnectDevice(d.id), `已断开 ${deviceDisplayName(d)}`);
  const ping = (d: Device) => run(d.id, () => api.pingDevice(d.id), `已发送 Ping 至 ${deviceDisplayName(d)}`);
  const probe = (d: Device) =>
    run(d.id, async () => {
      const rep = await api.probeDevice(d.id);
      lastProbe = rep;
      return rep;
    }, `已完成链路探测：${deviceDisplayName(d)}`);
  const attach = (d: Device) => run(d.id, () => api.attachInput({ peer: d.id }), `正在将键鼠切入 ${deviceDisplayName(d)}`);
  const block = (d: Device) => run(d.id, () => api.blockDevice(d.id), `已屏蔽 ${deviceDisplayName(d)}`);
  const unblock = (d: Device) => run(d.id, () => api.unblockDevice(d.id), `已解除屏蔽 ${deviceDisplayName(d)}`);
  const forgetConfirmed = async () => {
    if (!confirmForget) return;
    const target = confirmForget;
    confirmForget = null;
    if (detailId === target.id) detailId = null;
    await run(target.id, () => api.forgetDevice(target.id), `已忘记 ${deviceDisplayName(target)}`);
  };
  async function commitAlias(d: Device, rawNext: string) {
    const trimmed = rawNext.trim();
    if (trimmed.length > 0) {
      const err = validateDisplayName(trimmed);
      if (err) {
        pushToast(err, "error");
        throw new Error(err);
      }
    }
    const currentAlias = effectiveAlias(d);
    const clearToDefault = trimmed.length === 0 || trimmed === d.name;
    if (clearToDefault && !currentAlias) return;
    if (!clearToDefault && trimmed === currentAlias) return;
    setBusy(d.id, true);
    try {
      await api.patchDevice(d.id, { alias: clearToDefault ? "" : trimmed });
      pushToast(clearToDefault ? "已清除设备备注" : `已更新备注为 ${trimmed}`, "success");
    } catch (e) {
      pushToast(e instanceof Error ? e.message : String(e), "error");
      throw e;
    } finally {
      setBusy(d.id, false);
    }
  }
  const DEVICE_TYPES: ReadonlyArray<{ value: string; label: string }> = [
    { value: "desktop", label: "桌面主机" },
    { value: "laptop", label: "笔记本" },
    { value: "phone", label: "手机" },
    { value: "tablet", label: "平板" },
    { value: "server", label: "服务器" },
    { value: "cloud", label: "云主机" },
    { value: "other", label: "其他" },
  ];
  const saveProfile = (d: Device) => {
    const group = groupDraft.trim() || null;
    const patch: PeerProfilePatch = {
      device_type: deviceTypeDraft || "other",
      group,
    };
    void run(d.id, () => api.patchProfile(d.id, patch), "设备档案已更新");
  };
  function parseProbeSummary(probeRep: Record<string, unknown>, dev: Device) {
    const rawAddr =
      (typeof probeRep.addr === "string" && probeRep.addr) ||
      (typeof probeRep.ip === "string" && probeRep.ip) ||
      dev.addr ||
      "";
    let ip = typeof probeRep.ip === "string" ? probeRep.ip : "";
    let port: string | number =
      typeof probeRep.port === "number" || typeof probeRep.port === "string" ? probeRep.port : "";
    if (!ip && rawAddr) {
      const idx = rawAddr.lastIndexOf(":");
      if (idx > 0 && !rawAddr.endsWith("]")) {
        ip = rawAddr.slice(0, idx);
        if (!port) port = rawAddr.slice(idx + 1);
      } else {
        ip = rawAddr;
      }
    }
    const rtt =
      typeof probeRep.avg_rtt_ms === "number"
        ? `${probeRep.avg_rtt_ms.toFixed(1)} ms`
        : typeof probeRep.rtt_ms === "number"
          ? `${probeRep.rtt_ms} ms`
          : dev.rtt_ms != null
            ? `${dev.rtt_ms} ms`
            : "—";
    const reachable =
      typeof probeRep.reachable === "boolean"
        ? probeRep.reachable
        : typeof probeRep.ok === "boolean"
          ? probeRep.ok
          : typeof probeRep.recv_count === "number"
            ? probeRep.recv_count > 0
            : dev.online;
    const grade = typeof probeRep.grade === "string" ? probeRep.grade : null;
    const lossPct =
      typeof probeRep.packet_loss_rate === "number" ? `${Math.round(probeRep.packet_loss_rate * 100)}%` : null;
    return {
      ip: ip || "—",
      port: port ? String(port) : "—",
      rtt,
      reachable,
      grade,
      lossPct,
    };
  }

  const CAP_LABEL: Record<string, string> = {
    draghop: "跨屏拖拽 draghop",
    roam: "键鼠漫游",
    input: "键鼠控制",
    clipboard: "剪贴板",
    clip: "剪贴板",
    files: "文件传输",
    file: "文件传输",
    screen: "屏幕流",
    notify: "通知",
    handoff: "接力",
  };
  const capLabel = (c: string) => CAP_LABEL[c.toLowerCase()] ?? c;
  const PATH_LABEL: Record<LinkPath, string> = {
    lan: "局域网",
    overlay: "Overlay",
    relay: "中继",
  };
  const pathLabel = (p: LinkPath | null | undefined) => (p ? (PATH_LABEL[p] ?? p) : "");
  const pathBadgeClass = (p: LinkPath | null | undefined) =>
    p === "relay" ? "badge-accent" : p === "overlay" ? "badge-ok" : "";
  const platformIcon = (p: string | null) =>
    p === "macos" ? "apple" : p === "windows" ? "windows" : p === "android" || p === "ios" ? "smartphone" : "desktop";
</script>

<PageHeader subtitle="配对新设备，或管理已配对设备的连接、能力探测、屏蔽与移除" />

<div class="list-title">配对新设备</div>
<div class="list">
  <div class="row flex-wrap gap-2.5">
    <span class="ic lg"><Icon name="qr-code" size={16} /></span>
    <div class="main min-w-[180px]">
      <div class="name">手机扫码 / 被动配对</div>
      <div class="sub">展示本机配对二维码与 8 位 PIN，供手机或另一台电脑直接配对。</div>
    </div>
    <div class="acts flex-wrap">
      <button
        type="button"
        class="btn btn-sm btn-primary"
        data-testid="devices-open-pair-qr"
        onclick={() => onOpenPairing?.("scan")}
      >
        <Icon name="qr-code" size={13} />展示配对二维码
      </button>
    </div>
  </div>
  <form
    class="row flex-wrap gap-2.5"
    onsubmit={(e) => {
      e.preventDefault();
      void submitDial();
    }}
  >
    <span class="ic lg"><Icon name="link" size={16} /></span>
    <div class="main min-w-[180px]">
      <div class="name">主动拨号配对</div>
      <div class="sub">输入对端局域网 / EasyTier 地址、8 位 PIN，或直接粘贴 tetherly://pair 配对链接。</div>
    </div>
    <div class="acts flex-wrap">
      <input
        aria-label="对端地址或设备 ID"
        class="input w-48 mono"
        bind:value={dialTarget}
        oninput={(e) => handleDialTargetInput((e.currentTarget as HTMLInputElement).value)}
        disabled={dialBusy}
        placeholder="IP:45717、设备名或配对链接"
      />
      <input
        bind:this={dialPinEl}
        aria-label="配对 PIN 码"
        class="input w-32 mono"
        bind:value={dialPin}
        maxlength={16}
        disabled={dialBusy}
        placeholder="8 位 PIN"
      />
      <button type="submit" class="btn btn-sm btn-primary" disabled={dialBusy || !dialTarget.trim()}>
        <Icon name="link" size={13} />配对连接
      </button>
    </div>
  </form>
</div>

<div class="list-title">
  AirPlay 2 接收器（iOS 镜像）
  <span class="acts">
    <button type="button" class="btn btn-sm" disabled={airplayBusy} onclick={() => void loadAirplay(false)}>
      <Icon name="refresh" size={12} />刷新状态
    </button>
  </span>
</div>
<div class="list" data-testid="airplay-receiver-card">
  {#if !airplay}
    <div class="empty">正在检测 AirPlay 接收器状态…</div>
  {:else}
    {@const binaryFound = Boolean(airplay.available)}
    {@const isRunning = Boolean(airplay.running)}
    {@const resolution = airplay.width > 0 && airplay.height > 0 ? `${airplay.width}×${airplay.height}` : "—"}
    <div class="row flex-wrap gap-2">
      <span class="ic lg"><Icon name="apple" size={16} /></span>
      <div class="main min-w-[200px]">
        <div class="name flex flex-wrap items-center gap-2">
          <span>uxplay 镜像接收器</span>
          <span class="badge {binaryFound ? 'badge-ok' : 'badge-warn'}">
            {binaryFound ? "已检测到 uxplay" : "未检测到 uxplay"}
          </span>
          <span class="badge {isRunning ? 'badge-ok' : ''}">
            {isRunning ? "运行中" : "未启动"}
          </span>
        </div>
        <div class="sub flex flex-wrap items-center gap-x-3 gap-y-0.5 mt-0.5">
          <span>广播名：<span class="mono">{airplay.service_name || "Tetherly AirPlay"}</span></span>
          <span>端口：<span class="mono">{airplay.rtp_port ?? "—"}</span></span>
          <span>分辨率：<span class="mono">{resolution}</span></span>
          <span>接收帧：<span class="mono">{airplay.frames_rx ?? 0}</span></span>
        </div>
        {#if airplay.binary_path}
          <div class="sub mono text-[11px] truncate">{airplay.binary_path}</div>
        {/if}
      </div>
      <div class="acts flex-wrap">
        {#if !isRunning}
          <input
            aria-label="AirPlay 广播名称"
            class="input w-40"
            bind:value={airplayNameDraft}
            disabled={airplayBusy}
            placeholder="Tetherly AirPlay"
          />
          <input
            aria-label="uxplay 可执行文件路径"
            class="input w-48 mono"
            bind:value={airplayBinaryPathDraft}
            disabled={airplayBusy}
            placeholder="可选：uxplay 路径"
          />
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={airplayBusy || (!binaryFound && !airplayBinaryPathDraft.trim())}
            onclick={() => void handleStartAirplay()}
          >
            <Icon name="play" size={12} />启动 AirPlay
          </button>
        {:else}
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={airplayBusy}
            onclick={() =>
              void openPhoneMirrorWindow({
                peerId: "airplay",
                peerName: airplay?.service_name || "AirPlay 2",
                width: airplay && airplay.width > 0 ? airplay.width : undefined,
                height: airplay && airplay.height > 0 ? airplay.height : undefined,
                autoAttach: true,
              })}
          >
            <Icon name="smartphone" size={12} />打开投屏小窗
          </button>
          <button type="button" class="btn btn-sm btn-danger" disabled={airplayBusy} onclick={() => void handleStopAirplay()}>
            <Icon name="square" size={12} />停止 AirPlay
          </button>
        {/if}
      </div>
    </div>

    {#if !binaryFound}
      <div class="row">
        <span class="ic text-[var(--warn)]"><Icon name="info" size={15} /></span>
        <div class="main">
          <div class="name">安装提示</div>
          <div class="sub">
            未找到 <span class="mono">uxplay-mini</span> / <span class="mono">uxplay</span> 可执行文件。安装并加入系统 <span class="mono">PATH</span> 后，iPhone/iPad 可通过控制中心「屏幕镜像」免装 App 投屏至本机；不会影响其他设备功能。
          </div>
        </div>
      </div>
    {/if}

    {#if airplay.last_error}
      <div class="row" role="alert">
        <span class="ic text-[var(--err)]"><Icon name="alert-triangle" size={15} /></span>
        <div class="main">
          <div class="name text-[var(--err)]">AirPlay 异常</div>
          <div class="sub break-all text-[var(--err)]">{airplay.last_error}</div>
        </div>
      </div>
    {/if}
  {/if}
</div>

{#if untrusted.length > 0}
  <div class="list-title">附近待配对设备 <span class="acts dim">{untrusted.length}</span></div>
  <div class="list">
    {#each untrusted as d (d.id)}
      <div class="row hov flex-wrap">
        <span class="ic lg"><Icon name={platformIcon(d.platform)} size={16} /></span>
        <div class="main">
          <div class="name">{d.name}</div>
          <div class="sub">{d.platform ?? "?"}{d.addr ? ` · ${d.addr}` : ` · ${d.id}`}</div>
        </div>
        <div class="acts">
          <button type="button" class="btn btn-sm" onclick={() => fillDiscovered(d)}>填入地址</button>
        </div>
      </div>
    {/each}
  </div>
{/if}

<div class="list-title">已配对 <span class="acts dim">{visibleTrusted.length} / {trusted.length}</span></div>
<div class="flex flex-wrap items-center gap-2">
  <div class="relative flex items-center flex-1 min-w-[180px]">
    <span class="pointer-events-none absolute left-2.5 text-[var(--muted)] inline-flex"><Icon name="search" size={13} /></span>
    <input class="input w-full pl-7" bind:value={query} placeholder="按设备名、别名、地址过滤…" aria-label="过滤已配对设备" />
  </div>
  <SegmentedControl
    size="sm"
    bind:value={statusFilter}
    ariaLabel="在线状态过滤"
    options={[
      { value: "all", label: "全部", badge: trusted.length },
      { value: "online", label: "在线", badge: trusted.filter((d) => d.online).length },
      { value: "offline", label: "离线", badge: trusted.filter((d) => !d.online).length },
    ]}
  />
</div>
<div class="list">
  {#if trusted.length === 0}
    <EmptyState icon="link" title="还没有已配对设备" description="点击上方「展示配对二维码」用手机扫码，或输入对端 IP 与 PIN 完成配对。" />
  {:else if visibleTrusted.length === 0}
    <EmptyState compact icon="search" title="没有匹配的设备" description="请调整筛选条件。" />
  {:else}
    {#each visibleTrusted as d (d.id)}
      <div class="row hov flex-wrap">
        <span class="ic lg"><Icon name={platformIcon(d.platform)} size={16} /></span>
        <div class="main cursor-pointer" role="button" tabindex="0" onclick={() => (detailId = d.id)} onkeydown={(e) => e.key === "Enter" && (detailId = d.id)}>
          <div class="flex items-center gap-2.5">
            <span class="name">{deviceDisplayName(d)}</span>
            {#if effectiveAlias(d) && effectiveAlias(d) !== d.name}
              <span class="dim text-[11px]">({d.name})</span>
            {/if}
            <StatusIndicator status={d.online ? "online" : "offline"} label={d.online ? "在线" : "离线"} pingMs={d.online ? d.rtt_ms : null} />
          </div>
          <div class="sub flex flex-wrap items-center gap-1.5">
            <span>{d.platform ?? "?"}</span>
            {#if d.online && d.path}<span class="badge {pathBadgeClass(d.path)}">{pathLabel(d.path)}</span>{/if}
            {#if d.group}<span class="badge">{d.group}</span>{/if}
            {#each d.caps as c (c)}<span class="badge {c === 'draghop' ? 'badge-accent' : ''}">{capLabel(c)}</span>{/each}
          </div>
        </div>
        <div class="acts flex-wrap">
          {#if !d.online}
            <button type="button" class="btn btn-sm btn-primary" disabled={busyIds.has(d.id)} onclick={() => connect(d)}>连接</button>
          {:else}
            <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => ping(d)}>Ping</button>
            <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => attach(d)}>切入键鼠</button>
            {#if supportsPhoneMirror(d)}
              <button
                type="button"
                class="btn btn-sm btn-primary"
                disabled={busyIds.has(d.id)}
                onclick={() => void openPhoneMirrorWindow({ peerId: d.id, peerName: deviceDisplayName(d), autoAttach: false })}
              >
                <Icon name="smartphone" size={14} />手机小窗
              </button>
            {/if}
            {#if onRemote}
              <button type="button" class="btn btn-sm btn-primary" disabled={busyIds.has(d.id)} onclick={() => onRemote(d.id)}>远程桌面</button>
            {/if}
            {#if isDesktopPeer(d)}
              {#if virtualDisplay?.active && virtualDisplay.session?.peer_id === d.id}
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  data-testid="device-virtual-display-btn"
                  disabled={virtualDisplayBusy}
                  onclick={() => void detachVirtualDisplaySession()}
                >断开虚拟屏</button>
              {:else}
                <button
                  type="button"
                  class="btn btn-sm"
                  data-testid="device-virtual-display-btn"
                  disabled={virtualDisplayBusy}
                  onclick={() => void attachVirtualDisplayForPeer(d)}
                >扩展虚拟屏</button>
              {/if}
            {/if}
            <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => disconnect(d)}>断开</button>
          {/if}
          <button type="button" class="btn btn-sm" onclick={() => (detailId = d.id)}>详情</button>
          <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => block(d)}>屏蔽</button>
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyIds.has(d.id)} onclick={() => (confirmForget = d)}>忘记</button>
        </div>
        {#if d.online}
          {@const ms = mediaForPeer(d.id)}
          {#if ms}
            {@const isPlaying = ms.state === "playing"}
            {@const curVol = typeof ms.volume_percent === "number" ? ms.volume_percent : 50}
            <div
              class="mt-1.5 flex w-full flex-wrap items-center justify-between gap-2 border-t border-[var(--line-2)] pt-1.5 text-[11.5px]"
              data-testid="device-media-bar"
            >
              <div class="flex min-w-0 flex-1 items-center gap-1.5">
                <span class="badge {isPlaying ? 'badge-ok' : ''} shrink-0">
                  {isPlaying ? "播放中" : ms.state === "paused" ? "已暂停" : "已停止"}
                </span>
                <span class="truncate font-medium text-[var(--fg)]">
                  {ms.title ? (ms.artist ? `${ms.title} — ${ms.artist}` : ms.title) : "正在播放媒体"}
                </span>
                <span class="mono shrink-0 text-[var(--muted)]">
                  {ms.muted ? "静音" : `${curVol}%`}
                </span>
              </div>
              <div class="flex shrink-0 items-center gap-1">
                <button
                  type="button"
                  class="icon"
                  aria-label="上一曲 {deviceDisplayName(d)}"
                  title="上一曲"
                  disabled={mediaBusyPeer === d.id}
                  onclick={() => void sendPeerMedia(d.id, "prev")}
                ><Icon name="chevron-left" size={13} /></button>
                <button
                  type="button"
                  class="icon"
                  aria-label="{isPlaying ? '暂停' : '播放'} {deviceDisplayName(d)}"
                  title={isPlaying ? "暂停" : "播放"}
                  disabled={mediaBusyPeer === d.id}
                  onclick={() => void sendPeerMedia(d.id, "play_pause")}
                ><Icon name={isPlaying ? "pause" : "play"} size={13} /></button>
                <button
                  type="button"
                  class="icon"
                  aria-label="下一曲 {deviceDisplayName(d)}"
                  title="下一曲"
                  disabled={mediaBusyPeer === d.id}
                  onclick={() => void sendPeerMedia(d.id, "next")}
                ><Icon name="chevron-right" size={13} /></button>
                <button
                  type="button"
                  class="icon"
                  aria-label="降低音量 {deviceDisplayName(d)}"
                  title="音量 -"
                  disabled={mediaBusyPeer === d.id}
                  onclick={() => void sendPeerMedia(d.id, "volume", Math.max(0, curVol - 10))}
                ><Icon name="volume-down" size={13} /></button>
                <button
                  type="button"
                  class="icon"
                  aria-label="提高音量 {deviceDisplayName(d)}"
                  title="音量 +"
                  disabled={mediaBusyPeer === d.id}
                  onclick={() => void sendPeerMedia(d.id, "volume", Math.min(100, curVol + 10))}
                ><Icon name="volume-up" size={13} /></button>
                <button
                  type="button"
                  class="icon {ms.muted ? 'text-[var(--err)]' : ''}"
                  aria-label="静音切换 {deviceDisplayName(d)}"
                  title={ms.muted ? "取消静音" : "静音"}
                  disabled={mediaBusyPeer === d.id}
                  onclick={() => void sendPeerMedia(d.id, "toggle_mute")}
                ><Icon name="ban" size={13} /></button>
              </div>
            </div>
          {/if}
        {/if}
      </div>
    {/each}
  {/if}
</div>

{#if blocked.length > 0}
  <div class="list-title">已屏蔽 <span class="acts dim">{blocked.length}</span></div>
  <div class="list">
    {#each blocked as d (d.id)}
      <div class="row hov">
        <span class="ic lg"><Icon name="shield-off" size={15} /></span>
        <div class="main">
          <div class="name">{deviceDisplayName(d)}</div>
          {#if d.block_reason}<div class="sub">{d.block_reason}</div>{/if}
        </div>
        <button type="button" class="btn btn-sm" disabled={busyIds.has(d.id)} onclick={() => unblock(d)}>解除屏蔽</button>
      </div>
    {/each}
  </div>
{/if}

<div class="list-title">
  远程动作与扩展显示
  <span class="acts flex items-center gap-1.5">
    <select class="field" aria-label="扩展屏方向" bind:value={virtualDisplayEdge}>
      <option value="right">右侧扩展</option>
      <option value="left">左侧扩展</option>
      <option value="top">上方扩展</option>
      <option value="bottom">下方扩展</option>
    </select>
    {#if virtualDisplay?.active}
      <button type="button" class="btn btn-sm btn-danger" disabled={virtualDisplayBusy} onclick={() => void detachVirtualDisplaySession()}>
        断开虚拟屏
      </button>
    {/if}
  </span>
</div>
<div class="list" data-testid="remote-actions-panel">
  <div class="row flex-wrap gap-2">
    <span class="ic lg"><Icon name="zap" size={15} /></span>
    <div class="main min-w-[160px]">
      <div class="name">触发对端预设动作</div>
      <div class="sub">选择在线设备后刷新并触发对方暴露的快捷命令</div>
    </div>
    <div class="acts flex-wrap">
      <select class="field" aria-label="动作目标设备" bind:value={actionPeer}>
        <option value="">选择在线设备…</option>
        {#each onlineTrustedPeers as d (d.id)}
          <option value={d.id}>{deviceDisplayName(d)}</option>
        {/each}
      </select>
      <button
        type="button"
        class="btn btn-sm"
        data-testid="refresh-remote-actions-btn"
        disabled={!actionPeer || actionsBusy}
        onclick={() => void refreshActionsPanel(true)}
      >
        <Icon name="refresh" size={12} />刷新远端动作
      </button>
    </div>
  </div>
  {#if remoteActionsList.length > 0}
    <div class="row flex-wrap gap-2" data-testid="remote-actions-list">
      {#each remoteActionsList as act (act.id)}
        <button
          type="button"
          class="btn btn-sm btn-primary"
          disabled={actionsBusy}
          title={act.description ?? act.id}
          onclick={() => void triggerPeerAction(act)}
        >
          <Icon name="zap" size={12} />{act.name}
        </button>
      {/each}
    </div>
  {:else if actionPeer}
    <div class="row text-xs text-[var(--muted)]">当前设备暂无可用远端动作（可点击「刷新远端动作」）</div>
  {/if}

  <form
    class="row flex-wrap gap-2 border-t border-[var(--line-2)]"
    onsubmit={(e) => {
      e.preventDefault();
      void addLocalActionEntry();
    }}
  >
    <input class="input w-28" aria-label="本机动作 ID" placeholder="动作 ID" bind:value={newActionId} disabled={actionsBusy} />
    <input class="input w-32" aria-label="本机动作名称" placeholder="显示名称" bind:value={newActionName} disabled={actionsBusy} />
    <input class="input mono flex-1 min-w-[140px]" aria-label="本机动作命令" placeholder="可执行命令" bind:value={newActionCmd} disabled={actionsBusy} />
    <input class="input mono w-36" aria-label="本机动作参数" placeholder="空格分隔参数" bind:value={newActionArgs} disabled={actionsBusy} />
    <button type="submit" class="btn btn-sm btn-primary" disabled={actionsBusy || !newActionId.trim() || !newActionCmd.trim()}>添加本机动作</button>
  </form>

  {#if localActionsList.length > 0}
    {#each localActionsList as la (la.id)}
      <div class="row compact hov" data-testid="local-action-row">
        <div class="main min-w-0">
          <div class="name truncate">{la.name} <span class="mono text-[11px] text-[var(--muted)]">({la.id})</span></div>
          <div class="sub mono truncate">{la.command} {la.args.join(" ")}</div>
        </div>
        <button type="button" class="btn btn-sm btn-text btn-danger" disabled={actionsBusy} onclick={() => void removeLocalActionEntry(la.id)}>移除</button>
      </div>
    {/each}
  {/if}

  {#if actionHistoryList.length > 0}
    <div class="row flex-col items-stretch gap-1 border-t border-[var(--line-2)]">
      <div class="text-[11px] font-medium text-[var(--muted)]">最近动作执行记录 ({actionHistoryList.length})</div>
      {#each actionHistoryList.slice(0, 3) as h (h.trigger_id)}
        <div class="flex items-center justify-between gap-2 text-xs">
          <span class="mono truncate">{h.action_id}</span>
          <span class="badge {h.success ? 'badge-ok' : 'badge-err'}">{h.success ? `${h.duration_ms}ms` : "失败"}</span>
        </div>
      {/each}
    </div>
  {/if}
</div>

<SideDrawer open={!!selectedDevice} title={(selectedDevice && deviceDisplayName(selectedDevice)) || "设备详情"} description={selectedDevice?.id ?? ""} onclose={() => (detailId = null)}>
  {#if selectedDevice}
    <div class="flex flex-col gap-3">
      <div class="list">
        <div class="row compact"><div class="main name">平台 / 类型</div><span class="val">{selectedDevice.platform} · {selectedDevice.device_type}</span></div>
        <div class="row compact"><div class="main name">地址</div><span class="val mono">{selectedDevice.addr ?? "—"}</span></div>
        <div class="row compact"><div class="main name">传输路径</div><span class="val">{selectedDevice.path ? pathLabel(selectedDevice.path) : "—"}</span></div>
        <div class="row compact"><div class="main name">往返延迟</div><span class="val mono">{selectedDevice.rtt_ms != null ? `${selectedDevice.rtt_ms} ms` : "—"}</span></div>
      </div>

      <div class="list">
        <div class="row compact gap-3">
          <span class="text-[12px] text-[var(--muted)] shrink-0">备注名</span>
          <div class="min-w-0 flex-1">
            <EditableHeading
              size="sm"
              value={effectiveAlias(selectedDevice) ?? selectedDevice.name}
              displayValue={deviceDisplayName(selectedDevice)}
              placeholder="设备备注名（留空可清除）"
              title="点击修改设备备注名"
              ariaLabel="设备备注名"
              disabled={busyIds.has(selectedDevice.id)}
              busy={busyIds.has(selectedDevice.id)}
              allowEmpty={true}
              showControls={true}
              bind:editing={aliasEditing}
              onCommit={(next) => commitAlias(selectedDevice, next)}
            />
          </div>
        </div>
      </div>

      <form class="list" onsubmit={(e) => { e.preventDefault(); saveProfile(selectedDevice); }}>
        <div class="row compact gap-2">
          <label class="text-[12px] text-[var(--muted)] shrink-0" for="profile-group">分组</label>
          <input id="profile-group" class="input flex-1 min-w-0" bind:value={groupDraft} placeholder="例如 office / lab" aria-label="设备分组" />
        </div>
        <div class="row compact gap-2">
          <label class="text-[12px] text-[var(--muted)] shrink-0" for="profile-type">类型</label>
          <select id="profile-type" class="field flex-1" bind:value={deviceTypeDraft} aria-label="设备类型">
            {#each DEVICE_TYPES as dt (dt.value)}
              <option value={dt.value}>{dt.label}</option>
            {/each}
          </select>
          <button type="submit" class="btn btn-sm" disabled={busyIds.has(selectedDevice.id)}>保存档案</button>
        </div>
      </form>

      <div>
        <div class="mb-1 text-[11px] font-medium text-[var(--muted)]">声明能力</div>
        <div class="flex flex-wrap gap-1.5">
          {#if selectedDevice.caps.length === 0}
            <span class="dim">暂无能力标签</span>
          {:else}
            {#each selectedDevice.caps as c (c)}
              <span class="badge {c === 'draghop' ? 'badge-accent' : ''}">{capLabel(c)}</span>
            {/each}
          {/if}
        </div>
      </div>

      {#if lastProbe}
        {@const ps = parseProbeSummary(lastProbe, selectedDevice)}
        <div class="list" data-testid="probe-summary">
          <div class="row compact">
            <div class="main name">最近探测结果</div>
            <span class="badge {ps.reachable ? 'badge-ok' : 'badge-err'}">{ps.reachable ? "可达" : "不可达"}</span>
          </div>
          <div class="row compact"><div class="main name">目标 IP</div><span class="val mono">{ps.ip}</span></div>
          <div class="row compact"><div class="main name">端口</div><span class="val mono">{ps.port}</span></div>
          <div class="row compact"><div class="main name">往返延迟 (RTT)</div><span class="val mono">{ps.rtt}</span></div>
          {#if ps.grade || ps.lossPct}
            <div class="row compact">
              <div class="main name">链路质量</div>
              <span class="val mono">{[ps.grade, ps.lossPct ? `丢包 ${ps.lossPct}` : ""].filter(Boolean).join(" · ")}</span>
            </div>
          {/if}
        </div>
      {/if}
    </div>
  {/if}
  {#snippet footer()}
    {#if selectedDevice}
      <div class="flex flex-wrap justify-between gap-2">
        <div class="flex flex-wrap gap-2">
          {#if selectedDevice.online && onRemote}
            <button
              type="button"
              class="btn btn-sm btn-primary"
              onclick={() => {
                const pid = selectedDevice.id;
                detailId = null;
                onRemote(pid);
              }}
            >
              <Icon name="desktop" size={12} />远程桌面
            </button>
          {/if}
          <button type="button" class="btn btn-sm" disabled={busyIds.has(selectedDevice.id) || !selectedDevice.online} onclick={() => probe(selectedDevice)}>
            <Icon name="activity" size={12} />探测链路质量
          </button>
        </div>
        <button type="button" class="btn btn-sm btn-danger" onclick={() => (confirmForget = selectedDevice)}>
          <Icon name="trash" size={12} />移除设备
        </button>
      </div>
    {/if}
  {/snippet}
</SideDrawer>

<ConfirmDialog
  open={!!confirmForget}
  title="确认忘记设备？"
  description={confirmForget ? `将移除对 ${deviceDisplayName(confirmForget)} 的信任与拓扑邻接记录，后续需重新配对。` : ""}
  confirmText="移除设备"
  tone="danger"
  onconfirm={() => void forgetConfirmed()}
  oncancel={() => (confirmForget = null)}
/>
