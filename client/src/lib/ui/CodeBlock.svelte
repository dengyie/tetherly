<script lang="ts">
  // Ported from awesome-ui/vanilla/CodeBlock.js (#17):
  // Structured monospace viewer with header, copy button, optional line numbers.
  import Icon from "./Icon.svelte";

  let {
    code = "",
    language = "",
    filename = "",
    showLineNumbers = false,
    showCopy = true,
    maxHeight = "260px",
    class: className = "",
  }: {
    code: string;
    language?: string;
    filename?: string;
    showLineNumbers?: boolean;
    showCopy?: boolean;
    maxHeight?: string;
    class?: string;
  } = $props();

  let copied = $state(false);
  let timer: ReturnType<typeof setTimeout> | null = null;

  $effect(() => () => {
    if (timer) {
      clearTimeout(timer);
      timer = null;
    }
  });

  async function copyCode() {
    if (typeof navigator === "undefined" || !navigator.clipboard) return;
    try {
      await navigator.clipboard.writeText(code);
      copied = true;
      if (timer) clearTimeout(timer);
      timer = setTimeout(() => {
        copied = false;
        timer = null;
      }, 2000);
    } catch {
      copied = false;
    }
  }

  const lines = $derived(code.replace(/\n$/, "").split("\n"));
</script>

<div
  class="overflow-hidden rounded-xl border border-[var(--line)] bg-[var(--card-2)] font-mono text-xs {className}"
  data-testid="code-block"
>
  {#if language || filename || showCopy}
    <div class="flex items-center justify-between border-b border-[var(--line-2)] bg-[var(--card)] px-3 py-1.5">
      <div class="flex min-w-0 items-center gap-2 text-[11px] text-[var(--muted)]">
        <Icon name="terminal" size={12} />
        {#if filename}
          <span class="truncate font-medium text-[var(--fg-2)]">{filename}</span>
        {/if}
        {#if language}
          <span class="badge text-[9.5px] uppercase">{language}</span>
        {/if}
      </div>
      {#if showCopy}
        <button
          type="button"
          class="inline-flex shrink-0 items-center gap-1 rounded-md border-0 bg-transparent px-2 py-0.5 text-[11px] text-[var(--muted)] hover:bg-[var(--pill)] hover:text-[var(--fg)] cursor-pointer"
          aria-label="复制代码"
          onclick={() => void copyCode()}
        >
          <Icon name={copied ? "check" : "copy"} size={12} class={copied ? "text-emerald-500" : ""} />
          <span>{copied ? "已复制" : "复制"}</span>
        </button>
      {/if}
    </div>
  {/if}
  <div class="overflow-auto p-3 text-[12px] leading-relaxed text-[var(--fg)]" style={maxHeight ? `max-height: ${maxHeight}` : undefined}>
    <pre class="m-0 whitespace-pre-wrap break-words">{#if showLineNumbers}<code>{#each lines as line, idx (idx)}<div class="flex"><span class="w-8 shrink-0 select-none pr-3 text-right text-[var(--muted)]">{idx + 1}</span><span class="flex-1">{line || " "}</span></div>{/each}</code>{:else}<code>{code}</code>{/if}</pre>
  </div>
</div>
