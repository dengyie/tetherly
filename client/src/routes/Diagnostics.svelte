<script lang="ts">
  import { onMount, untrack } from "svelte";
  import type { SseEventRecord } from "../App.svelte";
  import type { Api, SysTelemetry } from "../lib/api/client";
  import type {
    AuditTrail,
    Diagnostics,
    DoctorReport,
    InputStatus,
    InputTrace,
    LogLevel,
    LogTail,
    ScreenStatus,
    TrafficTelemetry,
  } from "../lib/api/gen/api";
  import type { DevicesState } from "../lib/stores/devices";
  import type { InputState } from "../lib/stores/input";
  import type { LinkState } from "../lib/transport/transport";
  import {
    isTauri,
    readLocalLogs,
    reconnectDaemon,
    restartDaemonService,
    type LinkDetail,
    type LocalLogsPayload,
  } from "../lib/shell/bridge";
  import { formatOfflineReason } from "../lib/stores/link";
  import { bytes, uptime, whenMs } from "../lib/fmt";
  import { pushToast, withAdminToast, withToast } from "../lib/ui/toast";
  import AgentErrorRecovery from "../lib/ui/AgentErrorRecovery.svelte";
  import AlertBanner from "../lib/ui/AlertBanner.svelte";
  import CodeBlock from "../lib/ui/CodeBlock.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import LiveTailLogConsole, { type LogEntry } from "../lib/ui/LiveTailLogConsole.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import Tabs from "../lib/ui/Tabs.svelte";

  let {
    api,
    sseEvents = [],
    devices,
    input,
    linkState = "live" as LinkState,
    linkDetail = null as LinkDetail | null,
    initialTab,
    onInitialTabConsumed,
  }: {
    api: Api;
    sseEvents?: SseEventRecord[];
    devices?: DevicesState;
    input?: InputState;
    linkState?: LinkState;
    linkDetail?: LinkDetail | null;
    initialTab?: string;
    onInitialTabConsumed?: () => void;
  } = $props();

  const VALID_TABS = new Set(["logs", "doctor", "input", "sse", "telemetry", "local"]);
  let tab = $state("logs");
  $effect(() => {
    if (initialTab) {
      const normalized = initialTab.trim().toLowerCase();
      if (VALID_TABS.has(normalized)) {
        tab = normalized;
      }
      onInitialTabConsumed?.();
    }
  });
  let diag = $state<Diagnostics | null>(null);
  let logs = $state<LogTail | null>(null);
  let doctor = $state<DoctorReport | null>(null);
  let doctorError = $state<string | null>(null);
  let activeLogLevel = $state<LogLevel | null>(null);
  let inputTrace = $state<InputTrace | null>(null);
  let inputStatus = $state<InputStatus | null>(null);
  let sysTel = $state<SysTelemetry | null>(null);
  let traffic = $state<TrafficTelemetry | null>(null);
  let screenStat = $state<ScreenStatus | null>(null);
  let audit = $state<AuditTrail | null>(null);
  let auditSeverity = $state("all");
  let localLogs = $state<LocalLogsPayload | null>(null);
  let localLogsLoading = $state(false);
  let restartingDaemon = $state(false);
  let filterInput = $state("");
  let sseTopicFilter = $state("");
  let liveTail = $state(true);
  let busy = $state(false);
  let refreshGen = 0;
  let logsPollInFlight = false;

  function formatInjectMs(primaryUs: number | null | undefined, fallbackUs: number | null | undefined): string {
    const raw =
      typeof primaryUs === "number" && Number.isFinite(primaryUs) && primaryUs > 0
        ? primaryUs
        : typeof fallbackUs === "number" && Number.isFinite(fallbackUs) && fallbackUs >= 0
          ? fallbackUs
          : null;
    if (raw === null) return "—";
    return `${(raw / 1000).toFixed(2)} ms`;
  }

  function formatMetricCount(v: number | null | undefined): string {
    return typeof v === "number" && Number.isFinite(v) ? String(v) : "0";
  }

  function parseTracingLine(raw: string): LogEntry {
    const upper = raw.toUpperCase();
    const level: LogEntry["level"] = upper.includes(" ERROR ") || upper.startsWith("ERROR")
      ? "error"
      : upper.includes(" WARN ") || upper.startsWith("WARN")
        ? "warn"
        : upper.includes(" DEBUG ")
          ? "debug"
          : "info";
    const m = /^(\S+)\s+(TRACE|DEBUG|INFO|WARN|ERROR)\s+([^:]+):\s*(.*)$/i.exec(raw);
    if (m) return { ts: m[1], level, source: m[3].trim(), message: m[4] };
    return { level, message: raw };
  }

  const parsedLogLines = $derived((logs?.lines ?? []).map(parseTracingLine));
  const logSources = $derived(
    Array.from(new Set(parsedLogLines.map((l) => l.source).filter((s): s is string => Boolean(s)))).sort(),
  );
  const filteredAuditEntries = $derived.by(() => {
    const list = audit?.entries ?? [];
    if (auditSeverity === "all") return list;
    return list.filter((e) => e.severity.toLowerCase() === auditSeverity);
  });
  const reversedInputTrace = $derived(inputTrace ? inputTrace.entries.slice().reverse() : []);
  const filteredSse = $derived.by(() => {
    const q = sseTopicFilter.trim().toLowerCase();
    return q ? sseEvents.filter((e) => e.type.toLowerCase().includes(q) || e.summary.toLowerCase().includes(q)) : sseEvents;
  });

  async function loadLocalLogs() {
    if (localLogsLoading) return;
    localLogsLoading = true;
    try {
      localLogs = await readLocalLogs(120);
    } finally {
      localLogsLoading = false;
    }
  }

  async function handleRestartDaemon() {
    if (restartingDaemon) return;
    restartingDaemon = true;
    try {
      const res = await restartDaemonService();
      pushToast(res.message || (res.ok ? "已重启后台服务" : "重启失败"), res.ok ? "success" : "error", 5000);
      await loadLocalLogs();
    } finally {
      restartingDaemon = false;
    }
  }

  async function handleReconnect() {
    if (isTauri()) await reconnectDaemon();
    await refresh();
  }

  async function refresh() {
    const gen = ++refreshGen;
    const activeTab = tab;
    busy = true;
    try {
      await withToast(async () => {
        const screenPromise = api.screenStatus().catch(() => null);
        if (activeTab === "logs") {
          const [d, l, sc] = await Promise.all([api.diagnostics(), api.logs(300), screenPromise]);
          if (gen !== refreshGen) return;
          diag = d;
          logs = l;
          if (sc) screenStat = sc;
        } else if (activeTab === "doctor") {
          doctorError = null;
          const [docRes, sc] = await Promise.all([
            api.doctor().then(
              (rep) => ({ ok: true as const, rep }),
              (err) => ({ ok: false as const, msg: err instanceof Error ? err.message : String(err) }),
            ),
            screenPromise,
          ]);
          if (gen !== refreshGen) return;
          if (docRes.ok) {
            doctor = docRes.rep;
          } else {
            doctorError = docRes.msg;
          }
          if (sc) screenStat = sc;
        } else if (activeTab === "input") {
          const [it, st, sc] = await Promise.all([
            api.inputTrace().catch(() => null),
            api.inputStatus().catch(() => null),
            screenPromise,
          ]);
          if (gen !== refreshGen) return;
          inputTrace = it;
          inputStatus =
            st && typeof st === "object" && ("channel_open" in st || "seat" in st || "inject_degraded" in st)
              ? st
              : null;
          if (sc) screenStat = sc;
        } else if (activeTab === "telemetry") {
          const [d, st, tr, au, sc] = await Promise.all([
            diag ? Promise.resolve(diag) : api.diagnostics().catch(() => null),
            api.sysTelemetry().catch(() => null),
            api.trafficMetrics().catch(() => null),
            api.audit(100).catch(() => null),
            screenPromise,
          ]);
          if (gen !== refreshGen) return;
          if (d) diag = d;
          if (st?.process) sysTel = st;
          if (tr?.control) traffic = tr;
          if (au) audit = au;
          if (sc) screenStat = sc;
        } else if (activeTab === "local") {
          await loadLocalLogs();
        } else {
          const sc = await screenPromise;
          if (gen !== refreshGen) return;
          if (sc) screenStat = sc;
        }
      });
    } finally {
      if (gen === refreshGen) {
        busy = false;
      }
    }
  }

  onMount(() => {
    void api
      .doctor()
      .then((doc) => {
        if (!doctor) doctor = doc;
      })
      .catch(() => {});
    if (isTauri() || linkState !== "live") {
      void loadLocalLogs();
    }
  });

  $effect(() => {
    if (linkState !== "live") {
      untrack(() => {
        void loadLocalLogs();
      });
    }
  });

  $effect(() => {
    if (tab !== "logs" || !liveTail || linkState !== "live") return;
    const id = setInterval(() => {
      if (logsPollInFlight || (typeof document !== "undefined" && document.hidden)) return;
      logsPollInFlight = true;
      void api
        .logs(300)
        .then((l) => {
          if (tab === "logs" && l) logs = l;
        })
        .catch(() => {})
        .finally(() => {
          logsPollInFlight = false;
        });
    }, 2000);
    return () => clearInterval(id);
  });

  $effect(() => {
    void tab;
    void refresh();
  });

  $effect(() => () => {
    refreshGen += 1;
  });

  async function applyFilter() {
    busy = true;
    const ok = await withAdminToast(
      () =>
        api.setLogLevel({ filter: filterInput }).then((res) => {
          activeLogLevel = res;
          return res;
        }),
      "日志级别已应用",
      "调整日志级别",
    );
    busy = false;
    if (ok) await refresh();
  }
  async function resetFilter() {
    busy = true;
    const ok = await withAdminToast(
      () =>
        api.setLogLevel({ reset: true }).then((res) => {
          activeLogLevel = res;
          return res;
        }),
      "已恢复默认日志级别",
      "恢复默认日志级别",
    );
    busy = false;
    if (ok) {
      filterInput = "";
      await refresh();
    }
  }
  async function clearAuditTrail() {
    await withToast(async () => {
      await api.clearAudit();
      audit = { total: 0, returned: 0, capacity: audit?.capacity ?? 100, entries: [] };
    }, "审计日志已清空");
  }
  async function copyBundle() {
    let localSnap = localLogs;
    if (!localSnap && isTauri()) {
      localSnap = await readLocalLogs(120).catch(() => null);
    }
    const payload = JSON.stringify({
      diagnostics: diag,
      doctor,
      warn_error_logs: parsedLogLines.filter((l) => l.level === "warn" || l.level === "error").slice(-100),
      system: sysTel,
      traffic,
      screen: screenStat,
      audit,
      link_detail: linkDetail,
      local_logs: localSnap,
      input: input?.input ?? null,
      input_status: inputStatus,
      peers: devices ? [...devices.byId.values()].map((d) => ({ id: d.id, name: d.name, online: d.online, rtt_ms: d.rtt_ms, caps: d.caps })) : [],
      recent_sse: sseEvents.slice(0, 40),
    }, null, 2);
    if (typeof navigator !== "undefined" && navigator.clipboard?.writeText) {
      try {
        await navigator.clipboard.writeText(payload);
        pushToast("已复制诊断报告 JSON", "success");
        return;
      } catch {
        // Fall through to off-screen textarea execCommand fallback.
      }
    }
    if (typeof document !== "undefined") {
      let ok = false;
      const ta = document.createElement("textarea");
      ta.value = payload;
      ta.setAttribute("readonly", "");
      ta.style.position = "fixed";
      ta.style.opacity = "0";
      ta.style.left = "-9999px";
      document.body.appendChild(ta);
      try {
        ta.select();
        ta.setSelectionRange(0, payload.length);
        ok = typeof document.execCommand === "function" && document.execCommand("copy");
      } catch {
        ok = false;
      } finally {
        ta.remove();
      }
      if (ok) {
        pushToast("已复制诊断报告 JSON", "success");
        return;
      }
    }
    pushToast("复制诊断报告失败，请检查剪贴板权限", "error", 5000);
  }
