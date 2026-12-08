<script lang="ts">
  // Ported from awesome-ui #239 AgentErrorRecovery (`react/AgentErrorRecovery.tsx`),
  // adapted to Svelte 5 runes, Tetherly theme tokens, and loading/busy states.
  import Icon from "./Icon.svelte";

  let {
    title = "Oops! Something went wrong",
    description = "The agent run failed unexpectedly. Please try again.",
    runId = "",
    badge = "",
    retryLabel = "Retry",
    resetLabel = "",
    supportText = "",
    loading = false,
    onretry,
    onreset,
    className = "",
  }: {
    title?: string;
    description?: string;
    runId?: string;
    badge?: string;
    retryLabel?: string;
    resetLabel?: string;
    supportText?: string;
    loading?: boolean;
    onretry?: () => void;
    onreset?: () => void;
    className?: string;
  } = $props();

  const chipText = $derived((runId || badge).trim());
</script>

<div
  data-agent-error=""
  role="alert"
  class="flex flex-col items-center justify-center rounded-xl border border-[var(--line)] bg-[var(--card)] px-6 py-8 text-center {className}"
>
  <div
    aria-hidden="true"
    class="flex h-12 w-12 items-center justify-center rounded-full bg-rose-500/12 text-rose-500"
  >
    <Icon name="alert-triangle" size={24} strokeWidth={2} />
  </div>
  <p data-agent-error-title="" class="m-0 mt-4 text-[15px] font-semibold text-[var(--fg)]">
    {title}
  </p>
  {#if chipText}
    <code
      data-agent-error-run=""
      class="mt-1.5 rounded bg-[var(--pill)] px-2 py-0.5 font-mono text-[11px] text-[var(--muted)]"
    >
      {chipText}
    </code>
  {/if}
  {#if description}
    <p data-agent-error-description="" class="m-0 mt-2 max-w-md text-xs leading-relaxed text-[var(--muted)]">
      {description}
    </p>
  {/if}
  {#if retryLabel || resetLabel}
    <div data-agent-error-actions="" class="mt-5 flex flex-wrap items-center justify-center gap-2">
      {#if retryLabel}
        <button
          type="button"
          data-agent-error-retry=""
          disabled={loading}
          aria-busy={loading}
          onclick={() => onretry?.()}
          class="inline-flex items-center gap-1.5 rounded-lg border-0 bg-[var(--fg)] px-4 py-2 text-xs font-semibold text-[var(--bg)] transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
        >
          {#if loading}
            <Icon name="loader" size={13} class="animate-spin" />
          {/if}
          <span>{retryLabel}</span>
        </button>
      {/if}
      {#if resetLabel}
        <button
          type="button"
          data-agent-error-reset=""
          disabled={loading}
          onclick={() => onreset?.()}
          class="inline-flex items-center gap-1.5 rounded-lg border border-[var(--line)] bg-[var(--pill)] px-4 py-2 text-xs font-semibold text-[var(--fg-2)] transition-colors hover:bg-[var(--pill-hover)] hover:text-[var(--fg)] disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer"
        >
          {resetLabel}
        </button>
      {/if}
    </div>
  {/if}
  {#if supportText}
    <p data-agent-error-support="" class="m-0 mt-4 text-[11px] text-[var(--muted)]">
      {supportText}
    </p>
  {/if}
</div>
