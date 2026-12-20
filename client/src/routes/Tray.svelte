<script module lang="ts">
  export const TRAY_RESIZE_EPSILON_PX = 1;

  export type TraySize = { width: number; height: number };

  /**
   * Coalesce ResizeObserver / wake resize checks into one requestAnimationFrame
   * per frame and suppress redundant IPC emissions when (width, height) change
   * is within `epsilonPx` (preventing Win32 SetWindowPos / Tauri IPC storms).
   */
  export function createTrayResizeCoalescer(opts: {
    measure: () => TraySize | null;
    emit: (height: number) => void;
    scheduleFrame?: (cb: () => void) => number;
    cancelFrame?: (id: number) => void;
    epsilonPx?: number;
  }) {
    const epsilon = Math.max(1, opts.epsilonPx ?? TRAY_RESIZE_EPSILON_PX);
    const scheduleFrame =
      opts.scheduleFrame ??
      ((cb: () => void) =>
        typeof requestAnimationFrame === "function"
          ? requestAnimationFrame(cb)
          : (setTimeout(cb, 16) as unknown as number));
    const cancelFrame =
      opts.cancelFrame ??
      ((id: number) => {
        if (typeof cancelAnimationFrame === "function") cancelAnimationFrame(id);
        else clearTimeout(id);
      });

    let rafId: number | null = null;
    let lastSent: TraySize | null = null;
    let disposed = false;

    const flush = () => {
      rafId = null;
      if (disposed) return;
      const next = opts.measure();
      if (!next || next.height <= 0) return;
      if (
        lastSent !== null &&
        Math.abs(next.width - lastSent.width) <= epsilon &&
        Math.abs(next.height - lastSent.height) <= epsilon
      ) {
        return;
      }
      lastSent = { width: next.width, height: next.height };
      opts.emit(next.height);
    };

    const schedule = () => {
      if (disposed || rafId !== null) return;
      rafId = scheduleFrame(flush);
    };

    const cancel = () => {
      if (rafId !== null) {
        cancelFrame(rafId);
        rafId = null;
      }
    };

    const dispose = () => {
      disposed = true;
      cancel();
    };

    return { schedule, flush, dispose, cancel };
  }
</script>

