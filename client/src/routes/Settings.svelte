<script lang="ts">
  import { onMount } from "svelte";
  import type {
    AutoAcceptPolicyDto,
    ClipPolicyDto,
    Device,
    GestureMapDto,
    HotkeysConfigDto,
    NotifyConfigReportDto,
    NotifyDndMode,
    PeerHotkeyBindingDto,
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
  import { deviceDisplayName, validateDisplayName } from "../lib/stores/devices";
  import { pushToast, withToast } from "../lib/ui/toast";
  import AlertBanner from "../lib/ui/AlertBanner.svelte";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import HotkeyRecorder from "../lib/ui/HotkeyRecorder.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import Switch from "../lib/ui/Switch.svelte";
  import Tabs from "../lib/ui/Tabs.svelte";
  import ThemeToggle from "../lib/ui/ThemeToggle.svelte";

  let {
    data,
    api,
    transport = null,
    devices = [],
    platform = null,
  }: {
    data: Settings | null;
    api: Api;
    transport?: Transport | null;
    devices?: Device[];
    platform?: string | null;
  } = $props();

  let tab = $state("general");
  let gestureMap = $state<GestureMapDto | null>(null);
  let hotkeysCfg = $state<HotkeysConfigDto | null>(null);
  let hotkeysBusy = $state(false);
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
    { id: "hotkeys", label: "快捷键", icon: "keyboard" },
    { id: "policies", label: "同步与通知策略", icon: "shield" },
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
