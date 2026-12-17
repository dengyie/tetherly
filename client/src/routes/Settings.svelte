<script lang="ts">
  import { onMount } from "svelte";
  import type {
    AutoAcceptPolicyDto,
    ClipPolicyDto,
    Device,
    GestureMapDto,
    HandoffPolicyDto,
    HotkeysConfigDto,
    MediaPolicyDto,
    NotifyConfigReportDto,
    NotifyDndMode,
    PeerHotkeyBindingDto,
    RelayConfigPatch,
    RelayStatus,
    Settings,
    UpdateStatus,
  } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { openExternalUrl } from "../lib/shell/bridge";
  import type { Transport } from "../lib/transport/transport";
  import {
    TauriTransport,
    getShellPrefs,
    isTauri,
    setShellPrefs,
    type ShellPrefs,
    type TrayClickAction,
  } from "../lib/transport/tauri";
  import { deviceDisplayName, validateDisplayName } from "../lib/stores/devices";
  import {
    classifyRelayEndpoint,
    hasRelayTokenConfigured,
    normalizeRelayAddrForSave,
    toggleRelayTlsAddr,
  } from "../lib/relay";
  import { isUpdateTerminalTransition, patchUpdateStatusFromEvent } from "../lib/updateStatus";
  import { pushToast, withAdminToast, withToast } from "../lib/ui/toast";
  import AlertBanner from "../lib/ui/AlertBanner.svelte";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import HotkeyRecorder from "../lib/ui/HotkeyRecorder.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import ProgressBar from "../lib/ui/ProgressBar.svelte";
  import StatusIndicator, { type Status as IndicatorStatus } from "../lib/ui/StatusIndicator.svelte";
  import Switch from "../lib/ui/Switch.svelte";
  import Tabs from "../lib/ui/Tabs.svelte";
  import ThemeToggle from "../lib/ui/ThemeToggle.svelte";

  let {
    data,
    api,
    transport = null,
    devices = [],
    platform = null,
    relayTick,
    updateTick,
    updateEvent = undefined,
    initialTab,
    onInitialTabConsumed,
  }: {
    data: Settings | null;
    api: Api;
    transport?: Transport | null;
    devices?: Device[];
    platform?: string | null;
    relayTick?: number;
    updateTick?: number;
    updateEvent?: { seq: number; payload: unknown } | null;
    initialTab?: string;
    onInitialTabConsumed?: () => void;
  } = $props();

  let tab = $state("general");
  $effect(() => {
    if (initialTab) {
      tab = initialTab;
      onInitialTabConsumed?.();
    }
  });
  let gestureMap = $state<GestureMapDto | null>(null);
  let hotkeysCfg = $state<HotkeysConfigDto | null>(null);
  let hotkeysBusy = $state(false);
  let clipPolicy = $state<ClipPolicyDto | null>(null);
  let autoAccept = $state<AutoAcceptPolicyDto | null>(null);
  let handoffPolicy = $state<HandoffPolicyDto | null>(null);
  let mediaPolicy = $state<MediaPolicyDto | null>(null);
  let notifyCfg = $state<NotifyConfigReportDto | null>(null);
  let shellPrefs = $state<ShellPrefs | null>(null);
  let autostart = $state<boolean | null>(null);
  let autostartBusy = $state(false);
  let autostartBridge: Pick<Transport, "autostartGet" | "autostartSet"> | null = null;
  let clipAutoClearDraft = $state<string | number>("0");
  let maxFileMbDraft = $state<string | number>("");
  let handoffMaxEntriesDraft = $state<string | number>("32");
  let mediaMaxVolumeDraft = $state<string | number>("100");
  let confirmAction: "restart" | "shutdown" | "apply_update" | null = $state(null);

  let relay = $state<RelayStatus | null>(null);
  let relayLoading = $state(false);
  let relayBusy = $state(false);
  let relayLoadError = $state<string | null>(null);
  let relayAddrDraft = $state("");
  let relayTokenDraft = $state("");
  let relayAddrSynced = $state(false);
  let relayReqSeq = 0;

  let updateStatus = $state<UpdateStatus | null>(null);
  let updateLoading = $state(false);
  let updateBusy = $state(false);
  let updateLoadError = $state<string | null>(null);
  let updateTagDraft = $state("");
  let updateReqSeq = 0;
  let pendingUpdateRefresh = false;

  // Preserve exact mount contract tested in `settings.test.ts`: only `gestureMap` fetches eagerly on mount.
  onMount(() => {
    void withToast(() => api.gestureMap().then((m) => (gestureMap = m)));
    if (isTauri()) {
      void getShellPrefs().then((p) => (shellPrefs = p)).catch(() => {});
    }
    const tAuto =
      transport?.autostartGet && transport?.autostartSet
        ? transport
        : isTauri()
          ? new TauriTransport()
          : null;
    autostartBridge = tAuto;
    if (tAuto?.autostartGet) {
      void tAuto
        .autostartGet()
        .then((enabled) => {
          autostart = Boolean(enabled);
        })
        .catch(() => {});
    }
  });

  async function toggleAutostart(next: boolean) {
    if (!autostartBridge?.autostartSet || autostartBusy) return;
    autostartBusy = true;
    try {
      await withToast(async () => {
        const res = await autostartBridge!.autostartSet!(next);
        autostart = Boolean(res);
      }, next ? "已开启开机自启" : "已关闭开机自启");
    } finally {
      autostartBusy = false;
    }
  }

  async function loadPolicies() {
    if (tab !== "policies") return;
    const [aa, cp, nc, hp, mp] = await Promise.all([
      api.autoAcceptPolicy().catch(() => null),
      api.clipPolicy().catch(() => null),
      api.notifyConfig().catch(() => null),
      api.handoffPolicy().catch(() => null),
      api.mediaPolicy().catch(() => null),
    ]);
    if (aa) {
      autoAccept = aa;
      maxFileMbDraft = aa.max_file_size != null ? String(Math.round(aa.max_file_size / (1024 * 1024))) : "";
    }
    if (cp) {
      clipPolicy = cp;
      clipAutoClearDraft = String(cp.auto_clear_timeout_secs ?? 0);
    }
    if (nc) notifyCfg = nc;
    if (hp && typeof hp.action === "string") {
      handoffPolicy = hp;
      handoffMaxEntriesDraft = String(hp.max_inbox_entries ?? 32);
    }
    if (mp && typeof mp.mode === "string") {
      mediaPolicy = mp;
      mediaMaxVolumeDraft = String(mp.max_volume_limit ?? 100);
    }
  }

  async function saveHandoffMaxEntries() {
    const entries = Math.min(500, Math.max(1, Math.floor(Number(handoffMaxEntriesDraft) || 32)));
    await withToast(
      () =>
        api.patchHandoffPolicy({ max_inbox_entries: entries }).then((hp) => {
          handoffPolicy = hp;
          handoffMaxEntriesDraft = String(hp.max_inbox_entries ?? entries);
        }),
      `接力收件箱保留上限已设为 ${entries} 条`,
    );
  }

  async function saveMediaMaxVolume() {
    const raw = Number(mediaMaxVolumeDraft);
    const limit = Math.min(100, Math.max(0, Math.round(Number.isFinite(raw) ? raw : 100)));
    await withToast(
      () =>
        api.patchMediaPolicy({ max_volume_limit: limit }).then((mp) => {
          mediaPolicy = mp;
          mediaMaxVolumeDraft = String(mp.max_volume_limit ?? limit);
        }),
      `远端最大允许音量已设为 ${limit}%`,
    );
  }

  async function saveClipAutoClear() {
    const secs = Math.max(0, Math.floor(Number(clipAutoClearDraft) || 0));
    await withToast(
      () =>
        api.patchClipPolicy({ auto_clear_timeout_secs: secs }).then((c) => {
          clipPolicy = c;
          clipAutoClearDraft = String(c.auto_clear_timeout_secs ?? secs);
        }),
      secs > 0 ? `剪贴板将在 ${secs} 秒后自动清除` : "已关闭剪贴板自动清除",
    );
  }

  async function saveAutoAcceptMaxSize() {
    const raw = String(maxFileMbDraft ?? "").trim();
    const mb = raw ? Number(raw) : 0;
    const maxBytes = Number.isFinite(mb) && mb > 0 ? Math.round(mb * 1024 * 1024) : null;
    await withToast(
      () =>
        api.patchAutoAcceptPolicy({ max_file_size: maxBytes }).then((aa) => {
          autoAccept = aa;
          maxFileMbDraft = aa.max_file_size != null ? String(Math.round(aa.max_file_size / (1024 * 1024))) : "";
        }),
      maxBytes != null ? `单文件上限已设为 ${Math.round(maxBytes / (1024 * 1024))} MB` : "已取消单文件大小限制",
    );
  }

  async function clearAutoAcceptMaxSize() {
    maxFileMbDraft = "";
    await saveAutoAcceptMaxSize();
  }

  async function loadRelay(forceSyncAddr = false) {
    if (tab !== "network") return;
    const reqId = ++relayReqSeq;
    relayLoading = true;
    relayLoadError = null;
    try {
      const st = await api.relayStatus();
      if (reqId !== relayReqSeq || tab !== "network") return;
      relay = st;
      if (!relayAddrSynced || forceSyncAddr) {
        relayAddrDraft = st.addr ?? "";
        relayAddrSynced = true;
      }
    } catch (e) {
      if (reqId !== relayReqSeq || tab !== "network") return;
      relayLoadError = e instanceof Error ? e.message : String(e);
    } finally {
      if (reqId === relayReqSeq) {
        relayLoading = false;
      }
    }
  }

  async function toggleRelayEnabled(next: boolean) {
    if (relayBusy) return;
    relayBusy = true;
    try {
      await withToast(async () => {
        const res = await api.patchRelay({ enabled: next });
        relay = res;
        relayAddrDraft = res.addr ?? relayAddrDraft;
        relayAddrSynced = true;
      }, next ? "已启用自建盲中继" : "已关闭自建盲中继");
    } finally {
      relayBusy = false;
    }
  }

  const relayEndpointInfo = $derived(
    classifyRelayEndpoint((relayAddrSynced ? relayAddrDraft : relay?.addr) ?? ""),
  );
  const relayTokenEffective = $derived(hasRelayTokenConfigured(relay, relayTokenDraft));
  const showPlaintextTokenWarning = $derived(
    relayEndpointInfo.configured && relayEndpointInfo.transport === "plaintext" && relayTokenEffective,
  );
  const showPlaintextNoTokenWarning = $derived(
    relayEndpointInfo.configured && relayEndpointInfo.transport === "plaintext" && !relayTokenEffective,
  );

  function switchRelayTlsDraft(enableTls?: boolean) {
    const base = (relayAddrDraft || relay?.addr || "").trim();
    if (!base) {
      relayAddrDraft = enableTls === false ? "" : "relay+tls://";
      relayAddrSynced = true;
      return;
    }
    relayAddrDraft = toggleRelayTlsAddr(base, enableTls);
    relayAddrSynced = true;
  }

  async function saveRelayConfig() {
    if (relayBusy) return;
    const addr = normalizeRelayAddrForSave(relayAddrDraft);
    const token = relayTokenDraft.trim();
    const patch: RelayConfigPatch = { addr };
    if (token.length > 0) {
      patch.token = token;
    }
    relayBusy = true;
    try {
      const ok = await withToast(async () => {
        const res = await api.patchRelay(patch);
        relay = res;
        relayAddrDraft = res.addr ?? "";
        relayAddrSynced = true;
        if (token.length > 0) relayTokenDraft = "";
      }, "中继配置已保存");
      if (ok) relayLoadError = null;
    } finally {
      relayBusy = false;
    }
  }

  async function clearRelayToken() {
    if (relayBusy) return;
    relayBusy = true;
    try {
      await withToast(async () => {
        const res = await api.patchRelay({ token: "" });
        relay = res;
        relayTokenDraft = "";
      }, "已清除中继鉴权 Token");
    } finally {
      relayBusy = false;
    }
  }

  $effect(() => {
    void tab;
    void loadPolicies();
    if (tab === "hotkeys") {
      void loadHotkeys();
    }
  });

  async function loadHotkeys() {
    if (tab !== "hotkeys") return;
    const h = await api.hotkeys().catch(() => null);
    if (h) hotkeysCfg = h;
  }

  async function updateHotkeys(
    patchPayload: Parameters<Api["patchHotkeys"]>[0],
    okMsg = "快捷键已更新",
  ) {
    hotkeysBusy = true;
    try {
      await withToast(
        () => api.patchHotkeys(patchPayload).then((h) => (hotkeysCfg = h)),
        okMsg,
      );
    } finally {
      hotkeysBusy = false;
    }
  }

  async function setPeerJumpChord(peerId: string, chord: string) {
    const existing = hotkeysCfg?.peer_jumps ?? [];
    const next: PeerHotkeyBindingDto[] = existing.filter((b) => b.peer_id !== peerId);
    if (chord.trim()) {
      next.push({ peer_id: peerId, chord: chord.trim() });
    }
    await updateHotkeys({ peer_jumps: next });
  }

  const jumpPeerRows = $derived.by(() => {
    const trusted = devices.filter((d) => d.trusted && !d.blocked);
    const byId = new Map(trusted.map((d) => [d.id, d]));
    const jumpMap = new Map((hotkeysCfg?.peer_jumps ?? []).map((b) => [b.peer_id, b.chord]));
    const rows: Array<{ peer_id: string; label: string; online: boolean; chord: string | null }> = trusted.map(
      (d) => ({
        peer_id: d.id,
        label: deviceDisplayName(d),
        online: d.online,
        chord: jumpMap.get(d.id) ?? null,
      }),
    );
    for (const [peer_id, chord] of jumpMap.entries()) {
      if (!byId.has(peer_id)) {
        rows.push({ peer_id, label: peer_id, online: false, chord });
      }
    }
    return rows;
  });

  $effect(() => {
    void tab;
    void relayTick;
    void loadRelay();
  });

  async function loadUpdateStatus() {
    if (tab !== "maintenance") return;
    if (updateLoading) {
      pendingUpdateRefresh = true;
      return;
    }
    const reqId = ++updateReqSeq;
    updateLoading = true;
    pendingUpdateRefresh = false;
    updateLoadError = null;
    try {
      const st = await api.updateStatus();
      if (reqId !== updateReqSeq || tab !== "maintenance") return;
      updateStatus = st;
    } catch (e) {
      if (reqId !== updateReqSeq || tab !== "maintenance") return;
      updateLoadError = e instanceof Error ? e.message : String(e);
    } finally {
      if (reqId === updateReqSeq) {
        updateLoading = false;
        if (tab !== "maintenance") {
          pendingUpdateRefresh = false;
        } else if (pendingUpdateRefresh) {
          pendingUpdateRefresh = false;
          void loadUpdateStatus();
        }
      }
    }
  }

  function isActiveUpdatePhase(phase: UpdateStatus["phase"] | undefined): boolean {
    return phase === "checking" || phase === "downloading" || phase === "verifying" || phase === "installing" || phase === "restarting";
  }

  function updatePhaseIndicator(phase: UpdateStatus["phase"] | undefined): { status: IndicatorStatus; label: string } {
    switch (phase) {
      case "checking":
        return { status: "connecting", label: "正在检查更新…" };
      case "available":
        return { status: "busy", label: "发现新版本" };
      case "downloading":
        return { status: "connecting", label: "正在下载…" };
      case "verifying":
        return { status: "connecting", label: "正在校验 SHA-256…" };
      case "installing":
        return { status: "connecting", label: "正在安装组件…" };
      case "restarting":
        return { status: "connecting", label: "正在热重启…" };
      case "deferred":
        return { status: "busy", label: "等待会话空闲后自动更新" };
      case "error":
        return { status: "error", label: "更新出错" };
      case "up_to_date":
        return { status: "online", label: "已是最新版本" };
      default:
        return { status: "online", label: "就绪" };
    }
  }

  function formatMb(bytes: number): string {
    return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  }

  async function checkUpdatesNow() {
    if (updateBusy) return;
    updateBusy = true;
    try {
      const tag = updateTagDraft.trim();
      await withToast(async () => {
        const res = await api.checkUpdate(tag ? { tag } : {});
        updateStatus = res;
      }, "已检查 GitHub Releases");
    } finally {
      updateBusy = false;
    }
  }

  async function patchUpdateCfg(patch: Parameters<Api["patchUpdateConfig"]>[0], okMsg: string) {
    if (updateBusy) return;
    updateBusy = true;
    try {
      await withToast(async () => {
        const res = await api.patchUpdateConfig(patch);
        updateStatus = res;
      }, okMsg);
    } finally {
      updateBusy = false;
    }
  }

  function handleUpdateStatusEvent(payload: unknown) {
    if (tab !== "maintenance") return;
    const prevPhase = updateStatus?.phase;
    const patched = patchUpdateStatusFromEvent(updateStatus, payload);
    if (patched) {
      updateStatus = patched;
      if (isUpdateTerminalTransition(prevPhase, patched.phase)) {
        void loadUpdateStatus();
      }
    } else if (updateStatus === null) {
      if (updateLoading) {
        pendingUpdateRefresh = true;
      } else {
        void loadUpdateStatus();
      }
    }
  }

  let prevUpdateTab = "";
  $effect(() => {
    const cur = tab;
    if (cur === "maintenance" && prevUpdateTab !== "maintenance") {
      prevUpdateTab = cur;
      void loadUpdateStatus();
    } else if (cur !== "maintenance") {
      prevUpdateTab = cur;
    }
  });

  let prevUpdateTick: number | undefined = undefined;
  $effect(() => {
    if (updateEvent !== undefined || updateTick === undefined) return;
    if (updateTick === prevUpdateTick) return;
    prevUpdateTick = updateTick;
    if (tab === "maintenance") {
      void loadUpdateStatus();
    }
  });

  let prevUpdateEventSeq = 0;
  $effect(() => {
    const ev = updateEvent;
    if (!ev || ev.seq === prevUpdateEventSeq) return;
    prevUpdateEventSeq = ev.seq;
    handleUpdateStatusEvent(ev.payload);
  });

  $effect(() => {
    if (tab !== "maintenance" || updateEvent !== undefined || updateTick !== undefined || !transport) return;
    let disposed = false;
    const unsubscribe = transport.subscribe(
      null,
      (ev) => {
        if (disposed || tab !== "maintenance") return;
        if (ev.type === "diagnostic" && ev.data && typeof ev.data === "object") {
          const diag = ev.data as { kind?: unknown; payload?: unknown };
          if (diag.kind === "update_status_changed") {
            handleUpdateStatusEvent(diag.payload);
          }
        }
      },
      () => {},
    );
    return () => {
      disposed = true;
      unsubscribe();
    };
  });

  $effect(() => {
    if (relayTick !== undefined || tab !== "network" || !transport) return;
    let disposed = false;
    const unsubscribe = transport.subscribe(
      null,
      (ev) => {
        if (disposed || tab !== "network") return;
        if (ev.type === "diagnostic" && ev.data && typeof ev.data === "object") {
          const diag = ev.data as { kind?: unknown };
          if (diag.kind === "relay_status") {
            void loadRelay(false);
          }
        }
      },
      () => {},
    );
    return () => {
      disposed = true;
      unsubscribe();
    };
  });

  async function patchGestureMode(sticky: boolean) {
    await withToast(
      () => api.patchGestureMap({ app_switch_mode: sticky ? "sticky_chord" : "per_swipe" }).then((m) => (gestureMap = m)),
      sticky ? "已启用连续切换（Alt 保持）" : "已恢复逐次 Alt+Tab",
    );
  }

  const GESTURE_ACTIONS: ReadonlyArray<{ value: string; label: string }> = [
    { value: "app_switch_next", label: "下一个窗口" },
    { value: "app_switch_prev", label: "上一个窗口" },
    { value: "overview_toggle", label: "桌面总览（任务视图）" },
    { value: "desktop_left", label: "虚拟桌面左移" },
    { value: "desktop_right", label: "虚拟桌面右移" },
    { value: "show_desktop", label: "显示桌面" },
    { value: "none", label: "无操作" },
  ];
  async function patchGestureBinding(gesture: "swipe4_left" | "swipe4_right" | "swipe4_up" | "swipe4_down", action: string) {
    await withToast(
      () => api.patchGestureMap({ [gesture]: action }).then((m) => (gestureMap = m)),
      "手势映射已更新",
    );
  }

  let nameDraft = $state("");
  let lastName = $state("");
  let saving = $state(false);
  const nameValidationError = $derived(
    nameDraft.trim() && nameDraft.trim() !== (data?.general.name ?? "")
      ? validateDisplayName(nameDraft)
      : null,
  );
  $effect(() => {
    const n = data?.general.name ?? "";
    if (n !== lastName) {
      lastName = n;
      nameDraft = n;
    }
  });

  async function patch(p: Parameters<Api["patchSettings"]>[0], ok?: string) {
    saving = true;
    await withToast(() => api.patchSettings(p), ok);
    saving = false;
  }
  function saveName() {
    const name = nameDraft.trim();
    if (!name || name === data?.general.name) return;
    const err = validateDisplayName(name);
    if (err) {
      pushToast(err, "error");
      return;
    }
    void patch({ name }, "名称已更新");
  }

  async function runSystemAction() {
    const act = confirmAction;
    confirmAction = null;
    if (act === "restart") {
      await withAdminToast(() => api.restartSystem(), "Daemon 重启指令已下发", "重启 Daemon 服务");
    } else if (act === "shutdown") {
      await withAdminToast(() => api.shutdownSystem(), "Daemon 正在关闭", "关闭 Daemon 服务");
    } else if (act === "apply_update") {
      const tag = updateTagDraft.trim() || updateStatus?.latest_tag || undefined;
      updateBusy = true;
      try {
        await withToast(async () => {
          const res = await api.applyUpdate(tag ? { tag } : {});
          updateStatus = res;
        }, "已启动 GitHub Releases 自动更新");
      } finally {
        updateBusy = false;
      }
    }
  }