<script lang="ts">
  // Menubar panel (§6.3 / §225): frameless 380-wide popover in Tauri / daemon NSPanel.
  import type { Device, FileOffers, PinGrant, RemoteSessionStatus, System } from "../lib/api/gen/api";
  import {
    deviceDisplayName,
    effectiveAlias,
    validateDisplayName,
    type DevicesState,
  } from "../lib/stores/devices";
  import type { InputState } from "../lib/stores/input";
  import { cursorAway, isDriven, isDriving, peerName } from "../lib/stores/input";
  import { initialPairing, type PairingState } from "../lib/stores/pairing";
  import type { TransfersState } from "../lib/stores/transfers";
  import type { LinkState } from "../lib/transport/transport";
  import type { SettingsState } from "../lib/stores/settings";
  import type { Api } from "../lib/api/client";
  import { copyToClipboard, pairUriContainsRelayToken } from "../lib/pairing";
  import { bytes } from "../lib/fmt";
  import { encodeQrMatrix, qrMatrixToSvgPath } from "../lib/qr";
  import { onMount, untrack } from "svelte";
  import { emitter } from "../lib/transport/traybridge";
  import { isTauri, listenTrayShown } from "../lib/transport/tauri";
  import { reconnectDaemon, restartDaemonService, type LinkDetail, type RestartDaemonResult } from "../lib/shell/bridge";
  import { formatOfflineReason } from "../lib/stores/link";
  import { brandLogo, brandName } from "../lib/brand";
  import EditableHeading from "../lib/ui/EditableHeading.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import AlertBanner from "../lib/ui/AlertBanner.svelte";

  let {
    devices,
    input,
    pairing = initialPairing(),
    transfers,
    offers = null,
    settings,
    system = null,
    link,
    linkDetail = null,
    api,
    onRefresh,
    onOffersChanged,
    onReconnect,
    onRestartDaemon,
    onSystemRenamed,
    onDeviceUpdated,
  }: {
    devices: DevicesState;
    input: InputState;
    pairing?: PairingState;
    transfers: TransfersState;
    offers?: FileOffers | null;
    settings: SettingsState;
    system?: System | null;
    link: LinkState;
    linkDetail?: LinkDetail | null;
    api: Api | null;
    onRefresh?: () => void;
    onOffersChanged?: () => void;
    onReconnect?: () => void | Promise<void>;
    onRestartDaemon?: () => void | RestartDaemonResult | Promise<void | RestartDaemonResult>;
    onSystemRenamed?: (name: string) => void;
    onDeviceUpdated?: (d: Device) => void;
  } = $props();

  const online = $derived([...devices.byId.values()].filter((d) => d.online && d.trusted && !d.blocked));
  const activeTransfers = $derived(
    transfers.transfers?.transfers.filter((t) => t.phase === "transferring" || t.phase === "verifying") ?? [],
  );
  const pendingOffers = $derived(offers?.offers ?? []);
  const paused = $derived(!!settings.settings && !settings.settings.general.advertise);

  const away = $derived(cursorAway(input.input));
  const driving = $derived(isDriving(input.input));
  const driven = $derived(isDriven(input.input));
  const locked = $derived(Boolean(input.input?.locked));
  const lockReason = $derived(input.input?.lock_reason ?? null);
  const lockMode = $derived(input.input?.lock_mode ?? "outbound_only");
  const injectDegraded = $derived(link === "live" && Boolean(input?.input?.inject_degraded));
  const lockExpiresAtMs = $derived(input.input?.lock_expires_at_ms ?? null);
  const lockRemainingMin = $derived(
    lockExpiresAtMs != null && lockExpiresAtMs > Date.now()
      ? Math.max(1, Math.ceil((lockExpiresAtMs - Date.now()) / 60_000))
      : null,
  );
  const peer = $derived(peerName(input.input, devices.byId));
  const stateLine = $derived.by(() => {
    if (link !== "live") return link === "offline" ? "daemon 未连接" : "重新同步…";
    if (!input.input) return "…";
    if (away) return peer ? `键鼠在 ${peer}` : "键鼠在对端";
    if (locked) return lockReason === "fullscreen" ? "全屏自动锁定" : "键鼠已锁定本机";
    if (paused) return "共享已暂停";
    return "键鼠在本机";
  });
  const stateSub = $derived.by(() => {
    if (link !== "live") return "等待本机 daemon";
    if (locked && !away) {
      if (lockRemainingMin != null) return `定时锁定剩余约 ${lockRemainingMin} 分钟`;
      return lockMode === "both" ? "双向禁止跨入与跨出" : "仅禁止本机跨出";
    }
    if (paused) return "设备对局域网不可见";
    if (away) return driving ? "点击「收回键鼠」或 Ctrl+Alt+Esc 收回" : "对端推到屏幕边缘即可跨到本机";
    if (driven) return `${peer ?? "对端"} 正在控制本机`;
    return online.length === 0 ? "共享中 · 等待设备" : `共享中 · ${online.length} 台在线`;
  });
  const tone = $derived(link !== "live" ? "err" : paused ? "warn" : away || driven || locked ? "info" : "ok");

  let toggling = $state(false);
  let locking = $state(false);
  let reclaiming = $state(false);
  let syncing = $state(false);
  let stoppingRemote = $state(false);
  let attachingPeer = $state<string | null>(null);
  let editingDeviceId = $state<string | null>(null);
  let editingLocalName = $state(false);
  let renamingLocal = $state(false);
  let restartingDaemon = $state(false);
  let reconnectingDaemon = $state(false);
  let renamingId = $state<string | null>(null);
  let actionError = $state<string | null>(null);
  let actionStatus = $state<string | null>(null);
  let statusTimer: ReturnType<typeof setTimeout> | null = null;
  let remoteSession = $state<RemoteSessionStatus | null>(null);
  let lastRemoteCheckMs = 0;
  let remoteFetchInFlight = false;
  let lastInputRole: string | null | undefined = undefined;
  const REMOTE_SESSION_STALE_MS = 15_000;
  const localMachineName = $derived(system?.name || settings.settings?.general.name || "");

  let trayPairOpen = $state(false);
  let trayPin = $state("");
  let trayPinGrant = $state<PinGrant | null>(null);
  let trayPinBusy = $state(false);
  let trayPinRemaining = $state(0);
  let trayPairBaselineIds = $state(new Set<string>());

  const trayPinActive = $derived(pairing.pairing?.pin_active === true);
  const effectiveTrayPinActive = $derived((trayPinActive && trayPinRemaining > 0) || Boolean(trayPin));
  const trayQrContainsRelayToken = $derived(pairUriContainsRelayToken(trayPinGrant?.pair_uri));

  const trayQrSvg = $derived.by(() => {
    if (!trayPin || !trayPinGrant?.pair_uri) return null;
    const matrix = encodeQrMatrix(trayPinGrant.pair_uri);
    return matrix ? qrMatrixToSvgPath(matrix) : null;
  });

  async function runTrayPin(op: () => Promise<PinGrant | null>) {
    trayPinBusy = true;
    actionError = null;
    try {
      const rep = await op();
      if (rep) {
        trayPin = rep.pin;
        trayPinGrant = rep;
        if (typeof rep.expires_in_secs === "number" && rep.expires_in_secs > 0) {
          trayPinRemaining = rep.expires_in_secs;
        }
      } else {
        trayPin = "";
        trayPinGrant = null;
      }
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      trayPinBusy = false;
      reportHeight();
    }
  }

  async function openTrayPairCard() {
    trayPairBaselineIds = new Set(
      [...devices.byId.values()]
        .filter((d) => d.trusted && !d.blocked)
        .map((d) => d.id),
    );
    trayPairOpen = true;
    reportHeight();
    if (!api || link !== "live" || trayPinBusy) return;
    await runTrayPin(async () => {
      if (untrack(() => pairing.pairing?.pin_active === true)) {
        try {
          return await api.pin();
        } catch {
          return await api.rotatePin();
        }
      }
      return await api.rotatePin();
    });
  }

  function closeTrayPairCard() {
    trayPairOpen = false;
    reportHeight();
  }

  function toggleTrayPairCard() {
    if (trayPairOpen) closeTrayPairCard();
    else void openTrayPairCard();
  }

  const rotateTrayPin = () => {
    if (!api || link !== "live" || trayPinBusy) return;
    void runTrayPin(() => api.rotatePin());
  };

  async function copyTrayPin() {
    if (!trayPin) return;
    if (await copyToClipboard(trayPin)) {
      showStatus("PIN 已复制到剪贴板");
    } else {
      actionError = "复制 PIN 失败，请手动选中复制";
    }
  }

  $effect(() => {
    if (!trayPairOpen) return;
    const exp = pairing.pairing?.pin_expires_in_secs ?? 0;
    if (trayPinActive && exp > 0) {
      trayPinRemaining = exp;
    } else if (!trayPinActive && !trayPin) {
      trayPinRemaining = 0;
    }
  });

  const trayCountingDown = $derived(trayPairOpen && effectiveTrayPinActive && trayPinRemaining > 0);
  $effect(() => {
    if (!trayCountingDown) return;
    const id = setInterval(() => {
      const next = Math.max(0, trayPinRemaining - 1);
      trayPinRemaining = next;
      if (next === 0) {
        trayPin = "";
        trayPinGrant = null;
        reportHeight();
      }
    }, 1000);
    return () => clearInterval(id);
  });

  let wasTrayPinActive = false;
  $effect(() => {
    if (!trayPairOpen) {
      wasTrayPinActive = false;
      return;
    }
    if (wasTrayPinActive && !trayPinActive) {
      trayPin = "";
      trayPinGrant = null;
    }
    wasTrayPinActive = trayPinActive;
  });

  $effect(() => {
    if (!trayPairOpen) return;
    for (const d of online) {
      if (!trayPairBaselineIds.has(d.id)) {
        showStatus(`已成功配对：${deviceDisplayName(d)}`);
        closeTrayPairCard();
        break;
      }
    }
  });

  $effect(() => {
    void trayPairOpen;
    void trayPin;
    void pendingOffers.length;
    void injectDegraded;
    reportHeight();
  });

  function showStatus(msg: string) {
    actionStatus = msg;
    if (statusTimer !== null) clearTimeout(statusTimer);
    statusTimer = setTimeout(() => {
      statusTimer = null;
      actionStatus = null;
    }, 2500);
  }

  const remotePeerLabel = $derived.by(() => {
    const pid = remoteSession?.peer_id;
    if (!pid) return "远端主机";
    const d = devices.byId.get(pid);
    return d ? deviceDisplayName(d) : pid;
  });

  let panelVisible = isTauri() ? false : typeof document === "undefined" ? true : !document.hidden;
  let remoteSessionDirty = false;
  let trayDirty = false;

  async function refreshRemoteSession(force = false) {
    if (!panelVisible || !api || link !== "live" || remoteFetchInFlight) return;
    const now = Date.now();
    if (!force && !remoteSession?.active && lastRemoteCheckMs > 0 && now - lastRemoteCheckMs <= REMOTE_SESSION_STALE_MS) {
      return;
    }
    remoteFetchInFlight = true;
    lastRemoteCheckMs = now;
    try {
      const res = await api.remoteSession();
      if (res && typeof res.active === "boolean") {
        remoteSession = res;
      }
    } catch {
      // ignore transient errors in compact tray panel
    } finally {
      remoteFetchInFlight = false;
    }
  }

  $effect(() => {
    const role = input.input?.role ?? null;
    if (api && link === "live") {
      const roleChanged = lastInputRole !== undefined && role !== lastInputRole;
      lastInputRole = role;
      if (lastRemoteCheckMs === 0 || roleChanged) {
        if (!panelVisible) {
          remoteSessionDirty = true;
        } else {
          void refreshRemoteSession(true);
        }
      }
    } else {
      lastInputRole = role;
    }
  });

  async function toggleShare() {
    if (!api || toggling || link !== "live") return;
    const on = settings.settings?.general.advertise ?? true;
    toggling = true;
    actionError = null;
    try {
      await api.patchSettings({ advertise: !on });
      emitter.send("tray-action", { action: "toggled", value: !on });
      showStatus(!on ? "已恢复局域网设备发现" : "已暂停局域网设备发现");
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      actionError = msg;
      emitter.send("tray-action", { action: "error", message: msg });
    } finally {
      toggling = false;
    }
  }

  async function reclaimInput() {
    if (!api || reclaiming) return;
    reclaiming = true;
    actionError = null;
    try {
      await api.releaseInput();
      showStatus("已收回键鼠控制");
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      reclaiming = false;
    }
  }

  async function toggleLock(durationSecs?: number) {
    if (!api || locking || link !== "live") return;
    locking = true;
    actionError = null;
    try {
      const rep = await api.setInputLock(
        durationSecs === undefined ? { toggle: true } : { locked: true, duration_secs: durationSecs },
      );
      showStatus(rep.locked ? "已锁定键鼠在本机" : "已解锁，恢复跨屏");
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      locking = false;
    }
  }

  async function syncClipboard() {
    if (!api || syncing) return;
    syncing = true;
    actionError = null;
    try {
      await api.syncClip({});
      showStatus("剪贴板同步请求已发送");
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      syncing = false;
    }
  }

  async function attachPeer(id: string) {
    if (!api || attachingPeer !== null) return;
    attachingPeer = id;
    actionError = null;
    try {
      await api.attachInput({ peer: id });
      const dev = devices.byId.get(id);
      showStatus(`已请求切入 ${dev ? deviceDisplayName(dev) : id}`);
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      attachingPeer = null;
    }
  }

  async function renameDevice(d: Device, rawNext: string) {
    if (!api || link !== "live" || renamingId !== null) return;
    const trimmed = rawNext.trim();
    if (trimmed.length > 0) {
      const err = validateDisplayName(trimmed);
      if (err) {
        actionError = err;
        throw new Error(err);
      }
    }
    const currentAlias = effectiveAlias(d);
    const clearToDefault = trimmed.length === 0 || trimmed === d.name;
    if (clearToDefault && !currentAlias) {
      return;
    }
    if (!clearToDefault && trimmed === currentAlias) {
      return;
    }
    renamingId = d.id;
    actionError = null;
    try {
      const updated = await api.patchDevice(d.id, { alias: clearToDefault ? "" : trimmed });
      if (updated && updated.id) {
        onDeviceUpdated?.(updated);
      }
      showStatus(clearToDefault ? `已恢复默认名称 ${d.name}` : `已重命名为 ${trimmed}`);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      actionError = msg;
      throw e;
    } finally {
      renamingId = null;
    }
  }

  async function renameLocalMachine(rawNext: string) {
    if (!api || link !== "live" || renamingLocal) return;
    const err = validateDisplayName(rawNext);
    if (err) {
      actionError = err;
      throw new Error(err);
    }
    const trimmed = rawNext.trim();
    if (trimmed === localMachineName) return;
    renamingLocal = true;
    actionError = null;
    try {
      await api.patchSettings({ name: trimmed });
      onSystemRenamed?.(trimmed);
      showStatus(`本机名称已改为 ${trimmed}`);
    } catch (e) {
      const msg = e instanceof Error ? e.message : String(e);
      actionError = msg;
      throw e;
    } finally {
      renamingLocal = false;
    }
  }

  async function handleTrayReconnect() {
    if (reconnectingDaemon) return;
    reconnectingDaemon = true;
    actionError = null;
    try {
      if (onReconnect) {
        await onReconnect();
      } else {
        if (isTauri()) await reconnectDaemon();
        onRefresh?.();
      }
      showStatus("已发起重连…");
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      reconnectingDaemon = false;
    }
  }

  async function handleTrayRestartDaemon() {
    if (restartingDaemon) return;
    restartingDaemon = true;
    actionError = null;
    try {
      const res = onRestartDaemon ? await onRestartDaemon() : await restartDaemonService();
      if (res && typeof res === "object" && "ok" in res) {
        if (res.ok) {
          if (!onRestartDaemon) onRefresh?.();
          showStatus("已拉起后台服务，正在重连…");
        } else {
          actionError = res.message || "重启后台服务失败";
        }
      } else if (!onRestartDaemon) {
        showStatus("已拉起后台服务，正在重连…");
      }
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      restartingDaemon = false;
      reportHeight();
    }
  }

  async function stopRemote() {
    if (!api || stoppingRemote) return;
    stoppingRemote = true;
    actionError = null;
    try {
      const next = await api.stopRemoteSession({ reason: "tray disconnect" });
      remoteSession = next;
      showStatus("已断开远程桌面");
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      stoppingRemote = false;
    }
  }

  const pct = (t: { transferred: number; total: number }) => (t.total > 0 ? Math.floor((t.transferred / t.total) * 100) : 0);
  let cancellingTransferId = $state<string | null>(null);
  let offerBusyId = $state<string | null>(null);
  async function decideTrayOffer(transferId: string, filename: string, accept: boolean) {
    if (!api || link !== "live" || offerBusyId) return;
    offerBusyId = transferId;
    actionError = null;
    try {
      if (accept) {
        await api.acceptOffer({ id: transferId });
      } else {
        await api.rejectOffer({ id: transferId });
      }
      showStatus(accept ? `已开始接收 ${filename}` : `已拒绝 ${filename}`);
      onOffersChanged?.();
      onRefresh?.();
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      offerBusyId = null;
      reportHeight();
    }
  }
  async function cancelTrayTransfer(transferId: string) {
    if (!api || link !== "live" || cancellingTransferId) return;
    cancellingTransferId = transferId;
    actionError = null;
    try {
      await api.cancelTransfer(transferId);
      showStatus("已取消传输");
    } catch (e) {
      actionError = e instanceof Error ? e.message : String(e);
    } finally {
      cancellingTransferId = null;
    }
  }
  const openMain = () => emitter.send("tray-action", { action: "open-main" });
  const openDiagnosticsInput = () =>
    emitter.send("tray-action", { action: "open-main", route: "diagnostics?tab=input" });
  const openRemoteMain = (peerId?: string | null) =>
    emitter.send("tray-action", peerId ? { action: "open-main", route: "remote", peer: peerId } : { action: "open-main", route: "remote" });
  const quit = () => emitter.send("tray-action", { action: "quit" });
  const refresh = () => {
    trayDirty = false;
    onRefresh?.();
    void refreshRemoteSession(true);
    reportHeight();
  };

  let panelEl = $state<HTMLElement | null>(null);
  let topEl = $state<HTMLElement | null>(null);
  let viewEl = $state<HTMLElement | null>(null);
  let stackEl = $state<HTMLElement | null>(null);
  let footEl = $state<HTMLElement | null>(null);
  let scheduleResize: (() => void) | null = null;
  let cancelScheduledResize: (() => void) | null = null;
  function reportHeight() {
    if (!panelVisible) return;
    scheduleResize?.();
  }
  function measureAndResize() {
    reportHeight();
  }
  function measureTraySize(): TraySize | null {
    if (!panelVisible || !topEl || !viewEl || !stackEl || !footEl) return null;
    const cs = getComputedStyle(viewEl);
    const pad = (parseFloat(cs.paddingTop) || 0) + (parseFloat(cs.paddingBottom) || 0);
    const height = Math.ceil(topEl.offsetHeight + stackEl.offsetHeight + pad + footEl.offsetHeight);
    const width = Math.ceil(panelEl?.offsetWidth ?? viewEl.offsetWidth ?? 0);
    return { width, height };
  }
  onMount(() => {
    let alive = true;
    const coalescer = createTrayResizeCoalescer({
      measure: measureTraySize,
      emit: (height) => emitter.send("tray-action", { action: "resize", height }),
    });
    scheduleResize = coalescer.schedule;
    cancelScheduledResize = coalescer.cancel;
    const setPanelVisible = (visible: boolean, options?: { dirty?: boolean }) => {
      if (options?.dirty) {
        trayDirty = true;
      }
      const wasVisible = panelVisible;
      panelVisible = visible;
      if (!visible) {
        editingDeviceId = null;
        editingLocalName = false;
        cancelScheduledResize?.();
        return;
      }
      const becameVisible = !wasVisible;
      if (!becameVisible && !options?.dirty) return;
      if (trayDirty) {
        trayDirty = false;
        onRefresh?.();
        remoteSessionDirty = true;
      }
      if (becameVisible || remoteSessionDirty) {
        const forceRemote = remoteSessionDirty;
        remoteSessionDirty = false;
        void refreshRemoteSession(forceRemote);
      }
      measureAndResize();
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        if (trayPairOpen) {
          closeTrayPairCard();
          return;
        }
        if (editingDeviceId !== null || editingLocalName) {
          editingDeviceId = null;
          editingLocalName = false;
          return;
        }
        const activeTag = (document.activeElement as HTMLElement | null)?.tagName;
        if (activeTag === "INPUT" || activeTag === "TEXTAREA") return;
        emitter.send("tray-action", { action: "close" });
      }
    };
    const tauriMode = isTauri();
    const onFocus = () => setPanelVisible(true);
    const onBlur = () => setPanelVisible(false);
    const onVisChange = () => {
      if (typeof document === "undefined") return;
      setPanelVisible(!document.hidden);
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("focus", onFocus);
    if (!tauriMode) {
      window.addEventListener("blur", onBlur);
      if (typeof document !== "undefined") {
        document.addEventListener("visibilitychange", onVisChange);
      }
    }
    const unsubShown = tauriMode ? listenTrayShown(() => setPanelVisible(true)) : null;
    const extraUnsubs: Array<() => void> = [];
    if (tauriMode) {
      const tauriEvt = (
        globalThis as {
          __TAURI__?: {
            event?: { listen?: (ev: string, h: (e: { payload: unknown }) => void) => Promise<() => void> };
          };
        }
      ).__TAURI__?.event;
      const bindTauri = (channel: string, handler: (payload: unknown) => void) => {
        if (!tauriEvt?.listen) return;
        void tauriEvt
          .listen(channel, (e) => {
            if (!alive) return;
            handler(e?.payload);
          })
          .then((u) => {
            if (!alive) {
              u();
            } else {
              extraUnsubs.push(u);
            }
          })
          .catch(() => {});
      };
      const onTrayVisibility = (payload: unknown) => {
        const p = payload as { visible?: unknown; dirty?: unknown } | null;
        if (!p || typeof p !== "object" || typeof p.visible !== "boolean") return;
        setPanelVisible(p.visible, { dirty: p.dirty === true });
      };
      bindTauri("tray-visibility", onTrayVisibility);
      bindTauri("tetherly://tray-visibility", onTrayVisibility);
      bindTauri("tray-shown", () => setPanelVisible(true));
      const onTrayDirty = () => {
        if (panelVisible) {
          trayDirty = false;
          onRefresh?.();
          void refreshRemoteSession(true);
          measureAndResize();
        } else {
          trayDirty = true;
        }
      };
      bindTauri("tray-dirty", onTrayDirty);
      bindTauri("tetherly://tray-dirty", onTrayDirty);
    }
    const ro =
      typeof ResizeObserver !== "undefined"
        ? new ResizeObserver(() => {
            if (panelVisible) reportHeight();
          })
        : null;
    if (ro) {
      for (const el of [topEl, stackEl, footEl]) if (el) ro.observe(el);
      if (panelVisible) reportHeight();
    }
    return () => {
      alive = false;
      scheduleResize = null;
      cancelScheduledResize = null;
      if (statusTimer !== null) clearTimeout(statusTimer);
      coalescer.dispose();
      ro?.disconnect();
      unsubShown?.();
      for (const u of extraUnsubs.splice(0)) {
        try {
          u();
        } catch {
          // ignore unlisten error
        }
      }
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("focus", onFocus);
      if (!tauriMode) {
        window.removeEventListener("blur", onBlur);
        if (typeof document !== "undefined") {
          document.removeEventListener("visibilitychange", onVisChange);
        }
      }
    };
  });
