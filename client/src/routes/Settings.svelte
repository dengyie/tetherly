<script lang="ts">
  import { onMount } from "svelte";
  import type {
    AutoAcceptPolicyDto,
    ClipPolicyDto,
    GestureMapDto,
    NotifyConfigReportDto,
    NotifyDndMode,
    RelayConfigPatch,
    RelayStatus,
    Settings,
  } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import type { Transport } from "../lib/transport/transport";
  import {
    TauriTransport,
    getShellPrefs,
    isTauri,
    setShellPrefs,
    type ShellPrefs,
    type TrayClickAction,
  } from "../lib/transport/tauri";
  import { validateDisplayName } from "../lib/stores/devices";
  import { pushToast, withToast } from "../lib/ui/toast";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import Switch from "../lib/ui/Switch.svelte";
  import Tabs from "../lib/ui/Tabs.svelte";
  import ThemeToggle from "../lib/ui/ThemeToggle.svelte";

  let {
    data,
    api,
    transport = null,
    relayTick,
  }: {
    data: Settings | null;
    api: Api;
    transport?: Transport | null;
    relayTick?: number;
  } = $props();

  let tab = $state("general");
  let gestureMap = $state<GestureMapDto | null>(null);
  let clipPolicy = $state<ClipPolicyDto | null>(null);
  let autoAccept = $state<AutoAcceptPolicyDto | null>(null);
  let notifyCfg = $state<NotifyConfigReportDto | null>(null);
  let shellPrefs = $state<ShellPrefs | null>(null);
  let autostart = $state<boolean | null>(null);
  let autostartBusy = $state(false);
  let autostartBridge: Pick<Transport, "autostartGet" | "autostartSet"> | null = null;
  let clipAutoClearDraft = $state<string | number>("0");
  let maxFileMbDraft = $state<string | number>("");
  let confirmAction: "restart" | "shutdown" | null = $state(null);

  let relay = $state<RelayStatus | null>(null);
  let relayLoading = $state(false);
  let relayBusy = $state(false);
  let relayLoadError = $state<string | null>(null);
  let relayAddrDraft = $state("");
  let relayTokenDraft = $state("");
  let relayAddrSynced = $state(false);
  let relayReqSeq = 0;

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
    const [aa, cp, nc] = await Promise.all([
      api.autoAcceptPolicy().catch(() => null),
      api.clipPolicy().catch(() => null),
      api.notifyConfig().catch(() => null),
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

  async function saveRelayConfig() {
    if (relayBusy) return;
    const addr = relayAddrDraft.trim();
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
  });

  $effect(() => {
    void tab;
    void relayTick;
    void loadRelay();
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
      await withToast(() => api.restartSystem(), "Daemon 重启指令已下发");
    } else if (act === "shutdown") {
      await withToast(() => api.shutdownSystem(), "Daemon 正在关闭");
    }
  }
</script>

<PageHeader subtitle="外观、节点名称、手势映射与安全/通知策略" />

<Tabs
  bind:activeId={tab}
  tabs={[
    { id: "general", label: "常规与手势", icon: "settings" },
    { id: "policies", label: "同步与通知策略", icon: "shield" },
    { id: "network", label: "网络与中继", icon: "globe" },
    { id: "maintenance", label: "维护与生命周期", icon: "power" },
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
    {#if !notifyCfg}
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
          </div>
          <div class="sub">跨网段或 NAT 受限时通过自建盲中继转发端到端加密流量。</div>
        </div>
      </div>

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
            <div class="sub">格式为 <span class="mono">host:port</span>，默认端口 <span class="mono">45721</span>。</div>
          </div>
          <input
            id="relay-addr"
            class="input w-64 mono"
            bind:value={relayAddrDraft}
            disabled={relayBusy}
            placeholder="relay.example.com:45721"
            aria-label="中继服务器地址"
          />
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
  title={confirmAction === "shutdown" ? "确认关闭 Daemon？" : "确认重启 Daemon？"}
  description={confirmAction === "shutdown" ? "关闭后控制端连接将断开，需要手动或由开机服务重新拉起。" : "当前跨屏会话与传输将暂时中断几秒钟。"}
  confirmText={confirmAction === "shutdown" ? "关闭" : "立即重启"}
  tone={confirmAction === "shutdown" ? "danger" : "warning"}
  onconfirm={() => void runSystemAction()}
  oncancel={() => (confirmAction = null)}
/>