</script>

<PageHeader subtitle="外观、节点名称、手势映射与安全/通知策略" />

<Tabs
  bind:activeId={tab}
  tabs={[
    { id: "general", label: "常规与手势", icon: "settings" },
    { id: "hotkeys", label: "快捷键", icon: "keyboard" },
    { id: "policies", label: "同步与通知策略", icon: "shield" },
    { id: "network", label: "网络与中继", icon: "globe" },
    { id: "maintenance", label: "维护与更新", icon: "power" },
  ]}
  ariaLabel="设置分组"
/>

{#if tab === "general"}
  <div class="list-title">外观</div>
  <div class="list">
    <div class="row">
      <div class="main"><div class="name">主题</div><div class="sub">跟随系统，或固定为浅色 / 深色。</div></div>
      <ThemeToggle />
    </div>
    {#if isTauri() && shellPrefs}
      <div class="row">
        <div class="main"><div class="name">点击托盘图标</div><div class="sub">选择单击系统托盘图标时的默认行为。</div></div>
        <select
          class="field"
          aria-label="点击托盘图标"
          value={shellPrefs.tray_click}
          onchange={(e) => {
            const tray_click = e.currentTarget.value as TrayClickAction;
            void withToast(() => setShellPrefs({ tray_click }).then((p) => (shellPrefs = p)), "托盘点击行为已更新");
          }}
        >
          <option value="panel">打开快捷面板</option>
          <option value="window">直接打开主窗口</option>
        </select>
      </div>
    {/if}
    {#if (isTauri() || transport?.autostartGet) && autostart !== null}
      <div class="row">
        <div class="main"><div class="name">开机自启</div><div class="sub">登录系统后自动启动桌面客户端与后台服务。</div></div>
        <Switch checked={autostart} aria-busy={autostartBusy} label="开机自启" onchange={(v) => void toggleAutostart(v)} />
      </div>
    {/if}
  </div>

  <div class="list-title">常规</div>
  <div class="list">
    {#if !data}
      <div class="empty">等待设置数据…</div>
    {:else}
      <form class="row flex-wrap" onsubmit={(e) => { e.preventDefault(); saveName(); }}>
        <div class="main">
          <label class="name" for="node-name">节点名称</label>
          <div class="sub">其他设备在配对与布局中看到的名字。</div>
          {#if nameValidationError}
            <div class="mt-0.5 text-[11px] text-[var(--err)]" role="alert">{nameValidationError}</div>
          {/if}
        </div>
        <input id="node-name" class="input w-44" bind:value={nameDraft} disabled={saving} placeholder={data.general.name} />
        <button type="submit" class="btn btn-sm btn-primary" disabled={saving || !nameDraft.trim() || nameDraft.trim() === data.general.name || !!nameValidationError}>保存</button>
      </form>
      <div class="row">
        <div class="main"><div class="name">mDNS 广播</div><div class="sub">在局域网内公布本机，供其他设备发现与配对。</div></div>
        <Switch checked={data.general.advertise} aria-busy={saving} label="mDNS 广播" onchange={(v) => patch({ advertise: v })} />
      </div>
      <div class="row">
        <div class="main"><div class="name">自动重连</div><div class="sub">链路中断后自动尝试恢复到已配对设备。</div></div>
        <Switch checked={data.general.reconnect} aria-busy={saving} label="自动重连" onchange={(v) => patch({ reconnect: v })} />
      </div>
      <div class="row">
        <div class="main"><div class="name">仅本机回环</div><div class="sub">由 daemon 启动参数决定，此处只读。</div></div>
        <span class="badge">{data.general.loopback_only ? "开启" : "关闭"}</span>
      </div>
      <div class="row">
        <div class="main"><div class="name">Overlay 组网</div><div class="sub">跨网段中继能力，由 daemon 配置决定。</div></div>
        <span class="badge">{data.general.overlay_enabled ? "开启" : "关闭"}</span>
      </div>
      <div class="row">
        <div class="main"><div class="name">托盘归属</div><div class="sub">当前由 {data.general.tray_owner === "client" ? "桌面客户端" : "daemon"} 持有托盘图标。</div></div>
        <span class="badge mono">{data.general.tray_owner}</span>
      </div>
    {/if}
  </div>

  <div class="list-title">传输</div>
  <div class="list">
    {#if !data}
      <div class="empty">等待设置数据…</div>
    {:else}
      <div class="row">
        <div class="main"><div class="name">自动接收文件</div><div class="sub">来自已配对设备的文件直接写入收件箱，无需逐个确认。</div></div>
        <Switch checked={data.transfer.auto_accept} aria-busy={saving} label="自动接收文件" onchange={(v) => patch({ auto_accept: v })} />
      </div>
    {/if}
  </div>

  <div class="list-title">手势</div>
  <div class="list">
    {#if !gestureMap}
      <div class="empty">等待手势配置…</div>
    {:else}
      <div class="row">
        <div class="main"><div class="name">四指滑动连续切换</div><div class="sub">开启后一次滑动按住 Alt，连续滑动沿同方向循环切换窗口；关闭则每次滑动直接 Alt+Tab 切一次。仅 Windows 宿主生效。</div></div>
        <Switch checked={gestureMap.app_switch_mode === "sticky_chord"} label="四指滑动连续切换" onchange={(v) => patchGestureMode(v)} />
      </div>
      <div class="row">
        <div class="main"><div class="name">四指左滑</div></div>
        <select class="input" aria-label="四指左滑动作" onchange={(e) => void patchGestureBinding("swipe4_left", e.currentTarget.value)}>
          {#each GESTURE_ACTIONS as a}<option value={a.value} selected={gestureMap.swipe4_left === a.value}>{a.label}</option>{/each}
        </select>
      </div>
      <div class="row">
        <div class="main"><div class="name">四指右滑</div></div>
        <select class="input" aria-label="四指右滑动作" onchange={(e) => void patchGestureBinding("swipe4_right", e.currentTarget.value)}>
          {#each GESTURE_ACTIONS as a}<option value={a.value} selected={gestureMap.swipe4_right === a.value}>{a.label}</option>{/each}
        </select>
      </div>
      <div class="row">
        <div class="main"><div class="name">四指上滑</div></div>
        <select class="input" aria-label="四指上滑动作" onchange={(e) => void patchGestureBinding("swipe4_up", e.currentTarget.value)}>
          {#each GESTURE_ACTIONS as a}<option value={a.value} selected={gestureMap.swipe4_up === a.value}>{a.label}</option>{/each}
        </select>
      </div>
      <div class="row">
        <div class="main"><div class="name">四指下滑</div></div>
        <select class="input" aria-label="四指下滑动作" onchange={(e) => void patchGestureBinding("swipe4_down", e.currentTarget.value)}>
          {#each GESTURE_ACTIONS as a}<option value={a.value} selected={gestureMap.swipe4_down === a.value}>{a.label}</option>{/each}
        </select>
      </div>
    {/if}
  </div>
{:else if tab === "hotkeys"}
  {#if hotkeysCfg?.secure_input_holder}
    <AlertBanner
      tone="warning"
      title="检测到系统安全输入模式（Secure Input）"
      description={`当前由「${hotkeysCfg.secure_input_holder}」启用安全输入，全局快捷键在密码框聚焦期间可能被系统接管。`}
    />
  {/if}
  {#if hotkeysCfg?.conflicts.length}
    <AlertBanner
      tone="warning"
      title="部分全局快捷键注册冲突"
      description={hotkeysCfg.conflicts.map((c) => `${c.action} (${c.chord})：${c.reason}`).join("；")}
    />
  {/if}

  <div class="list-title">全局快捷键</div>
  <div class="list">
    {#if !hotkeysCfg}
      <div class="empty">加载快捷键配置…</div>
    {:else}
      <div class="row">
        <div class="main">
          <div class="name">锁定 / 解锁键鼠在本机</div>
          <div class="sub">随时禁止或恢复边缘跨屏与快捷键直达跳转。</div>
        </div>
        <HotkeyRecorder
          value={hotkeysCfg.toggle_lock ?? null}
          {api}
          {platform}
          busy={hotkeysBusy}
          ariaLabel="锁定/解锁键鼠快捷键"
          onchange={(chord) => void updateHotkeys({ toggle_lock: chord })}
        />
      </div>
      <div class="row">
        <div class="main">
          <div class="name">紧急收回键鼠</div>
          <div class="sub">无论自定义与否，三连按 Esc 始终作为应急收回兜底。</div>
        </div>
        <HotkeyRecorder
          value={hotkeysCfg.emergency_reclaim ?? null}
          {api}
          {platform}
          busy={hotkeysBusy}
          ariaLabel="紧急收回键鼠快捷键"
          onchange={(chord) => void updateHotkeys({ emergency_reclaim: chord })}
        />
      </div>
      <div class="row">
        <div class="main">
          <div class="name">轮切下一台设备</div>
          <div class="sub">按本机 -> 在线对端 -> 下一台 -> 本机顺序直接跳转。</div>
        </div>
        <HotkeyRecorder
          value={hotkeysCfg.switch_next_peer ?? null}
          {api}
          {platform}
          busy={hotkeysBusy}
          ariaLabel="轮切下一台设备快捷键"
          onchange={(chord) => void updateHotkeys({ switch_next_peer: chord })}
        />
      </div>
      <div class="row">
        <div class="main">
          <div class="name">立即同步剪贴板</div>
          <div class="sub">主动将本机剪贴板推送至已连接的在线设备。</div>
        </div>
        <HotkeyRecorder
          value={hotkeysCfg.sync_clipboard ?? null}
          {api}
          {platform}
          busy={hotkeysBusy}
          ariaLabel="同步剪贴板快捷键"
          onchange={(chord) => void updateHotkeys({ sync_clipboard: chord })}
        />
      </div>
      <div class="row">
        <div class="main">
          <div class="name">恢复默认快捷键</div>
          <div class="sub">重置为推荐组合并清空各设备直达热键。</div>
        </div>
        <button
          type="button"
          class="btn btn-sm"
          disabled={hotkeysBusy}
          aria-busy={hotkeysBusy}
          data-testid="hotkeys-reset-btn"
          onclick={() => void updateHotkeys({ reset_defaults: true }, "已恢复默认快捷键")}
        >恢复默认快捷键</button>
      </div>
    {/if}
  </div>

  <div class="list-title">设备直达热键</div>
  <div class="list">
    {#if !hotkeysCfg}
      <div class="empty">加载设备列表…</div>
    {:else if jumpPeerRows.length === 0}
      <div class="empty">暂无已配对可信任设备</div>
    {:else}
      {#each jumpPeerRows as row, idx (row.peer_id)}
        <div class="row">
          <div class="main">
            <div class="name">
              {row.label}
              {#if !row.online}<span class="badge ml-1">离线</span>{/if}
            </div>
            <div class="sub mono">{row.peer_id}</div>
          </div>
          <div class="flex items-center gap-2">
            {#if !row.chord && idx < 4}
              <button
                type="button"
                class="btn btn-sm"
                disabled={hotkeysBusy}
                onclick={() => void setPeerJumpChord(row.peer_id, `ctrl+alt+${idx + 1}`)}
              >设为 Ctrl+Alt+{idx + 1}</button>
            {/if}
            <HotkeyRecorder
              value={row.chord}
              {api}
              {platform}
              busy={hotkeysBusy}
              ariaLabel={`${row.label} 直达快捷键`}
              onchange={(chord) => void setPeerJumpChord(row.peer_id, chord)}
            />
          </div>
        </div>
      {/each}
    {/if}
  </div>
{:else if tab === "policies"}
  <div class="list-title">剪贴板同步策略</div>
  <div class="list">
    {#if !clipPolicy}
      <div class="empty">加载剪贴板策略…</div>
    {:else}
      <div class="row">
        <div class="main"><div class="name">同步模式</div><div class="sub">自动同步或仅手动推送。</div></div>
        <select class="field" aria-label="剪贴板同步模式" value={clipPolicy.mode} onchange={(e) => void withToast(() => api.patchClipPolicy({ mode: e.currentTarget.value }).then((c) => (clipPolicy = c)), "剪贴板模式已更新")}>
          <option value="auto">自动 (auto)</option>
          <option value="manual">仅手动 (manual)</option>
          <option value="off">关闭 (off)</option>
        </select>
      </div>
      <div class="row">
        <div class="main"><div class="name">敏感内容拦截</div><div class="sub">自动拦截密钥、Token 或高敏文本出站。</div></div>
        <Switch checked={clipPolicy.sensitive_guard} label="敏感内容拦截" onchange={(v) => void withToast(() => api.patchClipPolicy({ sensitive_guard: v }).then((c) => (clipPolicy = c)), "已更新")} />
      </div>
      <form
        class="row"
        onsubmit={(e) => {
          e.preventDefault();
          void saveClipAutoClear();
        }}
      >
        <div class="main">
          <label class="name" for="clip-auto-clear">剪贴板自动清除（秒）</label>
          <div class="sub">写入远端内容后倒计时清空剪贴板，0 表示关闭。</div>
        </div>
        <input
          id="clip-auto-clear"
          type="number"
          min="0"
          max="86400"
          step="10"
          class="input w-24 mono"
          aria-label="剪贴板自动清除秒数"
          bind:value={clipAutoClearDraft}
        />
        <button type="submit" class="btn btn-sm">应用</button>
      </form>
    {/if}
  </div>

  <div class="list-title">桌面通知与免打扰</div>
  <div class="list">
    {#if !notifyCfg?.config}
      <div class="empty">加载通知策略…</div>
    {:else}
      <div class="row">
        <div class="main"><div class="name">系统通知横幅</div><div class="sub">键鼠跨屏、新消息及接力到达时弹窗提示。</div></div>
        <Switch checked={notifyCfg.config.banners_enabled} label="系统通知横幅" onchange={(v) => void withToast(() => api.patchNotifyConfig({ banners_enabled: v }).then((n) => (notifyCfg = n)), "已更新通知开关")} />
      </div>
      <div class="row">
        <div class="main"><div class="name">免打扰模式</div></div>
        <select class="field" aria-label="免打扰模式" value={notifyCfg.config.dnd_mode} onchange={(e) => void withToast(() => api.patchNotifyConfig({ dnd_mode: e.currentTarget.value as NotifyDndMode }).then((n) => (notifyCfg = n)), "已更新免打扰模式")}>
          <option value="off">关闭</option>
          <option value="silent">静音免打扰 (silent)</option>
          <option value="all">完全免打扰 (all)</option>
        </select>
      </div>
      <div class="row">
        <div class="main"><div class="name">OTP 验证码脱敏</div></div>
        <Switch checked={notifyCfg.config.mask_otp} label="OTP 验证码脱敏" onchange={(v) => void withToast(() => api.patchNotifyConfig({ mask_otp: v }).then((n) => (notifyCfg = n)))} />
      </div>
      <div class="row">
        <div class="main"><div class="name">发送测试通知</div><div class="sub">验证当前平台与通知权限是否正常。</div></div>
        <button type="button" class="btn btn-sm" onclick={() => void withToast(() => api.testNotify({}), "已发出测试通知")}>测试横幅</button>
      </div>
    {/if}
  </div>

  {#if autoAccept}
    <div class="list-title">文件自动接收策略与统计</div>
    <div class="list">
      <form
        class="row"
        onsubmit={(e) => {
          e.preventDefault();
          void saveAutoAcceptMaxSize();
        }}
      >
        <div class="main">
          <label class="name" for="auto-accept-max-mb">单文件大小上限（MB）</label>
          <div class="sub">
            当前上限：{autoAccept.max_file_size != null
              ? `${(autoAccept.max_file_size / (1024 * 1024)).toFixed(autoAccept.max_file_size % (1024 * 1024) === 0 ? 0 : 1)} MB`
              : "不限制"}
          </div>
        </div>
        <input
          id="auto-accept-max-mb"
          type="number"
          min="0"
          step="1"
          class="input w-24 mono"
          placeholder="不限制"
          aria-label="自动接收单文件大小上限（MB）"
          bind:value={maxFileMbDraft}
        />
        <button type="submit" class="btn btn-sm">应用</button>
        {#if autoAccept.max_file_size != null}
          <button type="button" class="btn btn-sm btn-text" onclick={() => void clearAutoAcceptMaxSize()}>不限制</button>
        {/if}
      </form>
      <div class="row compact"><div class="main name">累计自动接收数</div><span class="val mono">{autoAccept.auto_accepted_count}</span></div>
    </div>
  {/if}

  <div class="list-title">链接接力策略</div>
  <div class="list">
    {#if !handoffPolicy}
      <div class="empty">加载接力策略…</div>
    {:else}
      <div class="row">
        <div class="main"><div class="name">接力到达处理方式</div><div class="sub">收到其他设备投递的网页链接时的默认行为。</div></div>
        <select
          class="field"
          aria-label="接力到达处理方式"
          value={handoffPolicy.action}
          onchange={(e) =>
            void withToast(
              () => api.patchHandoffPolicy({ action: e.currentTarget.value }).then((hp) => (handoffPolicy = hp)),
              "接力策略已更新",
            )}
        >
          <option value="auto_open">自动打开 (auto_open)</option>
          <option value="prompt_only">仅弹窗待确认 (prompt_only)</option>
          <option value="save_only">仅存收件箱 (save_only)</option>
          <option value="disabled">禁用接收 (disabled)</option>
        </select>
      </div>
      <form
        class="row"
        onsubmit={(e) => {
          e.preventDefault();
          void saveHandoffMaxEntries();
        }}
      >
        <div class="main">
          <label class="name" for="handoff-max-entries">接力收件箱保留上限</label>
          <div class="sub">最多保留最近多少条历史/待处理接力记录（1–500）。</div>
        </div>
        <input
          id="handoff-max-entries"
          type="number"
          min="1"
          max="500"
          step="1"
          class="input w-24 mono"
          aria-label="接力收件箱保留上限"
          bind:value={handoffMaxEntriesDraft}
        />
        <button type="submit" class="btn btn-sm">应用</button>
      </form>
    {/if}
  </div>

  <div class="list-title">远端媒体控制策略</div>
  <div class="list">
    {#if !mediaPolicy}
      <div class="empty">加载媒体控制策略…</div>
    {:else}
      <div class="row">
        <div class="main"><div class="name">媒体遥控权限</div><div class="sub">控制已配对设备是否可以遥控本机播放与音量。</div></div>
        <select
          class="field"
          aria-label="远端媒体控制权限"
          value={mediaPolicy.mode}
          onchange={(e) =>
            void withToast(
              () => api.patchMediaPolicy({ mode: e.currentTarget.value }).then((mp) => (mediaPolicy = mp)),
              "媒体控制权限已更新",
            )}
        >
          <option value="allow">允许直接控制 (allow)</option>
          <option value="prompt_only">仅提醒确认 (prompt_only)</option>
          <option value="disabled">禁用遥控 (disabled)</option>
        </select>
      </div>
      <form
        class="row"
        onsubmit={(e) => {
          e.preventDefault();
          void saveMediaMaxVolume();
        }}
      >
        <div class="main">
          <label class="name" for="media-max-vol">最大允许音量上限（%）</label>
          <div class="sub">限制远端设备将本机音量调高的最高百分比（0–100）。</div>
        </div>
        <input
          id="media-max-vol"
          type="number"
          min="0"
          max="100"
          step="5"
          class="input w-24 mono"
          aria-label="远端最大允许音量上限"
          bind:value={mediaMaxVolumeDraft}
        />
        <button type="submit" class="btn btn-sm">应用</button>
      </form>
      <div class="row">
        <div class="main"><div class="name">允许远端调整播放进度</div><div class="sub">允许或禁止对端发送快进 / 跳转进度命令。</div></div>
        <Switch
          checked={mediaPolicy.allow_seek}
          label="允许远端调整播放进度"
          onchange={(v) =>
            void withToast(
              () => api.patchMediaPolicy({ allow_seek: v }).then((mp) => (mediaPolicy = mp)),
              "媒体进度控制策略已更新",
            )}
        />
      </div>
    {/if}
  </div>
{:else if tab === "network"}
  <div class="list-title">
    自建 E2E 盲中继（tetherly-relay）
    <span class="acts">
      <button type="button" class="btn btn-sm" disabled={relayLoading || relayBusy} onclick={() => void loadRelay(true)}>
        <Icon name="refresh" size={12} />刷新状态
      </button>
    </span>
  </div>
  <div class="list" data-testid="relay-settings-card">
    {#if relayLoading && !relay}
      <div class="empty">加载中继配置…</div>
    {:else if relayLoadError && !relay}
      <div class="row flex-wrap">
        <div class="main">
          <div class="name text-[var(--err)]">加载中继状态失败</div>
          <div class="sub">{relayLoadError}</div>
        </div>
        <button type="button" class="btn btn-sm" onclick={() => void loadRelay(true)}>重试</button>
      </div>
    {:else if relay}
      <div class="row flex-wrap">
        <div class="main">
          <div class="name flex flex-wrap items-center gap-2">
            <span>连接状态</span>
            <span class="badge {relay.connected ? 'badge-ok' : relay.enabled ? 'badge-warn' : ''}">
              {relay.connected ? "已连接" : relay.enabled ? "未连接" : "未启用"}
            </span>
            <span class="badge {relay.has_token ? 'badge-accent' : ''}">
              {relay.has_token ? "已配置 Token" : "无鉴权 Token"}
            </span>
            {#if relayEndpointInfo.configured}
              <span
                data-testid="relay-transport-badge"
                class="badge {relayEndpointInfo.transport === 'tls'
                  ? 'badge-ok'
                  : relayEndpointInfo.transport === 'plaintext'
                    ? 'badge-warn'
                    : 'badge-danger'}"
              >
                {relayEndpointInfo.transport === "tls"
                  ? "TLS 1.3"
                  : relayEndpointInfo.transport === "plaintext"
                    ? "明文 TCP"
                    : "不支持的协议"}
              </span>
            {/if}
          </div>
          <div class="sub">跨网段或 NAT 受限时通过自建盲中继转发端到端加密流量。</div>
        </div>
      </div>

      {#if showPlaintextTokenWarning}
        <div class="px-3.5 py-2" data-testid="relay-plaintext-token-warning">
          <AlertBanner
            tone="warning"
            title="明文 TCP 连接下配置了鉴权 Token"
            description="Token 将在未加密 TCP 连接中传输，存在凭据泄露风险；建议改用 relay+tls://host:45722 启用 TLS 1.3。"
            actionText="转为 relay+tls://"
            onaction={() => switchRelayTlsDraft(true)}
          />
        </div>
      {:else if showPlaintextNoTokenWarning}
        <div class="px-3.5 py-2" data-testid="relay-plaintext-warning">
          <AlertBanner
            tone="warning"
            title="中继服务器使用明文 TCP（未启用 TLS）"
            description="尽管端到端负载仍加密，但连接中继的控制信令与地址信息处于明文传输状态；公网环境建议改用 relay+tls://host:45722 启用 TLS 1.3。"
            actionText="转为 relay+tls://"
            onaction={() => switchRelayTlsDraft(true)}
          />
        </div>
      {:else if relayEndpointInfo.transport === "unsupported"}
        <div class="px-3.5 py-2" data-testid="relay-unsupported-scheme-warning">
          <AlertBanner
            tone="danger"
            title="中继地址协议前缀不受支持"
            description="仅支持明文 host:45721 或加密 relay+tls://host:45722（需小写 relay+tls://）。"
          />
        </div>
      {/if}

      {#if relay.last_error}
        <div class="row" role="alert">
          <span class="ic text-[var(--err)]"><Icon name="alert-triangle" size={15} /></span>
          <div class="main">
            <div class="name text-[var(--err)]">最近错误</div>
            <div class="sub break-all text-[var(--err)]">{relay.last_error}</div>
          </div>
        </div>
      {/if}

      <div class="row">
        <div class="main">
          <div class="name">启用自建盲中继</div>
          <div class="sub">开启后将保持与中继节点的长连接，并在配对二维码中附带中继兜底地址。</div>
        </div>
        <Switch checked={relay.enabled} aria-busy={relayBusy} label="启用自建盲中继" onchange={(v) => void toggleRelayEnabled(v)} />
      </div>

      <form
        class="flex flex-col"
        onsubmit={(e) => {
          e.preventDefault();
          void saveRelayConfig();
        }}
      >
        <div class="row flex-wrap gap-2">
          <div class="main min-w-[200px]">
            <label class="name" for="relay-addr">中继服务器地址</label>
            <div class="sub">
              支持明文 <span class="mono">host:45721</span> 或 TLS 1.3 加密
              <span class="mono">relay+tls://host:45722</span>（公网推荐）。
            </div>
          </div>
          <div class="acts flex-wrap">
            <input
              id="relay-addr"
              class="input w-64 mono"
              bind:value={relayAddrDraft}
              disabled={relayBusy}
              placeholder="relay+tls://relay.example.com:45722"
              aria-label="中继服务器地址"
            />
            <button
              type="button"
              class="btn btn-sm"
              data-testid="relay-tls-toggle"
              disabled={relayBusy}
              title={relayEndpointInfo.transport === "tls"
                ? "切换为明文 host:45721"
                : "切换为 TLS 1.3 (relay+tls://host:45722)"}
              onclick={() => switchRelayTlsDraft()}
            >
              <Icon name="shield" size={12} />
              {relayEndpointInfo.transport === "tls" ? "切换为明文 TCP" : "启用 relay+tls://"}
            </button>
          </div>
        </div>

        <div class="row flex-wrap gap-2">
          <div class="main min-w-[200px]">
            <label class="name" for="relay-token">鉴权 Token（可选）</label>
            <div class="sub">
              {relay.has_token ? "当前已保存 Token；留空保存将保留现有 Token。" : "服务端要求鉴权时填写，留空表示不设置。"}
            </div>
          </div>
          <div class="acts flex-wrap">
            <input
              id="relay-token"
              type="password"
              class="input w-52 mono"
              bind:value={relayTokenDraft}
              disabled={relayBusy}
              placeholder={relay.has_token ? "留空保持现有 Token" : "可选：输入 Token"}
              aria-label="中继鉴权 Token"
            />
            {#if relay.has_token}
              <button type="button" class="btn btn-sm btn-text btn-danger" disabled={relayBusy} onclick={() => void clearRelayToken()}>
                清除 Token
              </button>
            {/if}
            <button type="submit" class="btn btn-sm btn-primary" disabled={relayBusy}>保存配置</button>
          </div>
        </div>
      </form>
    {/if}
  </div>
{:else if tab === "maintenance"}
  <div class="list-title">
    自动更新（GitHub Releases）
    <span class="acts">
      <button
        type="button"
        class="btn btn-sm"
        disabled={updateLoading || updateBusy || isActiveUpdatePhase(updateStatus?.phase)}
        onclick={() => void checkUpdatesNow()}
      >
        <Icon name="refresh" size={12} />检查更新
      </button>
    </span>
  </div>
  <div class="list" data-testid="auto-update-card">
    {#if updateLoading && !updateStatus}
      <div class="empty">加载更新状态…</div>
    {:else if updateLoadError && !updateStatus}
      <div class="row flex-wrap">
        <div class="main">
          <div class="name text-[var(--err)]">获取更新状态失败</div>
          <div class="sub">{updateLoadError}</div>
        </div>
        <button type="button" class="btn btn-sm" onclick={() => void loadUpdateStatus()}>重试</button>
      </div>
    {:else if updateStatus}
      {@const ind = updatePhaseIndicator(updateStatus.phase)}
      <div class="row flex-wrap gap-2">
        <div class="main">
          <div class="name flex flex-wrap items-center gap-2">
            <span>当前版本 <span class="mono">v{updateStatus.current_version}</span></span>
            {#if updateStatus.latest_tag}
              <span class="badge {updateStatus.update_available ? 'badge-accent' : ''}">
                最新 {updateStatus.latest_tag}
              </span>
            {/if}
            <StatusIndicator status={ind.status} label={ind.label} />
          </div>
          <div class="sub">
            官方发布源 <span class="mono">{updateStatus.repo}</span>
            {#if updateStatus.last_checked_ms}
              · 上次检查 {new Date(updateStatus.last_checked_ms).toLocaleTimeString()}
            {/if}
          </div>
        </div>
        {#if updateStatus.can_self_update && (updateStatus.update_available || updateTagDraft.trim())}
          <button
            type="button"
            class="btn btn-sm btn-primary"
            disabled={updateBusy || isActiveUpdatePhase(updateStatus.phase)}
            onclick={() => (confirmAction = "apply_update")}
          >
            <Icon name="download" size={13} />
            立即更新{updateTagDraft.trim() ? `到 ${updateTagDraft.trim()}` : updateStatus.latest_tag ? `到 ${updateStatus.latest_tag}` : ""}
          </button>
        {/if}
      </div>

      {#if !updateStatus.can_self_update && updateStatus.unsupported_reason}
        <div class="row" role="status">
          <span class="ic text-amber-500"><Icon name="alert-triangle" size={15} /></span>
          <div class="main">
            <div class="name">当前架构不支持内置自动升级</div>
            <div class="sub">{updateStatus.unsupported_reason}</div>
          </div>
        </div>
      {/if}

      {#if isActiveUpdatePhase(updateStatus.phase)}
        {@const pct = updateStatus.bytes_total > 0 ? Math.min(100, Math.round((updateStatus.bytes_downloaded / updateStatus.bytes_total) * 100)) : null}
        <div class="row flex-col items-stretch gap-1.5">
          <ProgressBar
            value={updateStatus.phase === "downloading" ? pct : 100}
            status={updateStatus.phase === "error" ? "error" : "streaming"}
            label={
              updateStatus.phase === "downloading"
                ? `下载 ${updateStatus.active_asset ?? "release"} (${formatMb(updateStatus.bytes_downloaded)} / ${updateStatus.bytes_total > 0 ? formatMb(updateStatus.bytes_total) : "?"})`
                : ind.label
            }
          />
        </div>
      {/if}

      {#if updateStatus.last_error}
        <div class="row" role="alert">
          <span class="ic text-[var(--err)]"><Icon name="alert-triangle" size={15} /></span>
          <div class="main">
            <div class="name text-[var(--err)]">最近更新错误</div>
            <div class="sub break-all text-[var(--err)]">{updateStatus.last_error}</div>
          </div>
        </div>
      {/if}

      {#if updateStatus.release_notes || updateStatus.release_url}
        <div class="row flex-col items-start gap-1">
          <div class="flex w-full items-center justify-between gap-2">
            <span class="name">版本说明</span>
            {#if updateStatus.release_url}
              <a
                class="link text-[11.5px]"
                href={updateStatus.release_url}
                target="_blank"
                rel="noreferrer"
                onclick={(e) => {
                  if (isTauri() && updateStatus?.release_url) {
                    e.preventDefault();
                    void withToast(() => openExternalUrl(updateStatus!.release_url!));
                  }
                }}
              >
                GitHub Release <Icon name="external-link" size={11} />
              </a>
            {/if}
          </div>
          {#if updateStatus.release_notes}
            <pre class="mono max-h-32 w-full overflow-y-auto whitespace-pre-wrap rounded-lg bg-[var(--seg-track)] p-2 text-[11px] text-[var(--fg-2)]">{updateStatus.release_notes}</pre>
          {/if}
        </div>
      {/if}

      <div class="row">
        <div class="main">
          <div class="name">自动检查更新</div>
          <div class="sub">定时访问 GitHub Releases 检查官方新版本。</div>
        </div>
        <Switch
          checked={updateStatus.auto_check}
          aria-busy={updateBusy}
          label="自动检查更新"
          onchange={(v) => void patchUpdateCfg({ auto_check: v }, v ? "已开启自动检查更新" : "已关闭自动检查更新")}
        />
      </div>

      <div class="row">
        <div class="main">
          <div class="name">空闲时自动下载并安装</div>
          <div class="sub">检测到新版本且无远程投屏/文件传输时自动校验并热更新重启。</div>
        </div>
        <Switch
          checked={updateStatus.auto_install}
          aria-busy={updateBusy}
          label="空闲时自动下载并安装"
          onchange={(v) => void patchUpdateCfg({ auto_install: v }, v ? "已开启自动安装更新" : "已关闭自动安装更新")}
        />
      </div>

      <div class="row">
        <div class="main">
          <div class="name">检查频率</div>
          <div class="sub">后台轮询 GitHub Releases 的周期（使用 ETag 缓存省流）。</div>
        </div>
        <select
          class="field"
          aria-label="更新检查频率"
          value={String(updateStatus.check_interval_secs)}
          onchange={(e) => {
            const secs = Number(e.currentTarget.value);
            if (Number.isFinite(secs) && secs > 0) {
              void patchUpdateCfg({ check_interval_secs: secs }, "检查频率已更新");
            }
          }}
        >
          <option value="3600">每小时</option>
          <option value="21600">每 6 小时</option>
          <option value="86400">每天</option>
          {#if ![3600, 21600, 86400].includes(updateStatus.check_interval_secs)}
            <option value={String(updateStatus.check_interval_secs)}>
              自定义 ({updateStatus.check_interval_secs}s)
            </option>
          {/if}
        </select>
      </div>

      <div class="row flex-wrap gap-2">
        <div class="main min-w-[180px]">
          <label class="name" for="update-tag-override">指定 Release Tag（可选）</label>
          <div class="sub">留空则跟踪 Latest Release；如需安装指定正式 Tag 可填如 <span class="mono">v0.6.6</span>。</div>
        </div>
        <input
          id="update-tag-override"
          class="input w-40 mono"
          bind:value={updateTagDraft}
          disabled={updateBusy}
          placeholder="例如 v0.6.6"
          aria-label="指定 Release Tag"
        />
      </div>
    {/if}
  </div>

  <div class="list-title">Daemon 生命周期控制</div>
  <div class="list">
    <div class="row">
      <div class="main"><div class="name">重启本机 Daemon</div><div class="sub">安全重启守护进程（若已放好更新包则自动切换版本）。</div></div>
      <button type="button" class="btn btn-sm" onclick={() => (confirmAction = "restart")}>重启 Daemon</button>
    </div>
    <div class="row">
      <div class="main"><div class="name">关闭本机 Daemon</div><div class="sub">停止跨屏与网络后台服务；控制面将短暂离线。</div></div>
      <button type="button" class="btn btn-sm btn-danger" onclick={() => (confirmAction = "shutdown")}>关闭 Daemon</button>
    </div>
  </div>
{/if}

<ConfirmDialog
  open={!!confirmAction}
  title={
    confirmAction === "shutdown"
      ? "确认关闭 Daemon？"
      : confirmAction === "apply_update"
        ? `确认更新到 ${updateTagDraft.trim() || updateStatus?.latest_tag || "最新版本"}？`
        : "确认重启 Daemon？"
  }
  description={
    confirmAction === "shutdown"
      ? "关闭后控制端连接将断开，需要手动或由开机服务重新拉起。"
      : confirmAction === "apply_update"
        ? "Daemon 将从 GitHub Releases 下载官方构建、校验 SHA256SUMS 并在安装后自动热重启（耗时数十秒）。"
        : "当前跨屏会话与传输将暂时中断几秒钟。"
  }
  confirmText={
    confirmAction === "shutdown"
      ? "关闭"
      : confirmAction === "apply_update"
        ? "立即更新"
        : "立即重启"
  }
  tone={confirmAction === "shutdown" ? "danger" : confirmAction === "apply_update" ? "default" : "warning"}
  onconfirm={() => void runSystemAction()}
  oncancel={() => (confirmAction = null)}
/>
