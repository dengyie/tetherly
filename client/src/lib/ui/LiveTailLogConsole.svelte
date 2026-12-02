<script lang="ts">
  // Ported from awesome-ui/vanilla/LiveTailLogConsole.js (ledger #106): searchable,
  // filterable monospace log stream viewer with live-tail auto-scroll and copy support.
  import Icon from "./Icon.svelte";

  export type LogEntry = {
    ts?: string;
    level: "info" | "warn" | "error" | "success" | "debug";
    message: string;
    source?: string;
  };

  let {
    lines = [],
    sources = [],
    searchPlaceholder = "筛选日志关键词…",
    maxLines = 400,
    liveTail = $bindable(true),
    levelFilter = $bindable("all"),
    oncopy,
    onrefresh,
  }: {
    lines?: LogEntry[];
    sources?: string[];
    searchPlaceholder?: string;
    maxLines?: number;
    liveTail?: boolean;
    levelFilter?: string;
    oncopy?: (text: string) => void;
    onrefresh?: () => void;
  } = $props();

  let query = $state("");
  let sourceFilter = $state("all");
  let scrollEl: HTMLDivElement | undefined = $state();

  const LEVEL_DOT: Record<string, string> = {
    info: "bg-sky-500",
    warn: "bg-amber-500",
    error: "bg-rose-500",
    success: "bg-emerald-500",
    debug: "bg-zinc-500",
  };

  const filtered = $derived.by(() => {
    const q = query.trim().toLowerCase();
    const out = lines.filter((line) => {
      if (levelFilter !== "all" && line.level !== levelFilter) return false;
      if (sourceFilter !== "all" && line.source !== sourceFilter) return false;
      if (q) {
        const msg = (line.message ?? "").toLowerCase();
        const src = (line.source ?? "").toLowerCase();
        if (!msg.includes(q) && !src.includes(q)) return false;
      }
      return true;
    });
    return maxLines > 0 ? out.slice(-maxLines) : out;
  });

  $effect(() => {
    if (liveTail && scrollEl && filtered.length >= 0) {
      scrollEl.scrollTop = scrollEl.scrollHeight;
    }
  });

  function copyVisible() {
    const text = filtered
      .map((l) => [l.ts, l.level.toUpperCase(), l.source, l.message].filter(Boolean).join(" "))
      .join("\n");
    if (oncopy) oncopy(text);
    else if (typeof navigator !== "undefined" && navigator.clipboard) {
      void navigator.clipboard.writeText(text);
    }
  }
</script>

<div data-live-tail-console class="w-full overflow-hidden rounded-xl border border-neutral-800 bg-neutral-950 text-neutral-200">
  <div class="flex flex-wrap items-center gap-2 border-b border-neutral-800 px-3 py-2">
    <select
      aria-label="日志级别过滤"
      bind:value={levelFilter}
      class="rounded-md border border-neutral-700 bg-neutral-900 px-2 py-1 text-xs text-neutral-200 focus:outline-none"
    >
      <option value="all">全部级别</option>
      <option value="error">ERROR</option>
      <option value="warn">WARN</option>
      <option value="info">INFO</option>
      <option value="debug">DEBUG</option>
    </select>
    {#if sources.length > 0}
      <select
        aria-label="日志来源过滤"
        bind:value={sourceFilter}
        class="rounded-md border border-neutral-700 bg-neutral-900 px-2 py-1 text-xs text-neutral-200 focus:outline-none"
      >
        <option value="all">全部来源</option>
        {#each sources as s (s)}
          <option value={s}>{s}</option>
        {/each}
      </select>
    {/if}
    <div class="relative min-w-[140px] flex-1 flex items-center">
      <span class="pointer-events-none absolute left-2 text-neutral-500 inline-flex">
        <Icon name="search" size={13} />
      </span>
      <input
        type="text"
        bind:value={query}
        placeholder={searchPlaceholder}
        aria-label={searchPlaceholder}
        class="w-full rounded-md border border-neutral-700 bg-neutral-900 py-1 pl-7 pr-2 text-xs text-neutral-200 placeholder:text-neutral-500 focus:outline-none focus:ring-1 focus:ring-neutral-500"
      />
    </div>
    <button
      type="button"
      onclick={() => (liveTail = !liveTail)}
      class="inline-flex shrink-0 items-center gap-1.5 rounded-md px-2.5 py-1 text-xs font-medium transition-colors cursor-pointer {liveTail
        ? 'border border-emerald-500/40 bg-emerald-500/15 text-emerald-400'
        : 'border border-neutral-700 bg-neutral-900 text-neutral-300'}"
    >
      <Icon name={liveTail ? "bolt" : "pause"} size={12} />
      {liveTail ? "实时追踪" : "已暂停"}
    </button>
    {#if onrefresh}
      <button
        type="button"
        aria-label="刷新日志"
        onclick={() => onrefresh?.()}
        class="inline-flex shrink-0 items-center gap-1 rounded-md border border-neutral-700 bg-neutral-900 px-2 py-1 text-xs text-neutral-300 hover:bg-neutral-800 cursor-pointer"
      >
        <Icon name="refresh" size={12} />
      </button>
    {/if}
    <button
      type="button"
      aria-label="复制日志"
      onclick={copyVisible}
      class="inline-flex shrink-0 items-center gap-1 rounded-md border border-neutral-700 bg-neutral-900 px-2 py-1 text-xs text-neutral-300 hover:bg-neutral-800 cursor-pointer"
    >
      <Icon name="copy" size={12} />
      复制
    </button>
  </div>
  <div
    bind:this={scrollEl}
    data-tail-lines
    class="max-h-96 min-h-48 overflow-y-auto px-3 py-2 font-mono text-[11.5px] leading-5 text-neutral-300"
  >
    {#if filtered.length === 0}
      <p class="py-6 text-center text-neutral-500 m-0">暂无匹配的日志行</p>
    {:else}
      {#each filtered as line, i (i)}
        <div data-tail-line class="flex items-start gap-2 whitespace-pre-wrap break-all">
          {#if line.ts}
            <span class="shrink-0 text-neutral-500">{line.ts}</span>
          {/if}
          <span class="mt-1.5 h-1.5 w-1.5 shrink-0 rounded-full {LEVEL_DOT[line.level] ?? LEVEL_DOT.info}"></span>
          <span class="min-w-0 flex-1 text-neutral-200">{line.message}</span>
          {#if line.source}
            <span class="shrink-0 rounded bg-neutral-800 px-1.5 text-[10px] text-neutral-400">{line.source}</span>
          {/if}
        </div>
      {/each}
    {/if}
  </div>
</div>
