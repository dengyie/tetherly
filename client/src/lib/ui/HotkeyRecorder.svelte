<script lang="ts">
  // 已查 awesome-ui v3.19.0 registry 无对应快捷键录制器组件，复用 Icon 与 .kbd 令牌自建。
  import { onDestroy, tick } from "svelte";
  import type { Api } from "../api/client";
  import Icon from "./Icon.svelte";
  import { chordFromKeyboardEvent, formatChordForDisplay } from "./hotkeys";

  let {
    value = null,
    api = null,
    platform = null,
    disabled = false,
    busy = false,
    ariaLabel = "快捷键录制",
    onchange,
  }: {
    value?: string | null;
    api?: Api | null;
    platform?: string | null;
    disabled?: boolean;
    busy?: boolean;
    ariaLabel?: string;
    onchange?: (chord: string) => void | Promise<void>;
  } = $props();

  let recording = $state(false);
  let errorHint = $state<string | null>(null);
  let captureEl: HTMLButtonElement | undefined = $state();

  const tokens = $derived(formatChordForDisplay(value, platform));

  function resumeGlobalHotkeys() {
    if (api) {
      void api.suspendHotkeys(0).catch(() => {});
    }
  }

  async function startRecording() {
    if (disabled || busy) return;
    errorHint = null;
    recording = true;
    if (api) {
      void api.suspendHotkeys(15_000).catch(() => {});
    }
    await tick();
    captureEl?.focus();
  }

  function stopRecording() {
    if (!recording) return;
    recording = false;
    resumeGlobalHotkeys();
  }

  function onCaptureKeyDown(e: KeyboardEvent) {
    if (!recording) return;
    const res = chordFromKeyboardEvent(e);
    if (!res.ok) {
      if (res.kind === "ignore") return;
      e.preventDefault();
      e.stopPropagation();
      if (res.kind === "cancel") {
        errorHint = null;
        stopRecording();
        return;
      }
      errorHint = res.message ?? "无效组合键";
      return;
    }
    e.preventDefault();
    e.stopPropagation();
    errorHint = null;
    stopRecording();
    void onchange?.(res.chord);
  }

  function clearBinding() {
    if (disabled || busy) return;
    errorHint = null;
    stopRecording();
    void onchange?.("");
  }

  onDestroy(() => {
    if (recording) {
      resumeGlobalHotkeys();
    }
  });
</script>

<div class="inline-flex flex-col items-end gap-1" data-key-capture="1">
  <div class="inline-flex items-center gap-1.5">
    {#if recording}
      <button
        bind:this={captureEl}
        type="button"
        data-key-capture="1"
        data-testid="hotkey-capture"
        aria-label={`${ariaLabel} 录制中`}
        onkeydown={onCaptureKeyDown}
        onblur={stopRecording}
        class="inline-flex h-7 items-center gap-1.5 rounded-lg border border-[var(--accent)] bg-[color-mix(in_srgb,var(--accent)_10%,transparent)] px-2.5 text-[11px] font-medium text-[var(--fg)] outline-none cursor-pointer"
      >
        <Icon name="keyboard" size={12} />
        <span>请按下组合键（Esc 取消）</span>
      </button>
    {:else}
      <button
        type="button"
        data-testid="hotkey-record-btn"
        aria-label={ariaLabel}
        aria-busy={busy}
        {disabled}
        onclick={() => void startRecording()}
        class="inline-flex h-7 items-center gap-1.5 rounded-lg border border-[var(--line)] bg-[var(--card-2)] px-2.5 text-[11px] text-[var(--fg-2)] hover:border-[var(--accent)] hover:text-[var(--fg)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
      >
        {#if tokens.length > 0}
          <span class="inline-flex items-center gap-1">
            {#each tokens as tok, i (i)}
              <kbd class="kbd">{tok}</kbd>
            {/each}
          </span>
        {:else}
          <span class="text-[var(--muted)]">未设置 · 点击录制</span>
        {/if}
      </button>
      {#if value}
        <button
          type="button"
          data-testid="hotkey-clear-btn"
          aria-label={`清除 ${ariaLabel}`}
          title="清除快捷键"
          disabled={disabled || busy}
          onclick={clearBinding}
          class="inline-flex h-7 w-7 items-center justify-center rounded-lg border border-[var(--line)] bg-transparent text-[var(--muted)] hover:border-[var(--err)] hover:text-[var(--err)] cursor-pointer disabled:cursor-not-allowed disabled:opacity-50"
        >
          <Icon name="x" size={12} />
        </button>
      {/if}
    {/if}
  </div>
  {#if errorHint}
    <span class="text-[10.5px] text-[var(--err)]" role="alert">{errorHint}</span>
  {/if}
</div>
