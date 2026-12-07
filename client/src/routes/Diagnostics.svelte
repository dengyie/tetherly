<script lang="ts">
  import type { SseEventRecord } from "../App.svelte";
  import type { Api, SysTelemetry } from "../lib/api/client";
  import type {
    AuditTrail,
    Diagnostics,
    DoctorReport,
    InputTrace,
    LogTail,
    ScreenStatus,
    TrafficTelemetry,
  } from "../lib/api/gen/api";
  import type { DevicesState } from "../lib/stores/devices";
  import type { InputState } from "../lib/stores/input";
  import { bytes, uptime, whenMs } from "../lib/fmt";
  import { pushToast, withToast } from "../lib/ui/toast";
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
  }: {
    api: Api;
    sseEvents?: SseEventRecord[];
    devices?: DevicesState;
    input?: InputState;
  } = $props();

  let tab = $state("logs");
  let diag = $state<Diagnostics | null>(null);
  let logs = $state<LogTail | null>(null);
  let doctor = $state<DoctorReport | null>(null);
  let inputTrace = $state<InputTrace | null>(null);
  let sysTel = $state<SysTelemetry | null>(null);
  let traffic = $state<TrafficTelemetry | null>(null);
  let screenStat = $state<ScreenStatus | null>(null);
  let audit = $state<AuditTrail | null>(null);
  let filterInput = $state("");
  let sseTopicFilter = $state("");
  let liveTail = $state(true);
  let busy = $state(false);
  let refreshGen = 0;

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
  const reversedInputTrace = $derived(inputTrace ? inputTrace.entries.slice().reverse() : []);
  const filteredSse = $derived.by(() => {
    const q = sseTopicFilter.trim().toLowerCase();
    return q ? sseEvents.filter((e) => e.type.toLowerCase().includes(q) || e.summary.toLowerCase().includes(q)) : sseEvents;
  });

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
          const [doc, sc] = await Promise.all([api.doctor().catch(() => null), screenPromise]);
          if (gen !== refreshGen) return;
          doctor = doc;
          if (sc) screenStat = sc;
        } else if (activeTab === "input") {
          const [it, sc] = await Promise.all([api.inputTrace().catch(() => null), screenPromise]);
          if (gen !== refreshGen) return;
          inputTrace = it;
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

  $effect(() => {
    void tab;
    void refresh();
  });

  $effect(() => () => {
    refreshGen += 1;
  });

  async function applyFilter() {
    busy = true;
    const ok = await withToast(() => api.setLogLevel({ filter: filterInput }), "日志级别已应用");
    busy = false;
    if (ok) await refresh();
  }
  async function resetFilter() {
    busy = true;
    const ok = await withToast(() => api.setLogLevel({ reset: true }), "已恢复默认日志级别");
    busy = false;
    if (ok) {
      filterInput = "";
      await refresh();
    }
  }
  async function copyBundle() {
    const payload = JSON.stringify({
      diagnostics: diag,
      system: sysTel,
      traffic,
      screen: screenStat,
      input: input?.input ?? null,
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

<Tabs
  bind:activeId={tab}
  tabs={[
    { id: "logs", label: "实时日志", icon: "terminal", badge: logs?.lines.length || undefined },
    { id: "doctor", label: "系统自检", icon: "activity", badge: doctor ? (doctor.warn_count + doctor.fail_count) || undefined : undefined },
    { id: "input", label: "键鼠追踪", icon: "cursor" },
    { id: "sse", label: "实时事件流", icon: "bolt", badge: sseEvents.length || undefined },
    { id: "telemetry", label: "审计与系统遥测", icon: "chart-bar" },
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
          <div class="row compact"><div class="main name">旧路由命中 <span class="dim font-normal">迁移监控</span></div><span class="val mono">{diag.legacy_routes.length}</span></div>
        {:else}
          <div class="empty">{busy ? "加载中…" : "等待数据…"}</div>
        {/if}
      </div>
    </div>
    <div>
      <div class="list-title">日志级别</div>
      <div class="list">
        <form class="row flex-wrap" onsubmit={(e) => { e.preventDefault(); void applyFilter(); }}>
          <input class="input mono min-w-0 flex-1" placeholder="例如 info,tetherly_node=debug" bind:value={filterInput} aria-label="日志过滤器" />
          <button type="submit" class="btn btn-sm btn-primary" disabled={busy || !filterInput.trim()}>应用</button>
          <button type="button" class="btn btn-sm" disabled={busy} onclick={resetFilter}>恢复默认</button>
        </form>
      </div>
    </div>
  </div>

  <div class="list-title">日志尾部 <span class="acts dim">{logs?.lines.length ?? 0} 行</span></div>
  <LiveTailLogConsole lines={parsedLogLines} bind:liveTail onrefresh={() => void refresh()} />
{:else if tab === "doctor"}
  <div class="list-title">
    本机健康体检 (tetherly doctor)
    <span class="acts">
      <button type="button" class="btn btn-sm" disabled={busy} onclick={() => void refresh()}><Icon name="refresh" size={12} />重新检查</button>
    </span>
  </div>
  {#if !doctor}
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
  <div class="list-title">安全审计日志 <span class="acts dim">{audit?.returned ?? 0} 条</span></div>
  <div class="list">
    {#each audit?.entries ?? [] as a (a.id)}
      <div class="row compact hov">
        <span class="badge shrink-0">{a.category}</span>
        <div class="main"><div class="name text-[12px]">{a.action}{a.target ? ` · ${a.target}` : ""}</div><div class="sub">{a.summary}</div></div>
        <span class="val mono text-[11px]">{whenMs(a.timestamp_ms)}</span>
      </div>
    {:else}
      <EmptyState compact icon="shield" title="暂无审计条目" />
    {/each}
  </div>
{/if}
