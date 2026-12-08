<script lang="ts">
  // Ported from awesome-ui #131 EditableHeading (`react/EditableHeading.tsx`),
  // adapted to Svelte 5 runes, Tetherly theme tokens, IME guards, and async error recovery.
  import { tick, untrack } from "svelte";
  import Icon from "./Icon.svelte";

  let {
    value,
    displayValue,
    placeholder = "未命名",
    title = "点击重命名",
    ariaLabel,
    size = "md",
    disabled = false,
    busy = false,
    allowEmpty = false,
    maxLength = 64,
    showControls = false,
    editing = $bindable(false),
    onEditChange,
    onCommit,
    onCancel,
    className = "",
  }: {
    value: string;
    displayValue?: string;
    placeholder?: string;
    title?: string;
    ariaLabel?: string;
    size?: "sm" | "md" | "lg";
    disabled?: boolean;
    busy?: boolean;
    allowEmpty?: boolean;
    maxLength?: number;
    showControls?: boolean;
    editing?: boolean;
    onEditChange?: (next: boolean) => void;
    onCommit?: (next: string) => void | Promise<void>;
    onCancel?: () => void;
    className?: string;
  } = $props();

  let draft = $state("");
  let inputEl = $state<HTMLInputElement | null>(null);
  let composing = $state(false);
  let committing = false;
  let ignoreNextBlur = false;

  let wasEditing = false;

  $effect(() => {
    if (!editing) {
      draft = value;
    }
  });

  $effect(() => {
    const entering = editing && !wasEditing;
    wasEditing = editing;
    if (entering) {
      draft = untrack(() => value);
      void tick().then(() => {
        if (!editing || !inputEl) return;
        inputEl.focus();
        inputEl.select();
      });
    }
  });

  function setEditingState(next: boolean) {
    if (editing !== next) {
      editing = next;
    }
    onEditChange?.(next);
  }

  export function startEdit() {
    if (disabled || busy) return;
    draft = value;
    setEditingState(true);
  }

  export function cancel() {
    if (busy || committing) return;
    ignoreNextBlur = true;
    composing = false;
    draft = value;
    setEditingState(false);
    onCancel?.();
    queueMicrotask(() => {
      ignoreNextBlur = false;
    });
  }

  export async function commit() {
    if (committing || busy) return;
    const trimmed = draft.trim();
    const baseline = value.trim();
    if (!allowEmpty && !trimmed) {
      cancel();
      return;
    }
    if (trimmed === baseline) {
      ignoreNextBlur = true;
      setEditingState(false);
      queueMicrotask(() => {
        ignoreNextBlur = false;
      });
      return;
    }
    committing = true;
    try {
      await onCommit?.(trimmed);
      ignoreNextBlur = true;
      setEditingState(false);
      queueMicrotask(() => {
        ignoreNextBlur = false;
      });
    } catch {
      // Keep editor open so the operator can fix validation/API errors.
      void tick().then(() => {
        inputEl?.focus();
      });
    } finally {
      committing = false;
    }
  }

  function handleKeyDown(e: KeyboardEvent) {
    if (e.isComposing || composing || e.keyCode === 229) return;
    if (e.key === "Enter") {
      e.preventDefault();
      e.stopPropagation();
      void commit();
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      cancel();
    }
  }

  function handleBlur() {
    if (ignoreNextBlur || composing || busy || committing) return;
    void commit();
  }

  const sizeClass = $derived(
    size === "lg"
      ? "text-[18px] font-semibold px-2 py-1"
      : size === "sm"
        ? "text-[13px] font-medium px-1.5 py-0.5"
        : "text-[14.5px] font-semibold px-2 py-0.5",
  );
  const inputSizeClass = $derived(
    size === "lg"
      ? "text-[17px] font-semibold px-2 py-1"
      : size === "sm"
        ? "text-[12.5px] font-medium px-1.5 py-0.5"
        : "text-[14px] font-semibold px-2 py-0.5",
  );
  const shownLabel = $derived(displayValue ?? value);
</script>