</script>

<PageHeader subtitle="实时日志追踪、键鼠引擎轨迹、SSE 事件流与系统遥测">
  <button type="button" class="btn btn-sm" onclick={copyBundle}><Icon name="copy" size={12} />复制诊断包</button>
  <button type="button" class="icon" aria-label="刷新" title="刷新" disabled={busy} onclick={refresh}><Icon name="refresh" size={14} class={busy ? "animate-spin" : ""} /></button>
</PageHeader>

{#if linkState !== "live"}
  <div data-testid="diagnostics-offline-recovery" class="flex flex-col gap-2">
    <AgentErrorRecovery
      title={linkState === "offline" ? "后台 Daemon 当前离线" : "正在连接后台 Daemon…"}
      badge={linkDetail?.reason ?? linkState}
      description={formatOfflineReason(linkDetail, linkState)}
      retryLabel="重启后台服务"
      resetLabel="立即重连"
      loading={restartingDaemon || busy}
      onretry={() => void handleRestartDaemon()}
      onreset={() => void handleReconnect()}
    />
  </div>
{/if}

<Tabs
  bind:activeId={tab}
  tabs={[
    { id: "logs", label: "实时日志", icon: "terminal", badge: logs?.lines?.length || undefined },
    { id: "doctor", label: "系统自检", icon: "activity", badge: doctor ? (doctor.warn_count + doctor.fail_count) || undefined : undefined },
    { id: "input", label: "键鼠追踪", icon: "cursor" },
    { id: "sse", label: "实时事件流", icon: "bolt", badge: sseEvents.length || undefined },
    { id: "telemetry", label: "审计与系统遥测", icon: "chart-bar" },
    { id: "local", label: "本地日志 / 崩溃记录", icon: "file", badge: localLogs?.last_crash ? "!" : undefined },
  ]}
  ariaLabel="诊断视图"
/>

{#if tab === "logs"}
  <div class="grid gap-x-4 lg:grid-cols-2">
    <div>
      <div class="list-title">事件流</div>
      <div class="list">
        {#if diag}
          <div class="row compact"><div class="main name">当前 seq</div><span class="val mono">{diag.event_seq}</span></div>
          <div class="row compact"><div class="main name">旧路由命中 <span class="dim font-normal">迁移监控</span></div><span class="val mono">{diag.legacy_routes?.length ?? 0}</span></div>
        {:else}
          <div class="empty">{busy ? "加载中…" : "等待数据…"}</div>
        {/if}
      </div>
    </div>
    <div>
      <div class="list-title">
        日志级别
        {#if activeLogLevel}
          <span class="acts mono text-[11px] text-[var(--fg-2)]" data-testid="active-log-level">
            当前：{activeLogLevel.filter} (默认：{activeLogLevel.baseline})
          </span>
        {/if}
      </div>
      <div class="list">
        <form class="row flex-wrap" onsubmit={(e) => { e.preventDefault(); void applyFilter(); }}>
          <input class="input mono min-w-0 flex-1" placeholder="例如 info,tetherly_node=debug" bind:value={filterInput} aria-label="日志过滤器" />
          <button type="submit" class="btn btn-sm btn-primary" disabled={busy || !filterInput.trim()}>应用</button>
          <button type="button" class="btn btn-sm" disabled={busy} onclick={resetFilter}>恢复默认</button>
        </form>
      </div>
    </div>
  </div>

  <div class="list-title">日志尾部 <span class="acts dim">{logs?.lines?.length ?? 0} 行</span></div>
  <LiveTailLogConsole lines={parsedLogLines} sources={logSources} bind:liveTail onrefresh={() => void refresh()} />
{:else if tab === "doctor"}
  <div class="list-title">
    本机健康体检 (tetherly doctor)
    <span class="acts">
      <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void refresh()}><Icon name="refresh" size={12} />重新检查</button>
    </span>
  </div>
  {#if doctorError}
    <AlertBanner
      tone="danger"
      title="系统自检请求失败"
      description={doctorError}
      actionText="重试"
      onaction={() => void refresh()}
    />
  {:else if !doctor}
    <div class="list"><EmptyState compact icon="activity" title="正在运行诊断检查…" /></div>
  {:else}
    <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
      <div class="list row stat"><span class="k">总体状态</span><span class="v text-[16px] uppercase">{doctor.status}</span></div>
      <div class="list row stat"><span class="k">通过</span><span class="v text-emerald-500">{doctor.pass_count}</span></div>
      <div class="list row stat"><span class="k">警告</span><span class="v text-amber-500">{doctor.warn_count}</span></div>
      <div class="list row stat"><span class="k">失败</span><span class="v text-rose-500">{doctor.fail_count}</span></div>
    </div>
    <div class="list">
      {#each doctor.checks as chk (chk.id)}
        <div class="row hov flex-wrap">
          <span class="badge shrink-0 {chk.status === 'pass' ? 'badge-ok' : chk.status === 'warn' ? 'badge-warn' : 'badge-err'}">{chk.status}</span>
          <div class="main">
            <div class="flex items-center gap-2">
              <span class="name">{chk.title}</span>
              <span class="badge text-[10px]">{chk.category}</span>
            </div>
            <div class="sub">{chk.summary}</div>
            {#if chk.remediation}
              <div class="mt-1 text-[11px] text-amber-600 dark:text-amber-400">建议：{chk.remediation}</div>
            {/if}
          </div>
        </div>
      {/each}
    </div>
    <CodeBlock
      filename="doctor-report.json"
      language="json"
      code={JSON.stringify(doctor, null, 2)}
      maxHeight="220px"
    />
  {/if}
{:else if tab === "input"}
  {@const injectDegraded = Boolean(inputStatus?.inject_degraded ?? input?.input?.inject_degraded)}
  {#if injectDegraded}
    <div data-testid="input-inject-callout">
      <AlertBanner
        tone="warning"
        title="Windows 键鼠注入检测到第三方底层钩子阻滞 (WH_MOUSE_LL)"
        description="检测到第三方 Windows WH_MOUSE_LL 低级鼠标钩子（例如划词/截图工具、输入法插件、NVIDIA/游戏浮层、剪贴板增强工具等）阻塞了 SendInput，导致光标注入出现延迟。Tetherly 已自动启用 SetCursorPos 快速路径降级优化；如需恢复原生 SendInput，请在 Windows 上逐个关闭或退出上述冲突悬浮/钩子工具后重新测试移动光标。"
      />
    </div>
  {/if}
  {#if inputStatus}
    <div class="list-title">键鼠注入健康与遥测</div>
    <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
      <div class="list row stat">
        <span class="k">注入模式</span>
        <span
          class="badge mt-1 {injectDegraded ? 'badge-warn' : 'badge-ok'}"
          data-testid="input-inject-mode"
        >{injectDegraded ? "降级优化中 (SetCursorPos)" : "正常 (SendInput)"}</span>
      </div>
      <div class="list row stat">
        <span class="k">最近 / 峰值注入耗时</span>
        <span class="v text-[14px] mono" data-testid="input-inject-latency">
          {formatInjectMs(inputStatus.inject_last_us, inputStatus.rx_apply_last_us)} / {formatInjectMs(inputStatus.inject_max_us, inputStatus.rx_apply_max_us)}
        </span>
      </div>
      <div class="list row stat">
        <span class="k">注入合并 / 接收合并</span>
        <span class="v text-[15px] mono" data-testid="input-inject-coalesced">
          {formatMetricCount(inputStatus.inject_coalesced)} / {formatMetricCount(inputStatus.rx_moves_coalesced)}
        </span>
      </div>
      <div class="list row stat">
        <span class="k">采集合并 / 最大突发</span>
        <span class="v text-[15px] mono" data-testid="input-inject-capture">
          {formatMetricCount(inputStatus.capture_coalesced)} / {formatMetricCount(inputStatus.rx_burst_max)}
        </span>
      </div>
    </div>
    <div class="list">
      <div class="row compact"><div class="main name">状态 / 活跃对端</div><span class="val mono">{inputStatus.seat} · {inputStatus.channel_open ? "开启" : "空闲"}{inputStatus.active_peer ? ` · ${inputStatus.active_peer}` : ""}</span></div>
      <div class="row compact"><div class="main name">已应用 / 丢弃事件</div><span class="val mono">{formatMetricCount(inputStatus.applied)} / {formatMetricCount(inputStatus.dropped)}</span></div>
      <div class="row compact"><div class="main name">合并统计 (inject / rx_moves / capture / rx_burst_max)</div><span class="val mono">{formatMetricCount(inputStatus.inject_coalesced)} / {formatMetricCount(inputStatus.rx_moves_coalesced)} / {formatMetricCount(inputStatus.capture_coalesced)} / {formatMetricCount(inputStatus.rx_burst_max)}</span></div>
    </div>
  {/if}
  <div class="list-title">
    键鼠追踪环形缓冲
    <span class="acts">
      <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void withToast(() => api.releaseInput(), "已收回键鼠")}>收回键鼠</button>
    </span>
  </div>
  <div class="list">
    {#if !inputTrace}
      <EmptyState compact icon="cursor" title="等待键鼠轨迹数据…" />
    {:else}
      <div class="row compact"><div class="main name">当前 seat / 控制通道</div><span class="val mono">{inputTrace.seat} · {inputTrace.channel_open ? "开启" : "空闲"}</span></div>
      {#each reversedInputTrace as ent, idx (idx)}
        <div class="row compact hov">
          <span class="badge mono shrink-0">{ent.kind}</span>
          <div class="main mono text-[11.5px] break-all">{ent.detail}</div>
          <span class="val mono text-[11px]">{whenMs(ent.ts_ms)}</span>
        </div>
      {:else}
        <EmptyState compact icon="cursor" title="暂无键鼠决策轨迹" />
      {/each}
    {/if}
  </div>
{:else if tab === "sse"}
  <div class="flex items-center gap-2">
    <input class="input flex-1" bind:value={sseTopicFilter} placeholder="按事件类型或摘要过滤，例如 input / layout / device…" aria-label="过滤实时事件" />
  </div>
  <div class="list">
    {#if filteredSse.length === 0}
      <EmptyState compact icon="bolt" title="暂无匹配的 SSE 事件" />
    {:else}
      {#each filteredSse as ev (ev.uid)}
        <div class="row compact hov">
          <span class="badge mono shrink-0">#{ev.id}</span>
          <span class="badge badge-accent shrink-0">{ev.type}</span>
          <div class="main mono text-[11.5px] truncate">{ev.summary || "—"}</div>
          <span class="val mono text-[11px]">{whenMs(ev.tsMs)}</span>
        </div>
      {/each}
    {/if}
  </div>
{:else if tab === "telemetry"}
  {#if sysTel}
    <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
      <div class="list row stat"><span class="k">RSS 内存</span><span class="v text-[16px]">{sysTel.process.memory_rss_formatted}</span></div>
      <div class="list row stat"><span class="k">线程数</span><span class="v">{sysTel.process.thread_count}</span></div>
      <div class="list row stat"><span class="k">CPU 核心 / 系统</span><span class="v text-[15px]">{sysTel.host.num_cpus}C · {sysTel.host.os}</span></div>
      <div class="list row stat"><span class="k">运行时间</span><span class="v text-[16px]">{uptime(sysTel.process.uptime_secs)}</span></div>
    </div>
  {/if}
  {#if traffic}
    <div class="list-title">
      通道流量统计
      <span class="acts"><button type="button" class="btn btn-sm btn-text" onclick={() => void withToast(() => api.resetTrafficMetrics().then((t) => (traffic = t)), "已清零统计")}>重置计数</button></span>
    </div>
    <div class="list">
      <div class="row compact"><div class="main name">总发送 / 接收</div><span class="val mono">{bytes(traffic.total_tx_bytes)} / {bytes(traffic.total_rx_bytes)}</span></div>
      <div class="row compact"><div class="main name">控制通道 (tx/rx frames)</div><span class="val mono">{traffic.control.tx_frames} / {traffic.control.rx_frames}</span></div>
      <div class="row compact"><div class="main name">键鼠通道 (tx/rx frames)</div><span class="val mono">{traffic.input.tx_frames} / {traffic.input.rx_frames}</span></div>
      <div class="row compact"><div class="main name">屏幕通道 (tx/rx frames)</div><span class="val mono">{traffic.screen.tx_frames} / {traffic.screen.rx_frames}</span></div>
      <div class="row compact"><div class="main name">文件通道 (tx/rx bytes)</div><span class="val mono">{bytes(traffic.file.tx_bytes)} / {bytes(traffic.file.rx_bytes)}</span></div>
    </div>
  {/if}
  {#if screenStat}
    {@const screenCodec = screenStat.codec ?? screenStat.profile}
    <div class="list-title">屏幕流媒体指标</div>
    <div class="list" data-testid="screen-telemetry">
      <div class="row compact">
        <div class="main name">流状态</div>
        <span class="val mono">{screenStat.state} · {screenStat.channel_open ? "通道开启" : "空闲"}</span>
      </div>
      <div class="row compact">
        <div class="main name">编码 / 档位</div>
        <span class="val mono uppercase">{screenCodec} · {screenStat.scale_pct}%</span>
      </div>
      <div class="row compact">
        <div class="main name">目标码率 / 帧率</div>
        <span class="val mono">{Math.round(screenStat.bitrate_bps / 1000)} kbps · {screenStat.fps_target} FPS</span>
      </div>
      <div class="row compact">
        <div class="main name">丢帧 / 帧缺口</div>
        <span class="val mono">drops {screenStat.dropped} · gaps {screenStat.gaps}</span>
      </div>
      <div class="row compact">
        <div class="main name">网络健康度</div>
        <span class="val mono">
          {screenStat.network_health}
          {screenStat.is_congested ? " · 拥塞" : ""}
          {screenStat.rtt_latest_us != null ? ` · ${Math.round(screenStat.rtt_latest_us / 1000)} ms` : ""}
        </span>
      </div>
    </div>
  {/if}
  <div class="list-title">
    安全审计日志
    <span class="acts flex items-center gap-2">
      <select class="field" aria-label="审计严重级别过滤" bind:value={auditSeverity}>
        <option value="all">全部级别</option>
        <option value="info">info</option>
        <option value="warn">warn</option>
        <option value="error">error</option>
        <option value="critical">critical</option>
      </select>
      <span class="dim">{filteredAuditEntries.length} / {audit?.returned ?? 0} 条</span>
      <button type="button" class="btn btn-sm btn-text btn-danger" onclick={() => void clearAuditTrail()}>清空审计</button>
    </span>
  </div>
  <div class="list">
    {#each filteredAuditEntries as a (a.id)}
      <div class="row compact hov">
        <span class="badge shrink-0">{a.category}</span>
        <span class="badge shrink-0 {a.severity === 'error' || a.severity === 'critical' ? 'badge-err' : a.severity === 'warn' ? 'badge-warn' : ''}">{a.severity}</span>
        <div class="main"><div class="name text-[12px]">{a.action}{a.target ? ` · ${a.target}` : ""}</div><div class="sub">{a.summary}</div></div>
        <span class="val mono text-[11px]">{whenMs(a.timestamp_ms)}</span>
      </div>
    {:else}
      <EmptyState compact icon="shield" title="暂无审计条目" />
    {/each}
  </div>
{:else if tab === "local"}
  <div class="list-title">
    本地日志与崩溃记录
    <span class="acts flex items-center gap-2">
      <button type="button" class="btn btn-sm" disabled={localLogsLoading} onclick={() => void loadLocalLogs()}>
        <Icon name="refresh" size={12} />刷新本地日志
      </button>
      <button type="button" class="btn btn-sm btn-primary" disabled={restartingDaemon} onclick={() => void handleRestartDaemon()}>
        <Icon name="power" size={12} />{restartingDaemon ? "重启中…" : "重启后台服务"}
      </button>
    </span>
  </div>

  {#if localLogs?.last_crash}
    <div data-testid="local-crash-card" class="flex flex-col gap-2">
      <AgentErrorRecovery
        title="检测到最近一次后台崩溃记录"
        badge="last_crash.json"
        description={typeof localLogs.last_crash.panic === "string"
          ? localLogs.last_crash.panic
          : JSON.stringify(localLogs.last_crash)}
        retryLabel="重启后台服务"
        resetLabel="刷新记录"
        loading={restartingDaemon}
        onretry={() => void handleRestartDaemon()}
        onreset={() => void loadLocalLogs()}
      />
      <CodeBlock
        filename="last_crash.json"
        language="json"
        code={JSON.stringify(localLogs.last_crash, null, 2)}
        maxHeight="180px"
      />
    </div>
  {:else}
    <div class="list"><EmptyState compact icon="check-circle" title="未检测到崩溃记录 (last_crash.json)" /></div>
  {/if}

  <div class="list-title">Daemon 本地日志 (tetherly.log) <span class="acts dim">{localLogs?.daemon_log.length ?? 0} 行</span></div>
  <CodeBlock
    filename="tetherly.log"
    language="log"
    code={localLogs?.daemon_log.length ? localLogs.daemon_log.join("\n") : "（暂无本地 tetherly.log 记录，仅在桌面壳环境读取本地日志目录）"}
    showLineNumbers={true}
    maxHeight="220px"
  />

  <div class="list-title">桌面壳日志 (shell.log) <span class="acts dim">{localLogs?.shell_log.length ?? 0} 行</span></div>
  <CodeBlock
    filename="shell.log"
    language="log"
    code={localLogs?.shell_log.length ? localLogs.shell_log.join("\n") : "（暂无本地 shell.log 记录）"}
    showLineNumbers={true}
    maxHeight="200px"
  />
{/if}
