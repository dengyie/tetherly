<script lang="ts">
  // Ported from awesome-ui/vanilla/ConfirmDialog.js (ledger #39): accessible modal
  // confirmation dialog with Esc/backdrop close, optional typed confirmation, and loading state.
  import Icon from "./Icon.svelte";

  export type ConfirmTone = "default" | "warning" | "danger";

  let {
    open = $bindable(false),
    title = "确认操作",
    description = "",
    confirmText = "确认",
    cancelText = "取消",
    tone = "default" as ConfirmTone,
    requireText = "",
    loading = false,
    onconfirm,
    oncancel,
  }: {
    open?: boolean;
    title?: string;
    description?: string;
    confirmText?: string;
    cancelText?: string;
    tone?: ConfirmTone;
    requireText?: string;
    loading?: boolean;
    onconfirm?: () => void;
    oncancel?: () => void;
  } = $props();

  let typed = $state("");

  const TONE_META: Record<ConfirmTone, { chip: string; button: string; icon: string }> = {
    danger: {
      chip: "bg-red-500/12 text-red-500",
      button: "bg-red-600 hover:bg-red-500 text-white",
      icon: "alert-triangle",
    },
    warning: {
      chip: "bg-amber-500/12 text-amber-500",
      button: "bg-amber-500 hover:bg-amber-400 text-white",
      icon: "alert-triangle",
    },
    default: {
      chip: "bg-[var(--accent-soft)] text-[var(--accent)]",
      button: "bg-[var(--accent)] hover:opacity-90 text-white",
      icon: "info",
    },
  };

  const meta = $derived(TONE_META[tone] ?? TONE_META.default);
  const canConfirm = $derived(!loading && (!requireText || typed === requireText));

  $effect(() => {
    if (open) typed = "";
  });

  function cancel() {
    if (loading) return;
    open = false;
    oncancel?.();
  }

  function accept() {
    if (!canConfirm) return;
    onconfirm?.();
  }

  function onKey(e: KeyboardEvent) {
    if (open && e.key === "Escape") {
      e.preventDefault();
      cancel();
    }
  }
</script>

<svelte:document onkeydown={onKey} />

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-center justify-center bg-black/45 p-4 backdrop-blur-xs"
    role="dialog"
    aria-modal="true"
    aria-label={title}
    tabindex="-1"
    onclick={(e) => {
      if (e.target === e.currentTarget) cancel();
    }}
    onkeydown={(e) => {
      if (e.key === "Escape") cancel();
    }}
  >
    <div class="w-full max-w-sm rounded-2xl border border-[var(--line)] bg-[var(--card)] p-5 shadow-2xl text-[var(--fg)]">
      <div class="flex items-start gap-3">
        <span class="flex h-9 w-9 shrink-0 items-center justify-center rounded-full {meta.chip}">
          <Icon name={meta.icon} size={18} />
        </span>
        <div class="min-w-0 pt-0.5">
          <h2 class="text-sm font-semibold text-[var(--fg)]">{title}</h2>
          {#if description}
            <p class="mt-1 text-xs leading-relaxed text-[var(--muted)]">{description}</p>
          {/if}
        </div>
      </div>

      {#if requireText}
        <div class="mt-4">
          <label for="confirm-typed-input" class="mb-1.5 block text-[11px] text-[var(--muted)]">
            输入 <span class="font-mono font-semibold text-[var(--fg)]">{requireText}</span> 以确认
          </label>
          <input
            id="confirm-typed-input"
            type="text"
            bind:value={typed}
            placeholder={requireText}
            class="w-full rounded-lg border border-[var(--line)] bg-[var(--card-2)] px-2.5 py-1.5 font-mono text-xs text-[var(--fg)] placeholder:text-[var(--faint)] focus:outline-none focus:ring-2 focus:ring-[var(--accent)]"
          />
        </div>
      {/if}

      <div class="mt-5 flex justify-end gap-2">
        <button
          type="button"
          class="rounded-lg border border-[var(--line)] bg-[var(--pill)] px-3 py-1.5 text-xs font-medium text-[var(--fg-2)] transition-colors hover:bg-[var(--pill-hover)] disabled:opacity-50 cursor-pointer"
          disabled={loading}
          onclick={cancel}
        >
          {cancelText}
        </button>
        <button
          type="button"
          class="inline-flex items-center gap-1.5 rounded-lg px-3 py-1.5 text-xs font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-50 cursor-pointer {meta.button}"
          disabled={!canConfirm}
          onclick={accept}
        >
          {#if loading}
            <span class="animate-spin inline-flex"><Icon name="loader" size={12} /></span>
          {/if}
          {confirmText}
        </button>
      </div>
    </div>
  </div>
{/if}