<div class="inline-edit {className}" data-editable-heading="">
  {#if editing}
    <div class="inline-edit-row">
      <input
        bind:this={inputEl}
        data-heading-input=""
        type="text"
        maxlength={maxLength}
        aria-label={ariaLabel ?? title}
        {placeholder}
        disabled={busy}
        bind:value={draft}
        class="inline-edit-input {inputSizeClass}"
        oncompositionstart={() => (composing = true)}
        oncompositionend={() => (composing = false)}
        onkeydown={handleKeyDown}
        onblur={handleBlur}
      />
      {#if showControls}
        <button
          type="button"
          class="inline-edit-ctl save"
          title="保存"
          aria-label="保存名称"
          disabled={busy}
          onmousedown={(e) => e.preventDefault()}
          onclick={() => void commit()}
        >
          <Icon name="check" size={12} />
        </button>
        <button
          type="button"
          class="inline-edit-ctl"
          title="取消"
          aria-label="取消重命名"
          disabled={busy}
          onmousedown={(e) => e.preventDefault()}
          onclick={cancel}
        >
          <Icon name="x" size={12} />
        </button>
      {/if}
    </div>
  {:else}
    <button
      type="button"
      data-heading-display=""
      {title}
      aria-label={ariaLabel ?? `${shownLabel}（${title}）`}
      {disabled}
      onclick={startEdit}
      class="inline-edit-btn group {sizeClass}"
    >
      <span class="truncate">{shownLabel}</span>
      <span class="inline-edit-cue" aria-hidden="true">
        <Icon name="edit" size={size === "sm" ? 11 : 13} />
      </span>
    </button>
  {/if}
</div>

<style>
  .inline-edit {
    min-width: 0;
    width: 100%;
  }
  .inline-edit-row {
    display: flex;
    align-items: center;
    gap: 4px;
    width: 100%;
    min-width: 0;
  }
  .inline-edit-input {
    flex: 1 1 auto;
    min-width: 0;
    width: 100%;
    border-radius: 6px;
    border: 1.5px solid var(--accent);
    background: var(--accent-soft);
    color: var(--fg);
    font-family: inherit;
    outline: none;
    line-height: 1.3;
  }
  .inline-edit-input:disabled {
    opacity: 0.6;
  }
  .inline-edit-ctl {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    flex-shrink: 0;
    width: 22px;
    height: 22px;
    border: 1px solid var(--line);
    border-radius: 6px;
    background: var(--pill);
    color: var(--fg-2);
    cursor: pointer;
  }
  .inline-edit-ctl:hover:not(:disabled) {
    background: var(--pill-hover);
    color: var(--fg);
  }
  .inline-edit-ctl.save {
    border-color: var(--accent);
    background: var(--accent);
    color: #fff;
  }
  .inline-edit-ctl.save:hover:not(:disabled) {
    filter: brightness(1.06);
  }
  .inline-edit-ctl:disabled {
    opacity: 0.45;
    cursor: not-allowed;
  }
  .inline-edit-btn {
    display: inline-flex;
    align-items: center;
    gap: 5px;
    max-width: 100%;
    min-width: 0;
    margin-left: -6px;
    border: 0;
    border-radius: 6px;
    background: transparent;
    color: var(--fg);
    font-family: inherit;
    text-align: left;
    cursor: pointer;
    line-height: 1.3;
    transition: background-color 120ms ease;
  }
  .inline-edit-btn:hover:not(:disabled),
  .inline-edit-btn:focus-visible:not(:disabled) {
    background: var(--pill);
    outline: none;
  }
  .inline-edit-btn:focus-visible:not(:disabled) {
    box-shadow: 0 0 0 1.5px var(--accent);
  }
  .inline-edit-btn:disabled {
    cursor: default;
  }
  .inline-edit-cue {
    display: inline-flex;
    align-items: center;
    flex-shrink: 0;
    color: var(--muted);
    opacity: 0.38;
    transition: opacity 120ms ease, color 120ms ease;
  }
  .inline-edit-btn:hover:not(:disabled) .inline-edit-cue,
  .inline-edit-btn:focus-visible:not(:disabled) .inline-edit-cue {
    opacity: 1;
    color: var(--accent);
  }
  .inline-edit-btn:disabled .inline-edit-cue {
    display: none;
  }
</style>
