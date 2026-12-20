<script module lang="ts">
  import type { LinkState } from "./lib/transport/transport";

  export const WAKE_HYDRATE_STALE_MS = 15_000;
  export const WAKE_HYDRATE_DEBOUNCE_MS = 250;

  /**
   * Decide whether a window-visibility / focus wake should fire REST hydration.
   * When SSE is live and recently synced, cached store state is already fresh
   * and tray/window opens can render in 0ms without firing redundant requests.
   */
  export function shouldWakeHydrate(opts: {
    linkState: LinkState;
    hydratedOnce: boolean;
    lastSyncMs: number;
    lastWakeMs: number;
    nowMs: number;
    staleMs?: number;
    debounceMs?: number;
    allowFastWake?: boolean;
  }): boolean {
    const staleMs = opts.staleMs ?? WAKE_HYDRATE_STALE_MS;
    const debounceMs = opts.debounceMs ?? WAKE_HYDRATE_DEBOUNCE_MS;
    if (opts.nowMs - opts.lastWakeMs < debounceMs) return false;
    if (!opts.hydratedOnce) return true;
    if (opts.allowFastWake === false) return true;
    if (opts.linkState !== "live") return true;
    if (opts.lastSyncMs <= 0) return true;
    return opts.nowMs - opts.lastSyncMs > staleMs;
  }
</script>