</script>

<div class="tp" bind:this={panelEl} data-testid="tray-panel">
  <header class="tp-top" bind:this={topEl}>
    <div class="tp-brand">
      <img src={brandLogo} alt="" width="18" height="18" draggable="false" />
      <span>{brandName}</span>
    </div>
    <div class="tp-actions">
      <button
        type="button"
        class="tp-ic {trayPairOpen ? 'text-[var(--accent)]' : ''}"
        title="客户端内扫码配对（二维码 / PIN）"
        aria-label="配对新设备"
        aria-pressed={trayPairOpen}
        disabled={!api || link !== "live"}
        data-testid="tray-pair-toggle"
        onclick={toggleTrayPairCard}
      ><Icon name="qr-code" size={14} /></button>
      <button type="button" class="tp-ic" title="同步剪贴板" aria-label="同步剪贴板" disabled={!api || syncing || link !== "live"} onclick={syncClipboard}><Icon name="clipboard" size={14} /></button>
      <button type="button" class="tp-ic" title="刷新" aria-label="刷新" onclick={refresh}><Icon name="refresh" size={14} /></button>
      <button type="button" class="tp-ic" title="打开主窗口" aria-label="打开主窗口" onclick={openMain}><Icon name="external-link" size={14} /></button>
    </div>
  </header>

  <main class="tp-view" bind:this={viewEl}>
    <div class="tp-stack" bind:this={stackEl}>
      {#if actionError}
        <div class="rounded-lg border border-[var(--err)]/40 bg-[var(--err)]/10 px-2.5 py-1.5 text-[11.5px] text-[var(--err)]" role="alert" data-testid="tray-error">
          操作失败：{actionError}
        </div>
      {/if}
      {#if actionStatus}
        <div class="rounded-lg border border-[var(--ok)]/40 bg-[var(--ok)]/10 px-2.5 py-1.5 text-[11.5px] text-[var(--fg)]" role="status" data-testid="tray-status">
          {actionStatus}
        </div>
      {/if}
      {#if link !== "live"}
        <section
          class="rounded-xl border border-[var(--err)]/35 bg-[var(--err)]/8 px-2.5 py-2"
          role="alert"
          data-testid="tray-offline-banner"
        >
          <div class="text-[11.5px] font-semibold text-[var(--fg)]">
            {link === "offline" ? "后台服务未连接" : "正在连接后台服务…"}
          </div>
          <div class="mt-0.5 text-[11px] leading-snug text-[var(--fg-2)]">
            {formatOfflineReason(linkDetail, link)}
          </div>
          <div class="mt-2 flex items-center gap-1.5">
            <button
              type="button"
              class="btn btn-sm btn-primary"
              disabled={restartingDaemon}
              data-testid="tray-restart-daemon"
              onclick={() => void handleTrayRestartDaemon()}
            >{restartingDaemon ? "重启中…" : "重启后台服务"}</button>
            <button
              type="button"
              class="btn btn-sm"
              disabled={reconnectingDaemon}
              data-testid="tray-reconnect"
              onclick={() => void handleTrayReconnect()}
            >{reconnectingDaemon ? "重连中…" : "立即重连"}</button>
          </div>
        </section>
      {/if}
      {#if injectDegraded}
        <section
          class="rounded-xl border border-amber-500/35 bg-amber-500/10 px-2.5 py-2"
          role="alert"
          data-testid="tray-inject-degraded-banner"
        >
          <div class="flex items-center justify-between gap-2">
            <div class="min-w-0">
              <div class="text-[11.5px] font-semibold text-[var(--fg)]">SendInput 受第三方钩子延迟</div>
              <div class="mt-0.5 text-[11px] leading-snug text-[var(--fg-2)]">
                自由光标已自动切换至 SetCursorPos 快速路径降级优化
              </div>
            </div>
            <button
              type="button"
              class="btn btn-sm shrink-0"
              data-testid="tray-inject-diag-btn"
              onclick={openDiagnosticsInput}
            >键鼠诊断</button>
          </div>
        </section>
      {/if}
      {#if link === "live" && remoteSession?.active}
        <section class="list" data-testid="tray-remote-bar">
          <div class="row compact">
            <span class="tp-dot info"></span>
            <div class="main">
              <div class="name truncate">远程桌面 · {remotePeerLabel}</div>
              <div class="sub">
                {remoteSession.preset ? `${remoteSession.preset}` : "会话进行中"}{remoteSession.rtt_ms != null ? ` · ${remoteSession.rtt_ms}ms` : ""}
              </div>
            </div>
            <div class="acts">
              <button
                type="button"
                class="btn btn-sm btn-primary"
                data-testid="tray-remote-view"
                onclick={() => openRemoteMain(remoteSession?.peer_id)}
              >查看画面</button>
              <button
                type="button"
                class="btn btn-sm btn-danger"
                disabled={!api || stoppingRemote}
                data-testid="tray-remote-stop"
                onclick={stopRemote}
              >断开远程</button>
            </div>
          </div>
        </section>
      {/if}
      <section class="list">
        {#if localMachineName}
          <div class="row compact" data-testid="tray-local-name">
            <span class="ic"><Icon name="home" size={14} /></span>
            <span class="text-[11px] text-[var(--muted)] shrink-0">本机</span>
            <div class="main min-w-0">
              <EditableHeading
                size="sm"
                value={localMachineName}
                placeholder="输入本机名称"
                title="点击重命名本机"
                ariaLabel={`重命名本机 ${localMachineName}`}
                disabled={!api || link !== "live" || renamingLocal}
                busy={renamingLocal}
                showControls={true}
                editing={editingLocalName}
                onEditChange={(open) => {
                  editingLocalName = open;
                }}
                onCommit={(next) => renameLocalMachine(next)}
              />
            </div>
          </div>
        {/if}
        <div class="row">
          <span class="tp-dot {tone}"></span>
          <div class="main">
            <div class="name" data-testid="tray-state">{stateLine}</div>
            <div class="sub" data-testid="tray-sub">{stateSub}</div>
          </div>
          <div class="acts">
            {#if away && driving}
              <button type="button" class="btn btn-primary" disabled={!api || reclaiming || link !== "live"} onclick={reclaimInput} data-testid="tray-reclaim">收回键鼠</button>
            {/if}
            <button
              type="button"
              class="btn {paused ? 'btn-primary' : ''}"
              disabled={!api || toggling || link !== "live"}
              aria-busy={toggling}
              title={paused ? "恢复局域网 mDNS 设备发现广播" : "暂停局域网 mDNS 设备发现广播（不影响已配对连接）"}
              onclick={toggleShare}
              data-testid="tray-toggle"
            >{paused ? "恢复发现" : "暂停发现"}</button>
          </div>
        </div>
        <div class="row compact">
          <button
            type="button"
            class="btn btn-sm {locked ? 'btn-primary' : ''}"
            disabled={!api || locking || link !== "live"}
            aria-busy={locking}
            onclick={() => void toggleLock()}
            data-testid="tray-lock-toggle"
          >
            <Icon name={locked ? "unlock" : "lock"} size={12} />
            <span>{locked ? "解锁跨屏" : "锁在本机"}</span>
          </button>
          <div class="ml-auto flex items-center gap-1">
            {#if !locked}
              <button
                type="button"
                class="btn btn-sm"
                disabled={!api || locking || link !== "live"}
                onclick={() => void toggleLock(900)}
                data-testid="tray-lock-15m"
              >15分</button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={!api || locking || link !== "live"}
                onclick={() => void toggleLock(3600)}
                data-testid="tray-lock-1h"
              >1小时</button>
              <button
                type="button"
                class="btn btn-sm"
                disabled={!api || locking || link !== "live"}
                onclick={() => void toggleLock(0)}
                data-testid="tray-lock-forever"
              >一直</button>
            {:else if lockRemainingMin != null}
              <span class="badge mono">{lockRemainingMin} 分钟后解锁</span>
            {:else}
              <span class="badge">{lockReason === "fullscreen" ? "全屏锁定中" : lockMode === "both" ? "双向全锁" : "仅锁跨出"}</span>
            {/if}
          </div>
        </div>
      </section>

      {#if trayPairOpen}
        <section class="list" data-testid="tray-pair-card">
          <div class="row compact">
            <span class="ic text-[var(--accent)]"><Icon name="qr-code" size={14} /></span>
            <span class="name text-[12px]">扫码配对</span>
            {#if effectiveTrayPinActive}
              <span class="badge badge-ok mono text-[10px]">{trayPinRemaining}s</span>
            {/if}
            <div class="acts ml-auto">
              <button
                type="button"
                class="btn btn-sm"
                onclick={() => emitter.send("tray-action", { action: "open-main", route: "pair" })}
              >大窗口</button>
              <button
                type="button"
                class="icon"
                aria-label="收起扫码配对"
                onclick={closeTrayPairCard}
              ><Icon name="x" size={13} /></button>
            </div>
          </div>
          <div class="px-3 pb-3 pt-1 flex flex-col items-center gap-2 text-center">
            {#if trayPinBusy && !trayPin}
              <div class="py-4 text-[11.5px] text-[var(--muted)]">正在生成配对二维码…</div>
            {:else if trayPin}
              {#if trayQrSvg && trayPinGrant?.pair_uri}
                <div class="bg-white p-2 rounded-lg inline-flex shadow-xs" data-testid="tray-pair-qr">
                  <svg
                    width="132"
                    height="132"
                    viewBox="0 0 {trayQrSvg.viewBoxSize} {trayQrSvg.viewBoxSize}"
                    shape-rendering="crispEdges"
                    role="img"
                    aria-label="托盘扫码配对二维码"
                    class="text-black"
                  >
                    <path d={trayQrSvg.path} fill="currentColor" />
                  </svg>
                </div>
              {:else if trayPinGrant?.pair_uri}
                <div class="text-[11px] text-[var(--muted)]" data-testid="tray-pair-qr-fallback">
                  配对链接过长，请点击右上角「大窗口」复制配对链接或直接输入 PIN。
                </div>
              {/if}
              {#if trayQrContainsRelayToken}
                <div class="w-full text-left" data-testid="tray-pair-relay-token-warning">
                  <AlertBanner
                    tone="warning"
                    title="二维码含共享 relay token"
                    description="仅通过受信任渠道分享；若泄露，请轮换 relay token 并重新配对。"
                  />
                </div>
              {/if}
              <div class="mono text-[18px] font-semibold tracking-[0.22em] select-all" data-testid="tray-pair-pin">{trayPin}</div>
              <div class="flex items-center justify-center gap-1.5">
                <button type="button" class="btn btn-sm" onclick={() => void copyTrayPin()}>
                  <Icon name="copy" size={12} />复制 PIN
                </button>
                <button type="button" class="btn btn-sm btn-primary" disabled={trayPinBusy} onclick={rotateTrayPin}>
                  <Icon name="refresh" size={12} />轮换
                </button>
              </div>
            {:else}
              <div class="py-2 text-[11.5px] text-[var(--muted)]">PIN 窗口已关闭</div>
              <button type="button" class="btn btn-sm btn-primary" disabled={trayPinBusy} onclick={rotateTrayPin}>生成 PIN</button>
            {/if}
          </div>
        </section>
      {/if}

      <section class="list">
        <div class="list-title">设备</div>
        {#if online.length === 0}
          <div class="empty flex flex-col items-center gap-2">
            <span>没有在线设备</span>
            {#if !trayPairOpen}
              <button
                type="button"
                class="btn btn-sm btn-primary"
                disabled={!api || link !== "live"}
                data-testid="tray-empty-pair"
                onclick={() => void openTrayPairCard()}
              >
                <Icon name="qr-code" size={12} />配对新设备
              </button>
            {/if}
          </div>
        {:else}
          {#each online as d (d.id)}
            <div class="row compact hov {link !== 'live' ? 'opacity-50' : ''}" data-testid="tray-device">
              <span class="ic"><Icon name="monitor" size={14} /></span>
              <div class="main min-w-0">
                <EditableHeading
                  size="sm"
                  value={effectiveAlias(d) ?? d.name}
                  displayValue={deviceDisplayName(d)}
                  placeholder={d.name}
                  title={effectiveAlias(d) ? `点击改名（原主机名：${d.name}）` : "点击改名"}
                  ariaLabel={`重命名 ${deviceDisplayName(d)}`}
                  disabled={!api || link !== "live" || (renamingId !== null && renamingId !== d.id)}
                  busy={renamingId === d.id}
                  allowEmpty={true}
                  showControls={true}
                  editing={editingDeviceId === d.id}
                  onEditChange={(open) => {
                    editingDeviceId = open ? d.id : editingDeviceId === d.id ? null : editingDeviceId;
                  }}
                  onCommit={(next) => renameDevice(d, next)}
                />
              </div>
              {#if editingDeviceId !== d.id}
                <span class="val mono mr-1">{d.rtt_ms != null ? `${d.rtt_ms}ms` : ""}</span>
                <div class="acts">
                  <button
                    type="button"
                    class="btn btn-sm"
                    title="打开远程桌面"
                    disabled={link !== "live"}
                    data-testid="tray-remote"
                    onclick={() => emitter.send("tray-action", { action: "open-main", route: "remote", peer: d.id })}
                  >远程</button>
                  <button type="button" class="btn btn-sm" disabled={!api || attachingPeer !== null || link !== "live"} onclick={() => attachPeer(d.id)}>切入</button>
                </div>
              {/if}
            </div>
          {/each}
        {/if}
      </section>

      {#if pendingOffers.length > 0}
        <section class="list" data-testid="tray-offers">
          <div class="list-title">待接收文件 <span class="badge badge-warn">{pendingOffers.length}</span></div>
          {#each pendingOffers as o (o.transfer_id)}
            <div class="row hov flex-wrap" data-testid="tray-offer">
              <span class="ic text-amber-500"><Icon name="inbox" size={14} /></span>
              <div class="main min-w-0">
                <div class="name truncate">{o.filename}</div>
                <div class="sub truncate">{o.peer_alias || o.peer} · {bytes(o.size)}</div>
              </div>
              <div class="acts">
                <button
                  type="button"
                  class="btn btn-sm btn-primary"
                  disabled={!api || link !== "live" || offerBusyId === o.transfer_id}
                  onclick={() => void decideTrayOffer(o.transfer_id, o.filename, true)}
                >接收</button>
                <button
                  type="button"
                  class="btn btn-sm btn-text text-red-500"
                  disabled={!api || link !== "live" || offerBusyId === o.transfer_id}
                  onclick={() => void decideTrayOffer(o.transfer_id, o.filename, false)}
                >拒绝</button>
              </div>
            </div>
          {/each}
        </section>
      {/if}

      <section class="list">
        <div class="list-title">传输</div>
        {#if activeTransfers.length === 0}
          <div class="empty">没有进行中的传输</div>
        {:else}
          {#each activeTransfers as t (t.transfer_id)}
            <div class="row" data-testid="tray-transfer">
              <span class="ic"><Icon name={t.direction === "inbound" ? "download" : "upload"} size={14} /></span>
              <div class="main min-w-0">
                <div class="name truncate">{t.filename}</div>
                <div class="tp-bar"><i style="width: {pct(t)}%"></i></div>
                <div class="sub mono truncate">
                  {bytes(t.transferred)} / {bytes(t.total)}{t.speed_bps > 0 ? ` · ${bytes(t.speed_bps)}/s` : ""}
                </div>
              </div>
              <span class="val mono">{pct(t)}%</span>
              <button
                type="button"
                class="btn btn-sm btn-text text-red-500"
                data-testid="tray-transfer-cancel"
                aria-label="取消传输 {t.filename}"
                disabled={!api || link !== "live" || cancellingTransferId === t.transfer_id}
                onclick={() => void cancelTrayTransfer(t.transfer_id)}
              >
                取消
              </button>
            </div>
          {/each}
        {/if}
      </section>
    </div>
  </main>

  <footer class="tp-foot" bind:this={footEl}>
    <button type="button" class="tp-txt" onclick={openMain} data-testid="tray-open">打开主窗口</button>
    <button type="button" class="tp-txt" onclick={quit} data-testid="tray-quit">退出</button>
  </footer>
</div>

<style>
  .tp {
    --card-edge: 0 0 0 1px rgba(0, 0, 0, 0.05), 0 1px 2px rgba(0, 0, 0, 0.04);
    display: flex;
    flex-direction: column;
    height: 100%;
    background: color-mix(in srgb, var(--bg) 93%, transparent);
    color: var(--fg);
    font-size: 13px;
    border-radius: 12px;
    overflow: hidden;
    contain: layout style;
    box-shadow: inset 0 0 0 1px var(--line-2);
  }
  :global(html.dark) .tp {
    --card-edge: inset 0 0 0 1px rgba(255, 255, 255, 0.06);
  }
  .tp-top {
    display: flex;
    align-items: center;
    min-height: 46px;
    padding: 6px 6px 4px 12px;
  }
  .tp-brand { display: flex; align-items: center; gap: 7px; font-weight: 600; font-size: 13px; }
  .tp-brand img { border-radius: 5px; }
  .tp-actions { margin-left: auto; display: flex; align-items: center; gap: 2px; }
  .tp-ic {
    width: 28px; height: 28px; display: inline-flex; align-items: center; justify-content: center;
    border: 0; border-radius: 7px; background: transparent; color: var(--muted); cursor: pointer;
  }
  .tp-ic:hover:not(:disabled) { background: var(--pill); color: var(--fg); }
  .tp-ic:disabled { opacity: 0.4; cursor: not-allowed; }
  .tp-view { flex: 1; min-height: 0; overflow-y: auto; padding: 2px 10px 8px; }
  .tp-stack { display: flex; flex-direction: column; gap: 8px; }
  .tp-dot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; background: var(--offline); }
  .tp-dot.ok { background: var(--ok); }
  .tp-dot.warn { background: var(--warn); }
  .tp-dot.err { background: var(--err); }
  .tp-dot.info { background: var(--accent); }
  .tp-bar { height: 4px; margin-top: 5px; border-radius: 2px; background: var(--seg-track); overflow: hidden; }
  .tp-bar > i { display: block; height: 100%; background: var(--accent); border-radius: 2px; }
  .tp-foot {
    display: flex; align-items: center; justify-content: space-between;
    padding: 8px 14px 10px; border-top: 1px solid var(--line-2);
  }
  .tp-txt {
    border: 0; background: transparent; padding: 4px 6px; border-radius: 6px;
    color: var(--fg-2); font: inherit; font-size: 12.5px; cursor: pointer;
  }
  .tp-txt:hover { background: var(--pill); color: var(--fg); }
</style>