<script lang="ts">
  import { isShelfInvalidation } from "./lib/shelf";
  import { onMount } from "svelte";
  import { HttpTransport, setApiToken } from "./lib/transport/http";
  import {
    TauriTransport,
    isTauri,
    listenNavigateAsync,
    listenSyncClip,
    listenTrayError,
    listenTrayShown,
    listenWindowVisibility,
  } from "./lib/transport/tauri";
  import {
    openPhoneMirrorWindow,
    parseNavTarget,
    reconnectDaemon,
    restartDaemonService,
    takePendingNav,
    type RestartDaemonResult,
  } from "./lib/shell/bridge";
  import { parsePhoneMirrorHash } from "./lib/remote/phoneMirror";
  import type { PairingDialPrefill } from "./lib/pairing";
  import { isUpdateTerminalTransition, patchUpdateStatusFromEvent } from "./lib/updateStatus";
  import { formatOfflineReason, lastSeq, linkDetail, linkState, subscribeLinkDetail } from "./lib/stores/link";
  import { applyEvent, applySnapshot, deviceDisplayName, initialDevices, type DevicesState } from "./lib/stores/devices";
  import { applyEvent as sysEvent, applySnapshot as sysSnapshot, initialSystem, type SystemState } from "./lib/stores/system";
  import { applyEvent as pairEvent, applySnapshot as pairSnapshot, initialPairing, type PairingState } from "./lib/stores/pairing";
  import { applyEvent as inputEvent, applySnapshot as inputSnapshot, initialInput, type InputState } from "./lib/stores/input";
  import { applyEvent as transfersEvent, initialTransfers, type TransfersState } from "./lib/stores/transfers";
  import { applyEvent as inboxEvent, initialInbox, type InboxState } from "./lib/stores/inbox";
  import { applyEvent as layoutEvent, initialLayout, type LayoutState } from "./lib/stores/layout";
  import { applyEvent as settingsEvent, initialSettings, type SettingsState } from "./lib/stores/settings";
  import { applyEvent as activityEvent, initialActivity, type ActivityState } from "./lib/stores/activity";
  import {
    CORE_SLICES,
    HYDRATED_SECTIONS,
    hydrateCoreSnapshot,
    hydrateSections,
    sectionOf,
    type CoreSlice,
    type HydratedSection,
  } from "./lib/stores/hydrate";
  import type {
    AirPlayStatus,
    Device,
    FileOffers,
    HotkeysConfigDto,
    MediaStateDto,
    Snapshot,
    UpdateStatus,
  } from "./lib/api/gen/api";
  import { Api } from "./lib/api/client";
  import type { Transport } from "./lib/transport/transport";
  import { formatChordForDisplay } from "./lib/ui/hotkeys";
  import { brandLogo, brandName } from "./lib/brand";
  import AlertBanner from "./lib/ui/AlertBanner.svelte";
  import Icon from "./lib/ui/Icon.svelte";
  import ToastStack from "./lib/ui/ToastStack.svelte";
  import CommandPalette, { type PaletteItem } from "./lib/ui/CommandPalette.svelte";
  import PairingModal from "./lib/ui/PairingModal.svelte";
  import ShortcutsOverlay, { type ShortcutGroup } from "./lib/ui/ShortcutsOverlay.svelte";
  import { pushToast, withToast } from "./lib/ui/toast";
  import { applyTheme, type ThemeMode } from "./lib/ui/theme";
  import Overview from "./routes/Overview.svelte";
  import Devices from "./routes/Devices.svelte";
  import RemoteDesktop from "./routes/RemoteDesktop.svelte";
  import Diagnostics from "./routes/Diagnostics.svelte";
  import Transfers from "./routes/Transfers.svelte";
  import Inbox from "./routes/Inbox.svelte";
  import Layout from "./routes/Layout.svelte";
  import Settings from "./routes/Settings.svelte";
  import Activity from "./routes/Activity.svelte";
  import Tray from "./routes/Tray.svelte";
  import PhoneMirror from "./routes/PhoneMirror.svelte";

  export type SseEventRecord = {
    uid: number;
    id: number;
    type: string;
    tsMs: number;
    summary: string;
  };

  // Tray panel mode: the shell (or the daemon's own menubar panel, §225)
  // opens the frameless 380-wide window at index with the #tray fragment
  // (§6.3) — the compact single-screen view replaces sidebar + header.
  const isTrayPanel = $state(/^#tray(?:&|$)/.test(location.hash));
  const isPhoneMirror = $state(parsePhoneMirrorHash(location.hash).isMirror);
  document.documentElement.dataset.tray = isTrayPanel ? "panel" : "main";
  document.documentElement.dataset.mirror = isPhoneMirror ? "1" : "";

  function readFragmentToken(): string | null {
    const m = /(?:^#|&)token=([^&]*)/.exec(location.hash);
    if (!m) return null;
    const t = decodeURIComponent(m[1]);
    let keep = "";
    if (isTrayPanel) {
      keep = "#tray";
    } else if (isPhoneMirror) {
      const stripped = location.hash.replace(/&token=[^&]*/g, "").replace(/^#token=[^&]*&?/, "#");
      keep = stripped === "#" || stripped === "" ? "#phone-mirror" : stripped;
    }
    history.replaceState(null, "", location.pathname + location.search + keep);
    sessionStorage.setItem("tetherly_token", t);
    return t;
  }

  let { transport = null }: { transport?: Transport | null } = $props();

  let devices: DevicesState = $state.raw(initialDevices());
  let system: SystemState = $state.raw(initialSystem());
  let pairing: PairingState = $state.raw(initialPairing());
  let input: InputState = $state.raw(initialInput());
  let transfers: TransfersState = $state.raw(initialTransfers());
  let offers: FileOffers = $state.raw({ count: 0, offers: [], auto_accept_trusted: false });
  let mediaStates = $state.raw<
    Record<string, { peer_id: string; peer_alias?: string; state: Partial<MediaStateDto>; seq: number }>
  >({});
  let mediaStateSeq = 0;
  let airplayEventSeq = 0;
  let airplayEvent = $state<{ seq: number; payload: Partial<AirPlayStatus> } | null>(null);
  let shelfTick = $state(0);
  let transfersTick = $state(0);
  let activityTick = $state(0);
  let layoutTick = $state(0);
  let relayTick = $state(0);
  let displaysTick = $state(0);
  let updateEventSeq = 0;
  let updateEvent = $state<{ seq: number; payload: unknown } | null>(null);
  let updateFetchInFlight = false;
  let pendingUpdateRefresh = false;
  let updateInfo = $state<UpdateStatus | null>(null);
  let updateBannerDismissed = $state(false);
  let settingsInitialTab = $state<string | undefined>(undefined);
  let diagnosticsInitialTab = $state<string | undefined>(undefined);
  let inbox: InboxState = $state.raw(initialInbox());
  let layout: LayoutState = $state.raw(initialLayout());
  let settings: SettingsState = $state.raw(initialSettings());
  let activity: ActivityState = $state.raw(initialActivity());
  let sseEvents = $state.raw<SseEventRecord[]>([]);
  let api = $state<Api | null>(null);
  let activeTransport = $state<Transport | null>(null);
  let daemonPort = $state<number | null>(null);
  let remoteSessionActive = $state(false);
  let mobileNavOpen = $state(false);
  let bannerDismissed = $state(false);
  let restartingDaemon = $state(false);

  type Page = "overview" | "devices" | "remote" | "transfers" | "inbox" | "activity" | "settings" | "layout" | "diagnostics";
  let page: Page = $state("overview");
  let pendingRemotePeer: string | null = $state(null);
  let pendingDeviceId: string | null = $state(null);
  let paletteOpen = $state(false);
  let shortcutsOpen = $state(false);
  let pairModalOpen = $state(false);
  let pairModalTab = $state<"scan" | "dial">("scan");
  let pairModalPrefill = $state<PairingDialPrefill | null>(null);
  let hotkeysData = $state<HotkeysConfigDto | null>(null);
  const coreChanged: Record<CoreSlice, number> = { system: 0, devices: 0, pairing: 0, input: 0 };

  function applySystemRenamed(name: string) {
    if (system.system) {
      coreChanged.system += 1;
      system = { ...system, system: { ...system.system, name } };
    }
  }

  function applyDeviceUpdated(dev: Device) {
    const next = applyEvent(devices, { id: 0, type: "device.updated", data: dev });
    if (next !== devices) {
      coreChanged.devices += 1;
      devices = next;
    }
  }

  function openPairing(tab: "scan" | "dial" = "scan", prefill: PairingDialPrefill | null = null) {
    pairModalTab = tab;
    pairModalPrefill = prefill;
    pairModalOpen = true;
    mobileNavOpen = false;
  }

  const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad|iPod/i.test(navigator.platform || navigator.userAgent);
  const cmdShortcut = isMac ? "⌘K" : "Ctrl+K";

  $effect(() => {
    if (shortcutsOpen && api) {
      void api
        .hotkeys()
        .then((h) => {
          hotkeysData = h;
        })
        .catch(() => {});
    }
  });

  const shortcutGroups: ShortcutGroup[] = $derived.by(() => {
    const plat = system.system?.platform ?? (isMac ? "macos" : "windows");
    const hk = hotkeysData;
    const toggleKeys = formatChordForDisplay(hk?.toggle_lock ?? "ctrl+alt+l", plat);
    const reclaimKeys = formatChordForDisplay(hk?.emergency_reclaim ?? "ctrl+alt+escape", plat);
    const globalItems: ShortcutGroup["items"] = [
      {
        label: "锁定 / 解锁键鼠在本机",
        keys: toggleKeys.length ? toggleKeys : ["未设置"],
      },
      {
        label: "紧急收回键鼠（三连按 Esc 始终兜底）",
        keys: reclaimKeys.length ? reclaimKeys : ["Esc×3"],
      },
    ];
    if (hk?.switch_next_peer) {
      globalItems.push({
        label: "轮切下一台设备",
        keys: formatChordForDisplay(hk.switch_next_peer, plat),
      });
    }
    if (hk?.sync_clipboard) {
      globalItems.push({
        label: "立即同步剪贴板",
        keys: formatChordForDisplay(hk.sync_clipboard, plat),
      });
    }
    for (const j of hk?.peer_jumps ?? []) {
      const dev = devices.byId.get(j.peer_id);
      const label = dev ? `直达设备：${dev.alias?.trim() || dev.name}` : `直达设备：${j.peer_id}`;
      globalItems.push({
        label,
        keys: formatChordForDisplay(j.chord, plat),
      });
    }
    return [
      { label: "全局跨屏快捷键", items: globalItems },
      {
        label: "应用快捷键",
        items: [
          { label: "打开命令面板", keys: isMac ? ["⌘", "K"] : ["Ctrl", "K"] },
          { label: "显示快捷键指南", keys: ["?"] },
        ],
      },
      {
        label: "远程桌面",
        items: [
          { label: "退出全屏", keys: ["Shift", "Esc"] },
          { label: "释放全部按键（防粘滞）", keys: ["画布失焦"] },
          { label: "键盘直通远端", keys: ["点击画布聚焦"] },
        ],
      },
      {
        label: "窗口切换与手势",
        items: [
          { label: "连续切换模式（按住 Alt）", keys: ["四指左/右滑"] },
          { label: "单页/全局弹窗关闭", keys: ["Esc"] },
        ],
      },
    ];
  });

  type NavItem = { id: Page; label: string; icon: string; hint: string; group: string };
  const groups: { label: string; items: NavItem[] }[] = [
    {
      label: "使用",
      items: [
        { id: "overview", label: "概览", icon: "home", hint: "本机状态、输入归属与配对", group: "使用" },
        { id: "devices", label: "设备", icon: "monitor", hint: "已配对与已屏蔽设备", group: "使用" },
        { id: "remote", label: "远程桌面", icon: "desktop", hint: "查看并控制远端桌面", group: "使用" },
        { id: "layout", label: "布局", icon: "layout", hint: "2D 屏幕邻接与跨屏参数", group: "使用" },
      ],
    },
    {
      label: "传输",
      items: [
        { id: "transfers", label: "传输", icon: "send", hint: "文件发送、报价与共享架", group: "传输" },
        { id: "inbox", label: "收件箱", icon: "inbox", hint: "已接收的文件", group: "传输" },
        { id: "activity", label: "动态", icon: "activity", hint: "剪贴板、消息、接力与通知", group: "传输" },
      ],
    },
    {
      label: "维护",
      items: [{ id: "diagnostics", label: "诊断", icon: "terminal", hint: "实时日志、事件流与系统遥测", group: "维护" }],
    },
  ];
  const settingsItem: NavItem = { id: "settings", label: "设置", icon: "settings", hint: "外观、节点与共享策略", group: "系统" };
  const nav: NavItem[] = [...groups.flatMap((g) => g.items), settingsItem];
  const current = $derived(nav.find((n) => n.id === page) ?? nav[0]);

  const macOverlay = isTauri() && /Mac/i.test(navigator.platform);
  const daemonAddr = $derived(isTauri() ? `127.0.0.1:${daemonPort ?? system.system?.ports?.ui ?? 45716}` : location.host);

  const paletteItems: PaletteItem[] = $derived([
    ...nav.map((n) => ({ id: `go:${n.id}`, label: n.label, hint: n.hint, group: "页面", icon: n.icon })),
    { id: "act:reclaim", label: "收回键鼠", hint: "强制结束远端会话并归还输入焦点", group: "快捷操作", icon: "arrow-left" },
    {
      id: "act:toggle-lock",
      label: input.input?.locked ? "解除键鼠锁定" : "锁定键鼠在本机",
      hint: input.input?.locked ? "恢复边缘跨屏与快捷键跳转" : "防止光标误触边缘离开当前屏幕",
      group: "快捷操作",
      icon: input.input?.locked ? "unlock" : "lock",
    },
    { id: "act:switch-next-peer", label: "轮切下一台设备", hint: "按拓扑顺序切换键鼠焦点或回到本机", group: "快捷操作", icon: "monitor" },
    { id: "act:sync-topology", label: "同步拓扑布局", hint: "向所有在线对端广播当前布局", group: "快捷操作", icon: "refresh" },
    { id: "act:sync-clip", label: "立即同步剪贴板", hint: "将本机剪贴板推送至对端", group: "快捷操作", icon: "clipboard" },
    { id: "act:pair", label: "配对新设备（二维码 / PIN）", hint: "在客户端内展示本机配对二维码或主动拨号配对", group: "快捷操作", icon: "qr-code" },
    { id: "act:rotate-pin", label: "生成 / 轮换配对 PIN", hint: "开启新的配对接受窗口", group: "快捷操作", icon: "key" },
    { id: "help:shortcuts", label: "查看快捷键指南", hint: "全局热键与四指手势参考", group: "帮助", icon: "keyboard", shortcut: "?" },
    { id: "theme:auto", label: "主题：跟随系统", group: "外观", icon: "monitor" },
    { id: "theme:light", label: "主题：浅色", group: "外观", icon: "sun" },
    { id: "theme:dark", label: "主题：深色", group: "外观", icon: "moon" },
  ]);
  function onPalette(item: PaletteItem) {
    if (item.id.startsWith("go:")) {
      page = item.id.slice(3) as Page;
      mobileNavOpen = false;
    } else if (item.id.startsWith("theme:")) {
      applyTheme(item.id.slice(6) as ThemeMode);
    } else if (item.id === "help:shortcuts") {
      shortcutsOpen = true;
    } else if (api) {
      if (item.id === "act:reclaim") void withToast(() => api!.releaseInput(), "已收回键鼠");
      else if (item.id === "act:toggle-lock")
        void withToast(
          () => api!.setInputLock({ toggle: true }),
          input.input?.locked ? "已解除键鼠锁定" : "已锁定键鼠在本机",
        );
      else if (item.id === "act:switch-next-peer")
        void withToast(() => api!.jumpInput({ next: true }), "已切换控制设备");
      else if (item.id === "act:sync-topology") void withToast(() => api!.syncTopology(), "已向对端同步布局");
      else if (item.id === "act:sync-clip") void withToast(() => api!.syncClip({}), "剪贴板同步请求已发送");
      else if (item.id === "act:pair") {
        openPairing("scan");
      } else if (item.id === "act:rotate-pin") {
        page = "overview";
        void withToast(() => api!.rotatePin(), "已轮换配对 PIN");
      }
    }
  }
  function openRemote(peerId?: string) {
    pendingRemotePeer = peerId ?? null;
    page = "remote";
    mobileNavOpen = false;
  }
  function openDeviceDetail(peerId: string) {
    pendingDeviceId = peerId;
    page = "devices";
    mobileNavOpen = false;
  }
  function handleNavRoute(
    raw:
      | string
      | {
          route?: unknown;
          peer?: unknown;
          tab?: unknown;
          addrs?: unknown;
          port?: unknown;
          pin?: unknown;
          name?: unknown;
          relay?: unknown;
          device_id?: unknown;
        }
      | null
      | undefined,
  ) {
    const target = parseNavTarget(raw);
    if (!target) return;
    if (target.route === "remote") {
      openRemote(target.peer);
    } else if (target.route === "pair" || target.route === "pair-dial") {
      const hasPrefill = Boolean(
        target.addrs || target.port || target.pin || target.name || target.relay || target.device_id,
      );
      const prefill: PairingDialPrefill | null = hasPrefill
        ? {
            ...(target.addrs ? { addrs: target.addrs } : {}),
            ...(target.port ? { port: target.port } : {}),
            ...(target.pin ? { pin: target.pin } : {}),
            ...(target.name ? { name: target.name } : {}),
            ...(target.relay ? { relay: target.relay } : {}),
            ...(target.device_id ? { device_id: target.device_id } : {}),
          }
        : null;
      openPairing(target.route === "pair-dial" || hasPrefill ? "dial" : "scan", prefill);
    } else if (nav.some((n) => n.id === target.route)) {
      if (target.route === "diagnostics" && target.tab) {
        diagnosticsInitialTab = target.tab;
      }
      page = target.route as Page;
      mobileNavOpen = false;
    }
  }
  let refreshImpl: (() => void) | null = null;
  let refreshOffersImpl: (() => void) | null = null;
  const refreshTray = () => refreshImpl?.();
  const refreshOffersNow = () => refreshOffersImpl?.();

  async function handleReconnect() {
    if (isTauri()) {
      await reconnectDaemon();
    }
    refreshImpl?.();
  }

  async function handleRestartDaemon(): Promise<RestartDaemonResult> {
    if (restartingDaemon) {
      return { ok: false, method: "busy", message: "正在重启后台服务，请稍候" };
    }
    if (!isTauri()) {
      const res: RestartDaemonResult = {
        ok: false,
        method: "browser",
        message: "浏览器模式下无法直接重启本机 Daemon，请通过托盘或终端重启后重试",
      };
      if (!isTrayPanel) {
        pushToast(res.message, "info");
      }
      refreshImpl?.();
      return res;
    }
    restartingDaemon = true;
    try {
      const res = await restartDaemonService();
      if (res.ok) {
        if (!isTrayPanel) {
          pushToast("已发起重启后台服务，正在重连…", "success");
        }
        refreshImpl?.();
      } else if (!isTrayPanel) {
        pushToast(res.message || "重启后台服务失败", "error", 5000);
      }
      return res;
    } finally {
      restartingDaemon = false;
    }
  }

  function onShellKey(e: KeyboardEvent) {
    if (page === "remote") return;
    const target = e.target as HTMLElement | null;
    if (
      target?.closest?.('[data-remote-canvas="1"]') ||
      target?.closest?.('[data-key-capture="1"]') ||
      (typeof document !== "undefined" &&
        (document.activeElement?.closest?.('[data-remote-canvas="1"]') ||
          document.activeElement?.closest?.('[data-key-capture="1"]')))
    ) {
      return;
    }
    if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
      e.preventDefault();
      paletteOpen = !paletteOpen;
      return;
    }
    const tag = target?.tagName;
    if (tag === "INPUT" || tag === "TEXTAREA" || tag === "SELECT" || target?.isContentEditable) {
      return;
    }
    if (!e.metaKey && !e.ctrlKey && !e.altKey && e.key === "?") {
      e.preventDefault();
      shortcutsOpen = !shortcutsOpen;
    }
  }

  function summarizeEvent(type: string, data: unknown): string {
    if (!data || typeof data !== "object") return "";
    const obj = data as Record<string, unknown>;
    if (type === "snapshot") return "全量快照已加载";
    if (type === "input.changed") return `seat=${String(obj.seat ?? "?")} here=${String(obj.cursor_here ?? "?")}`;
    if (type === "layout.changed") return "屏幕布局已更新";
    if (type === "device.updated") {
      const dev = (obj.device as Record<string, unknown> | undefined) ?? obj;
      return `${String(dev.name ?? dev.id ?? "")} online=${String(dev.online ?? "?")}`;
    }
    if (type === "transfers.changed") return `active=${String(obj.active_count ?? "?")}`;
    return Object.keys(obj).slice(0, 4).join(", ");
  }

  onMount(() => {
    setApiToken(readFragmentToken() ?? sessionStorage.getItem("tetherly_token"));
    const t: Transport = transport ?? (isTauri() ? new TauriTransport() : new HttpTransport());
    const client = new Api(t);
    activeTransport = t;
    api = client;
    if (isPhoneMirror) {
      return;
    }

    const changed: Record<HydratedSection, number> = { layout: 0, settings: 0, transfers: 0, inbox: 0, activity: 0 };

    let currentLinkState: LinkState = "connecting";
    let lastSyncMs = 0;
    let hydrationInFlight = 0;
    let coreHydrateSeq = 0;
    const loadedSections = new Set<HydratedSection>();

    const apply = (ev: { id: number; type: string; data: unknown }) => {
      const sec = sectionOf(ev.type);
      if (sec) loadedSections.add(sec);
      lastSyncMs = currentLinkState === "live" ? Date.now() : 0;
      if (ev.type === "snapshot") {
        const snap = ev.data as Snapshot;
        devices = applySnapshot(devices, snap);
        system = sysSnapshot(system, snap);
        pairing = pairSnapshot(pairing, snap);
        input = inputSnapshot(input, snap);
        return;
      }
      const nextDevices = applyEvent(devices, ev);
      if (nextDevices !== devices) devices = nextDevices;
      const nextSystem = sysEvent(system, ev);
      if (nextSystem !== system) system = nextSystem;
      const nextPairing = pairEvent(pairing, ev);
      if (nextPairing !== pairing) pairing = nextPairing;
      const nextInput = inputEvent(input, ev);
      if (nextInput !== input) input = nextInput;
      const nextTransfers = transfersEvent(transfers, ev);
      if (nextTransfers !== transfers) transfers = nextTransfers;
      const nextInbox = inboxEvent(inbox, ev);
      if (nextInbox !== inbox) inbox = nextInbox;
      const nextLayout = layoutEvent(layout, ev);
      if (nextLayout !== layout) layout = nextLayout;
      const nextSettings = settingsEvent(settings, ev);
      if (nextSettings !== settings) settings = nextSettings;
      const nextActivity = activityEvent(activity, ev);
      if (nextActivity !== activity) activity = nextActivity;
    };

    let stopped = false;
    let sawRealSnapshot = false;
    let hydratedOnce = false;
    let wasOffline = false;
    let lastSnapshotEventId: number | null = null;
    let coreHydrateTimer: ReturnType<typeof setTimeout> | null = null;
    let updateProbeTimer: ReturnType<typeof setTimeout> | null = null;
    let lastSectionsHydrateMs = 0;
    let nextSseUid = 0;
    let lastTransferPhaseSig = "";
    let lastTransferByteSig = "";
    let offersFetchSeq = 0;
    let offersInFlight = false;
    let offersQueued = false;
    let lastOffersSig = "";
    const refreshOffers = () => {
      if (stopped) return;
      if (offersInFlight) {
        offersQueued = true;
        return;
      }
      const seq = ++offersFetchSeq;
      offersInFlight = true;
      void client
        .offers()
        .then((rep) => {
          if (!stopped && seq === offersFetchSeq && rep && Array.isArray(rep.offers)) {
            const nextSig = `${rep.count}:${rep.offers.map((o) => o.transfer_id).join(",")}`;
            offers = rep;
            if (nextSig !== lastOffersSig) {
              lastOffersSig = nextSig;
              transfersTick += 1;
            }
          }
        })
        .catch(() => {})
        .finally(() => {
          if (seq === offersFetchSeq) {
            offersInFlight = false;
            if (offersQueued && !stopped) {
              offersQueued = false;
              refreshOffers();
            }
          }
        });
    };
    refreshOffersImpl = refreshOffers;
    const targetSections: readonly HydratedSection[] | undefined = isTrayPanel
      ? (["settings", "transfers"] as const)
      : undefined;
    const requiredSections: readonly HydratedSection[] = targetSections ?? HYDRATED_SECTIONS;
    const allRequiredSectionsLoaded = () => requiredSections.every((sec) => loadedSections.has(sec));

    const refreshRemoteSessionState = () => {
      if (stopped || isTrayPanel) return;
      void client
        .remoteSession()
        .then((rs) => {
          if (!stopped && rs && typeof rs.active === "boolean") {
            remoteSessionActive = rs.active;
          }
        })
        .catch(() => {});
    };

    const triggerHydration = (seq: number, needCore: boolean, force = false) => {
      const before = { ...changed };
      if (needCore && coreHydrateTimer === null) {
        const runCore = () => {
          if (!stopped && (!sawRealSnapshot || force)) {
            const myCoreSeq = ++coreHydrateSeq;
            const beforeCore = { ...coreChanged };
            hydrationInFlight += 1;
            refreshRemoteSessionState();
            void hydrateCoreSnapshot(
              client,
              (slice) =>
                stopped ||
                myCoreSeq !== coreHydrateSeq ||
                (sawRealSnapshot && !force) ||
                (slice !== undefined && coreChanged[slice] !== beforeCore[slice]),
              apply,
              seq,
            )
              .then((ok) => {
                if (!stopped && !ok && !sawRealSnapshot) {
                  lastSyncMs = 0;
                }
              })
              .finally(() => {
                hydrationInFlight = Math.max(0, hydrationInFlight - 1);
              });
          }
        };
        if (isTauri()) {
          runCore();
        } else {
          // Yield briefly so an opening SSE `snapshot` arriving right after `live`
          // (live daemon burst & test harnesses) wins with zero redundant REST calls.
          coreHydrateTimer = setTimeout(() => {
            coreHydrateTimer = null;
            runCore();
          }, 120);
        }
      }
      const now = Date.now();
      if (!force && now - lastSectionsHydrateMs < 800) {
        return;
      }
      lastSectionsHydrateMs = now;
      refreshOffers();
      hydrationInFlight += 1;
      void hydrateSections(
        client,
        (section) => stopped || changed[section] !== before[section],
        apply,
        seq,
        targetSections,
      )
        .then((applied) => {
          if (stopped) return;
          const loaded = requiredSections.every(
            (sec) => applied.includes(sec) || changed[sec] !== before[sec],
          );
          if (!loaded) {
            lastSyncMs = 0;
          }
        })
        .finally(() => {
          hydrationInFlight = Math.max(0, hydrationInFlight - 1);
        });
    };
    refreshImpl = () => triggerHydration(0, true, true);
    const MAX_HANDLED_MIRROR_SESSIONS = 32;
    const handledMirrorSessionIds = new Set<string>();
    const rememberMirrorSession = (sessionId: string) => {
      if (!sessionId) return;
      if (handledMirrorSessionIds.has(sessionId)) {
        handledMirrorSessionIds.delete(sessionId);
      }
      handledMirrorSessionIds.add(sessionId);
      while (handledMirrorSessionIds.size > MAX_HANDLED_MIRROR_SESSIONS) {
        const oldest = handledMirrorSessionIds.values().next().value;
        if (oldest === undefined) break;
        handledMirrorSessionIds.delete(oldest);
      }
    };
    const clearAirPlayMirrorSessions = () => {
      for (const id of [...handledMirrorSessionIds]) {
        if (id === "rs_airplay" || id.startsWith("rs_airplay_")) {
          handledMirrorSessionIds.delete(id);
        }
      }
    };

    const unsubscribe = t.subscribe(
      null,
      (ev) => {
        lastSeq.set(ev.id);
        const sec = sectionOf(ev.type);
        if (sec) changed[sec] += 1;
        if (ev.type === "snapshot") {
          for (const slice of CORE_SLICES) coreChanged[slice] += 1;
        } else if (ev.type === "system.changed") {
          coreChanged.system += 1;
        } else if (ev.type === "device.updated" || ev.type === "device.removed") {
          coreChanged.devices += 1;
        } else if (ev.type === "pairing.changed") {
          coreChanged.pairing += 1;
        } else if (ev.type === "input.changed") {
          coreChanged.input += 1;
        }

        let deviceTopoChanged = false;
        if (ev.type === "device.updated" && ev.data && typeof ev.data === "object") {
          const raw = ev.data as Record<string, unknown>;
          const dev = (raw.device as Record<string, unknown> | undefined) ?? raw;
          const devId = typeof dev.id === "string" ? dev.id : "";
          const prev = devId ? devices.byId.get(devId) : undefined;
          deviceTopoChanged =
            !prev ||
            prev.online !== Boolean(dev.online) ||
            prev.trusted !== Boolean(dev.trusted) ||
            prev.blocked !== Boolean(dev.blocked) ||
            prev.name !== String(dev.name ?? "");
        }

        const isCachedReplaySnapshot =
          ev.type === "snapshot" &&
          (ev.replay === true || (lastSnapshotEventId !== null && ev.id === lastSnapshotEventId));
        apply(ev);
        if (ev.type === "snapshot" && !isCachedReplaySnapshot) {
          lastSnapshotEventId = ev.id;
          handledMirrorSessionIds.clear();
          mediaStates = {};
          lastTransferPhaseSig = "";
          lastTransferByteSig = "";
          refreshRemoteSessionState();
        }
        if (!isTrayPanel && ev.type === "diagnostic" && ev.data && typeof ev.data === "object") {
          const diag = ev.data as { kind?: unknown; payload?: unknown };
          const payload =
            diag.payload && typeof diag.payload === "object"
              ? (diag.payload as Record<string, unknown>)
              : null;
          if (diag.kind === "media_state_changed" && payload) {
            const peerId = typeof payload.peer_id === "string" ? payload.peer_id : "";
            if (peerId) {
              mediaStateSeq += 1;
              mediaStates = {
                ...mediaStates,
                [peerId]: {
                  peer_id: peerId,
                  peer_alias: typeof payload.peer_alias === "string" ? payload.peer_alias : undefined,
                  seq: mediaStateSeq,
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
          } else if (diag.kind === "remote_mirror_requested" && payload) {
            const sessionId = typeof payload.session_id === "string" ? payload.session_id : "";
            const peerId = typeof payload.peer_id === "string" ? payload.peer_id : "";
            const rawName = typeof payload.peer_name === "string" ? payload.peer_name.trim() : "";
            const screenW =
              typeof payload.screen_width === "number" && payload.screen_width > 0 ? payload.screen_width : undefined;
            const screenH =
              typeof payload.screen_height === "number" && payload.screen_height > 0 ? payload.screen_height : undefined;
            if (peerId && (!sessionId || !handledMirrorSessionIds.has(sessionId))) {
              if (sessionId) rememberMirrorSession(sessionId);
              const matched = devices.byId.get(peerId);
              const peerName = rawName || (matched ? deviceDisplayName(matched) : peerId);
              pushToast(`收到手机投屏：${peerName}`, "info");
              if (!isTauri()) {
                void openPhoneMirrorWindow({
                  peerId,
                  peerName,
                  width: screenW,
                  height: screenH,
                  autoAttach: true,
                });
              }
            }
          } else if (diag.kind === "relay_status") {
            relayTick += 1;
          } else if (diag.kind === "update_status_changed") {
            updateEventSeq += 1;
            updateEvent = { seq: updateEventSeq, payload: diag.payload ?? null };
            const prevPhase = updateInfo?.phase;
            const patched = patchUpdateStatusFromEvent(updateInfo, diag.payload);
            if (patched) {
              updateInfo = patched;
            }
            if (
              !isTrayPanel &&
              !isPhoneMirror &&
              api &&
              (updateInfo === null || isUpdateTerminalTransition(prevPhase, patched?.phase))
            ) {
              fetchAppUpdateStatus();
            }
          } else if (diag.kind === "remote_session" && payload) {
            if (payload.active === true) {
              remoteSessionActive = true;
            } else if (payload.active === false || payload.phase === "idle" || payload.state === "idle") {
              remoteSessionActive = false;
              if (typeof payload.session_id === "string" && payload.session_id) {
                handledMirrorSessionIds.delete(payload.session_id);
              }
              if (payload.peer_id === "airplay") {
                clearAirPlayMirrorSessions();
              }
            }
          } else if (diag.kind === "airplay_status" && payload) {
            airplayEventSeq += 1;
            airplayEvent = { seq: airplayEventSeq, payload: payload as Partial<AirPlayStatus> };
            if (payload.running === false) {
              clearAirPlayMirrorSessions();
            }
          } else if (diag.kind === "screen_state_changed" && payload && payload.state === "displays_updated") {
            displaysTick += 1;
          } else if (diag.kind === "screen_state_changed" && payload && payload.state === "idle") {
            remoteSessionActive = false;
            if (typeof payload.session_id === "string" && payload.session_id) {
              handledMirrorSessionIds.delete(payload.session_id);
            }
            if (payload.peer === "airplay") {
              clearAirPlayMirrorSessions();
            }
          }
        } else if (
          !isTrayPanel &&
          (ev.type === "remote_session" || ev.type === "remote_session.changed") &&
          ev.data &&
          typeof ev.data === "object"
        ) {
          const rs = ev.data as Record<string, unknown>;
          if (rs.active === true) {
            remoteSessionActive = true;
          } else if (rs.active === false || rs.phase === "idle" || rs.state === "idle") {
            remoteSessionActive = false;
            if (typeof rs.session_id === "string" && rs.session_id) {
              handledMirrorSessionIds.delete(rs.session_id);
            }
            if (rs.peer_id === "airplay") {
              clearAirPlayMirrorSessions();
            }
          }
        }
        if (isShelfInvalidation(ev)) shelfTick += 1;
        if (ev.type === "invalidated" && ev.data && typeof ev.data === "object") {
          const topic = (ev.data as { topic?: unknown }).topic;
          if (topic === "clipboard" || topic === "activity") {
            activityTick += 1;
          } else if (topic === "transfers") {
            transfersTick += 1;
            refreshOffers();
          }
        }
        const isFreshSnapshot = ev.type === "snapshot" && !isCachedReplaySnapshot;
        if (isFreshSnapshot || sec === "transfers" || ev.type === "transfers.changed") {
          if (ev.type === "transfers.changed") {
            const list = transfers.transfers?.transfers ?? [];
            const phaseSig = `${transfers.transfers?.active_count ?? 0}:${transfers.transfers?.terminal_count ?? 0}:${list.map((x) => `${x.transfer_id}:${x.phase}`).join(",")}`;
            const byteSig = `${phaseSig}|${list.map((x) => `${x.transferred}:${x.updated_ms}`).join(",")}`;
            const activeCount = transfers.transfers?.active_count ?? 0;
            if (phaseSig !== lastTransferPhaseSig || byteSig === lastTransferByteSig || activeCount === 0) {
              transfersTick += 1;
            }
            refreshOffers();
            lastTransferPhaseSig = phaseSig;
            lastTransferByteSig = byteSig;
          } else {
            transfersTick += 1;
            if (sec === "transfers") {
              refreshOffers();
            }
          }
        }
        const invalidTopic =
          ev.type === "invalidated" && ev.data && typeof ev.data === "object"
            ? (ev.data as { topic?: unknown }).topic
            : undefined;
        if (
          isFreshSnapshot ||
          sec === "activity" ||
          ev.type === "activity.changed" ||
          invalidTopic === "clipboard"
        ) {
          activityTick += 1;
        }
        if (
          isFreshSnapshot ||
          sec === "layout" ||
          ev.type === "layout.changed" ||
          deviceTopoChanged ||
          ev.type === "device.removed"
        ) {
          layoutTick += 1;
        }
        if (!isTrayPanel && !isCachedReplaySnapshot) {
          nextSseUid += 1;
          sseEvents = [
            { uid: nextSseUid, id: ev.id, type: ev.type, tsMs: Date.now(), summary: summarizeEvent(ev.type, ev.data) },
            ...sseEvents.slice(0, 199),
          ];
        }
        if (ev.type === "snapshot" && (!isCachedReplaySnapshot || !hydratedOnce)) {
          sawRealSnapshot = true;
          if (coreHydrateTimer !== null) {
            clearTimeout(coreHydrateTimer);
            coreHydrateTimer = null;
          }
          hydratedOnce = true;
          triggerHydration(ev.id, false);
          if (!isTrayPanel && !isPhoneMirror && api && updateProbeTimer === null) {
            updateProbeTimer = setTimeout(() => {
              updateProbeTimer = null;
              if (stopped || !api) return;
              fetchAppUpdateStatus();
            }, 1500);
          }
        }
      },
      (st) => {
        const recoveredFromOffline = wasOffline && st === "live";
        if (st === "offline") {
          wasOffline = true;
          lastSnapshotEventId = null;
        } else if (st === "live") {
          wasOffline = false;
        }
        currentLinkState = st;
        linkState.set(st);
        if (st === "live") {
          bannerDismissed = false;
        } else {
          lastSyncMs = 0;
        }
        if (recoveredFromOffline) {
          hydratedOnce = true;
          if (sawRealSnapshot) {
            refreshRemoteSessionState();
          }
          triggerHydration(0, !sawRealSnapshot, true);
        } else if ((st === "live" || st === "resyncing") && !hydratedOnce) {
          hydratedOnce = true;
          triggerHydration(0, !sawRealSnapshot);
        }
      },
    );

    let hiddenSinceMs = 0;
    let lastWakeHydrateMs = 0;
    const wakeHydrate = () => {
      const now = Date.now();
      if (
        !shouldWakeHydrate({
          linkState: currentLinkState,
          hydratedOnce,
          lastSyncMs,
          lastWakeMs: lastWakeHydrateMs,
          nowMs: now,
          allowFastWake: allRequiredSectionsLoaded(),
        })
      ) {
        return;
      }
      if (currentLinkState === "live" && hydrationInFlight > 0) return;
      lastWakeHydrateMs = now;
      triggerHydration(0, true, true);
    };
    const onVisChange = () => {
      if (typeof document === "undefined") return;
      if (document.hidden) {
        hiddenSinceMs = Date.now();
        if (!isTrayPanel) {
          lastSyncMs = 0;
        }
      } else if (hiddenSinceMs > 0 && Date.now() - hiddenSinceMs > 250) {
        hiddenSinceMs = 0;
        wakeHydrate();
      }
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVisChange);
    }

    if (!isTrayPanel && isTauri() && typeof t.daemonInfo === "function") {
      void t
        .daemonInfo()
        .then((info) => {
          if (!stopped && info && typeof info.port === "number" && info.port > 0) {
            daemonPort = info.port;
          }
        })
        .catch(() => {});
    }

    const fetchAppUpdateStatus = () => {
      if (stopped || !api || isTrayPanel || isPhoneMirror) return;
      if (updateFetchInFlight) {
        pendingUpdateRefresh = true;
        return;
      }
      updateFetchInFlight = true;
      pendingUpdateRefresh = false;
      void api
        .updateStatus()
        .then((st) => {
          if (!stopped && st && typeof st.update_available === "boolean") {
            updateInfo = st;
          }
        })
        .catch(() => {})
        .finally(() => {
          updateFetchInFlight = false;
          if (!stopped && pendingUpdateRefresh) {
            pendingUpdateRefresh = false;
            fetchAppUpdateStatus();
          }
        });
    };

    const unsubVis = isTauri()
      ? listenWindowVisibility((visible) => {
          if (!visible) {
            if (!isTrayPanel) {
              lastSyncMs = 0;
            }
          } else {
            wakeHydrate();
          }
        })
      : null;
    const unsubTrayShown = isTauri() && isTrayPanel ? listenTrayShown(() => wakeHydrate()) : null;
    const trayVisibilityUnsubs: Array<() => void> = [];
    if (isTauri() && isTrayPanel) {
      const tauriEvt = (
        globalThis as {
          __TAURI__?: {
            event?: { listen?: (ev: string, h: (e: { payload: unknown }) => void) => Promise<() => void> };
          };
        }
      ).__TAURI__?.event;
      if (tauriEvt?.listen) {
        for (const ch of ["tray-visibility", "tetherly://tray-visibility"]) {
          void tauriEvt
            .listen(ch, (e) => {
              if (stopped) return;
              const p = e?.payload as { visible?: unknown } | null;
              if (p && typeof p === "object" && p.visible === true) {
                wakeHydrate();
              }
            })
            .then((u) => {
              if (stopped) {
                u();
              } else {
                trayVisibilityUnsubs.push(u);
              }
            })
            .catch(() => {});
        }
      }
    }
    const unsubSyncClip =
      isTauri() && !isTrayPanel
        ? listenSyncClip(() => {
            pushToast("已从托盘触发剪贴板同步", "info");
            activityTick += 1;
          })
        : null;
    const unsubTrayError = isTauri()
      ? listenTrayError((msg) => {
          pushToast(msg, "error", 6000);
        })
      : null;
    const unsubLinkDetail = isTauri() ? subscribeLinkDetail() : null;
    let unsubNav: (() => void) | null = null;
    if (isTauri() && !isTrayPanel) {
      void listenNavigateAsync((navPayload) => {
        if (!stopped) handleNavRoute(navPayload);
      })
        .then((u) => {
          if (stopped) {
            u();
            return null;
          }
          unsubNav = u;
          return takePendingNav();
        })
        .then((pending) => {
          if (!stopped && pending) {
            handleNavRoute(pending);
          }
        })
        .catch(() => {});
    }

    return () => {
      stopped = true;
      pendingUpdateRefresh = false;
      refreshImpl = null;
      refreshOffersImpl = null;
      if (coreHydrateTimer !== null) clearTimeout(coreHydrateTimer);
      if (updateProbeTimer !== null) clearTimeout(updateProbeTimer);
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVisChange);
      }
      unsubVis?.();
      unsubTrayShown?.();
      for (const u of trayVisibilityUnsubs.splice(0)) {
        try {
          u();
        } catch {
          // ignore unlisten error
        }
      }
      unsubSyncClip?.();
      unsubTrayError?.();
      unsubLinkDetail?.();
      unsubNav?.();
      unsubscribe();
    };
  });

  // Wording contract shared with the e2e suite: empty while live.
  const stateLabel: Record<string, string> = {
    connecting: "连接中…",
    live: "",
    resyncing: "重新同步…",
    offline: "连接中断，正在重连",
  };
  const linkText: Record<string, string> = {
    connecting: "连接中",
    live: "已连接",
    resyncing: "同步中",
    offline: "已断开",
  };
  const onlineCount = $derived([...devices.byId.values()].filter((d) => d.online && d.trusted && !d.blocked).length);
  const inputRemoteActive = $derived(input.input?.role === "session_controller" || input.input?.role === "session_target");
  const isRemoteSessionLive = $derived(remoteSessionActive || inputRemoteActive);
  let prevPage: Page = "overview";
  let prevInputRemoteActive = false;
  $effect(() => {
    const cur = page;
    const wasRemote = prevPage === "remote";
    prevPage = cur;
    if (isTrayPanel || !api) return;
    if (wasRemote && cur !== "remote") {
      void api
        .remoteSession()
        .then((rs) => {
          remoteSessionActive = Boolean(rs?.active);
        })
        .catch(() => {});
    }
  });
  $effect(() => {
    const curInputRemote = inputRemoteActive;
    const dropped = prevInputRemoteActive && !curInputRemote;
    prevInputRemoteActive = curInputRemote;
    if (isTrayPanel || !dropped) return;
    remoteSessionActive = false;
    if (!api) return;
    void api
      .remoteSession()
      .then((rs) => {
        if (rs && typeof rs.active === "boolean") {
          remoteSessionActive = rs.active;
        }
      })
      .catch(() => {});
  });
  const activeTransfers = $derived(
    transfers.transfers?.transfers.filter((t) => t.phase === "transferring" || t.phase === "verifying").length ?? 0,
  );
  const pendingOffersCount = $derived(offers.offers.length);
  const transfersBadgeCount = $derived(activeTransfers + pendingOffersCount);
  const inboxCount = $derived(inbox.inbox?.count ?? 0);
  const unreadActivityCount = $derived(
    (activity.activity?.messages.filter((m) => !m.read).length ?? 0) +
      (activity.activity?.handoffs.filter((h) => h.status === "pending").length ?? 0),
  );
</script>

<svelte:window onkeydown={isTrayPanel || isPhoneMirror ? undefined : onShellKey} />

{#if isPhoneMirror}
  {#if api && activeTransport}
    <PhoneMirror {api} transport={activeTransport} />
  {/if}
{:else if isTrayPanel}
  <div class="shell h-screen" data-tray="panel">
    <Tray
      {devices}
      {input}
      {pairing}
      {transfers}
      {offers}
      {settings}
      system={system.system}
      link={$linkState}
      linkDetail={$linkDetail}
      {api}
      onRefresh={refreshTray}
      onOffersChanged={refreshOffersNow}
      onReconnect={handleReconnect}
      onRestartDaemon={handleRestartDaemon}
      onSystemRenamed={applySystemRenamed}
      onDeviceUpdated={applyDeviceUpdated}
    />
  </div>
{:else}
  <div class="shell flex h-screen overflow-hidden" data-tray="main">
    {#if mobileNavOpen}
      <div class="fixed inset-0 z-30 bg-black/35 md:hidden" aria-hidden="true" onclick={() => (mobileNavOpen = false)}></div>
    {/if}
    <aside class="side {macOverlay ? 'pt-9' : ''} {mobileNavOpen ? 'fixed inset-y-0 left-0 z-40 flex' : 'hidden md:flex'}">
      <div class="side-head" data-tauri-drag-region>
        <img src={brandLogo} alt="" width="22" height="22" draggable="false" />
        <span>{brandName}</span>
      </div>
      <nav class="flex flex-col" aria-label="主导航">
        {#each groups as g (g.label)}
          <div class="nav-gl">{g.label}</div>
          {#each g.items as n (n.id)}
            <button
              type="button"
              class="nav-btn {page === n.id ? 'on' : ''}"
              title={n.hint}
              aria-current={page === n.id ? "page" : undefined}
              onclick={() => {
                page = n.id;
                mobileNavOpen = false;
              }}
            >
              <span class="nav-ic"><Icon name={n.icon} size={15} /></span>
              {n.label}
              {#if n.id === "devices" && onlineCount > 0}<span class="cnt" aria-hidden="true">{onlineCount}</span>{/if}
              {#if n.id === "remote" && isRemoteSessionLive}<span class="dot ml-auto" data-state="online" title="远程桌面会话进行中" data-testid="remote-live-dot"></span>{/if}
              {#if n.id === "transfers" && transfersBadgeCount > 0}<span class="cnt" aria-hidden="true">{transfersBadgeCount}</span>{/if}
              {#if n.id === "inbox" && inboxCount > 0}<span class="cnt" aria-hidden="true">{inboxCount}</span>{/if}
              {#if n.id === "activity" && unreadActivityCount > 0}<span class="cnt" aria-hidden="true">{unreadActivityCount}</span>{/if}
            </button>
          {/each}
        {/each}
      </nav>
      <div class="side-foot">
        <button
          type="button"
          class="nav-btn {page === 'settings' ? 'on' : ''}"
          aria-current={page === "settings" ? "page" : undefined}
          onclick={() => {
            page = "settings";
            mobileNavOpen = false;
          }}
        >
          <span class="nav-ic"><Icon name="settings" size={15} /></span>
          设置
          {#if updateInfo?.update_available}
            <span class="dot ml-auto" data-state="online" title="发现新版本"></span>
          {/if}
        </button>
        <div class="gw" title="守护进程 {daemonAddr}">
          <span class="dot" data-state={$linkState}></span>
          <span>{linkText[$linkState]}</span>
          <span class="mono truncate">{daemonAddr}</span>
        </div>
      </div>
    </aside>

    <main class="flex min-w-0 flex-1 flex-col">
      <header class="topbar" data-tauri-drag-region>
        <button
          type="button"
          class="icon md:hidden"
          aria-label="展开导航"
          onclick={() => (mobileNavOpen = !mobileNavOpen)}
        >
          <Icon name="dots" size={15} />
        </button>
        <div class="crumb">
          <span>{current.group}</span><i>/</i><h1>{current.label}</h1>
        </div>
        <span class="link" data-state={$linkState}>{stateLabel[$linkState]}</span>
        <div class="ml-auto flex items-center gap-2">
          <button
            type="button"
            class="btn btn-sm btn-primary"
            data-testid="topbar-pair-btn"
            aria-label="配对新设备"
            title="客户端内扫码或 PIN 配对新设备"
            onclick={() => openPairing("scan")}
          >
            <Icon name="qr-code" size={13} />
            <span>配对设备</span>
          </button>
          <button type="button" class="icon" aria-label="快捷键指南" title="快捷键指南 (?)" onclick={() => (shortcutsOpen = true)}>
            <Icon name="keyboard" size={14} />
          </button>
          <button type="button" class="search-pill" aria-label="命令面板" title="命令面板 ({cmdShortcut})" onclick={() => (paletteOpen = true)}>
            <Icon name="search" size={13} />
            <span>搜索或跳转</span>
            <kbd class="kbd">{cmdShortcut}</kbd>
          </button>
        </div>
      </header>
      <div class="min-h-0 flex-1 overflow-y-auto px-5 pb-6 pt-1">
        <div class="w-full {page === 'remote' ? '' : 'max-w-[1180px]'} flex flex-col gap-3">
          {#if ($linkState === "offline" || $linkState === "resyncing") && !bannerDismissed}
            <AlertBanner
              tone={$linkState === "offline" ? "danger" : "warning"}
              title={$linkState === "offline" ? "与本机 Daemon 的连接已断开" : "正在重新同步状态…"}
              description={formatOfflineReason($linkDetail, $linkState)}
              actionText={$linkState === "offline" ? "立即重连" : "刷新"}
              secondaryActionText={$linkState === "offline" ? (restartingDaemon ? "重启中…" : "重启后台服务") : ""}
              dismissible
              onaction={() => void handleReconnect()}
              onsecondary={() => void handleRestartDaemon()}
              ondismiss={() => (bannerDismissed = true)}
            />
          {/if}

          {#if $linkState === "live" && updateInfo?.update_available && !updateBannerDismissed}
            <AlertBanner
              tone="info"
              title="发现新版本 {updateInfo.latest_tag ?? (updateInfo.latest_version ? `v${updateInfo.latest_version}` : '')}"
              description="当前运行 v{updateInfo.current_version}，可一键从 GitHub Releases 自动下载、校验并重启更新。"
              actionText={updateInfo.can_self_update ? "立即更新" : ""}
              secondaryActionText="查看详情"
              dismissible
              onaction={() => {
                settingsInitialTab = "maintenance";
                page = "settings";
                mobileNavOpen = false;
                if (api) {
                  void withToast(() => api!.applyUpdate(), "已开始后台更新");
                }
              }}
              onsecondary={() => {
                settingsInitialTab = "maintenance";
                page = "settings";
                mobileNavOpen = false;
              }}
              ondismiss={() => (updateBannerDismissed = true)}
            />
          {/if}

          {#if page === "overview" && api}
            <Overview
              {devices}
              {system}
              {input}
              {pairing}
              transfers={transfers.transfers}
              {offers}
              activity={activity.activity}
              inbox={inbox.inbox}
              link={$linkState}
              linkDetail={$linkDetail}
              {api}
              onRemote={openRemote}
              onDevices={openDeviceDetail}
              onOpenPairing={openPairing}
              onOffersChanged={refreshOffersNow}
              onActivityChanged={() => {
                activityTick += 1;
                refreshTray();
              }}
              onTransfers={() => {
                page = "transfers";
                mobileNavOpen = false;
              }}
              onActivity={() => {
                page = "activity";
                mobileNavOpen = false;
              }}
              onLayout={() => {
                page = "layout";
                mobileNavOpen = false;
              }}
              onOpenDiagnostics={() => {
                page = "diagnostics";
                mobileNavOpen = false;
              }}
              onReconnect={() => void handleReconnect()}
              onRestartDaemon={() => void handleRestartDaemon()}
              onSystemRenamed={applySystemRenamed}
            />
          {:else if page === "devices" && api}
            <Devices
              list={[...devices.byId.values()]}
              {api}
              {mediaStates}
              {airplayEvent}
              onRemote={openRemote}
              onOpenPairing={openPairing}
              initialDeviceId={pendingDeviceId}
              onDeviceConsumed={() => (pendingDeviceId = null)}
            />
          {:else if page === "remote" && api}
            <RemoteDesktop
              devices={[...devices.byId.values()]}
              {api}
              transport={activeTransport ?? undefined}
              linkState={$linkState}
              linkDetail={$linkDetail}
              initialPeer={pendingRemotePeer}
              {displaysTick}
              onPeerConsumed={() => (pendingRemotePeer = null)}
              onActiveChange={(active: boolean) => {
                remoteSessionActive = active;
              }}
            />
          {:else if page === "transfers" && api}
            <Transfers
              data={transfers.transfers}
              devices={[...devices.byId.values()]}
              {api}
              {shelfTick}
              domainTick={transfersTick}
              onOffersChanged={refreshOffersNow}
            />
          {:else if page === "inbox" && api}
            <Inbox data={inbox.inbox} {api} />
          {:else if page === "activity" && api}
            <Activity data={activity.activity} devices={[...devices.byId.values()]} {api} domainTick={activityTick} />
          {:else if page === "settings" && api}
            <Settings
              data={settings.settings}
              {api}
              transport={activeTransport}
              devices={[...devices.byId.values()]}
              platform={system.system?.platform ?? null}
              {relayTick}
              {updateEvent}
              initialTab={settingsInitialTab}
              onInitialTabConsumed={() => (settingsInitialTab = undefined)}
            />
          {:else if page === "layout" && api}
            <Layout data={layout.layout} {devices} {input} {system} {api} domainTick={layoutTick} />
          {:else if page === "diagnostics" && api}
            <Diagnostics
              {api}
              {sseEvents}
              {devices}
              {input}
              linkState={$linkState}
              linkDetail={$linkDetail}
              initialTab={diagnosticsInitialTab}
              onInitialTabConsumed={() => (diagnosticsInitialTab = undefined)}
            />
          {/if}
        </div>
      </div>
    </main>
    <CommandPalette bind:open={paletteOpen} items={paletteItems} onselect={onPalette} />
    <ShortcutsOverlay bind:open={shortcutsOpen} groups={shortcutGroups} />
    {#if api}
      <PairingModal
        bind:open={pairModalOpen}
        initialTab={pairModalTab}
        prefill={pairModalPrefill}
        {devices}
        {pairing}
        link={$linkState}
        {api}
        onclose={() => (pairModalPrefill = null)}
        onOpenDevice={openDeviceDetail}
        onOpenPhoneMirror={(d) =>
          void openPhoneMirrorWindow({
            peerId: d.id,
            peerName: deviceDisplayName(d),
            autoAttach: false,
          })}
      />
    {/if}
  </div>
{/if}
<ToastStack />
