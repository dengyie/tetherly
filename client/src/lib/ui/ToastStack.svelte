<script lang="ts">
  // Ported from awesome-ui/vanilla/ToastStack.js (#21): fixed bottom-right, w-80,
  // bottom countdown progress bar with pause-on-hover.
  import Icon from "./Icon.svelte";
  import { dismissToast, pauseToast, resumeToast, toasts, type ToastType } from "./toast";

  const META: Record<ToastType, { icon: string; color: string; bar: string }> = {
    success: { icon: "check-circle", color: "text-emerald-500", bar: "bg-emerald-500" },
    error: { icon: "circle-x", color: "text-rose-500", bar: "bg-rose-500" },
    warning: { icon: "alert-triangle", color: "text-amber-500", bar: "bg-amber-500" },
    info: { icon: "sparkles", color: "text-sky-500", bar: "bg-sky-500" },
  };
</script>

{#if $toasts.length > 0}
  <div class="fixed bottom-4 right-4 z-50 flex flex-col gap-2 w-80 max-w-[calc(100vw-2rem)]" aria-live="polite" data-testid="toast-stack">
    {#each $toasts as t (t.id)}
      <div
        class="relative overflow-hidden flex items-center gap-2.5 px-3.5 py-2.5 rounded-xl border border-[var(--line)] bg-[var(--card)] shadow-lg text-sm text-[var(--fg)]"
        role="alert"
        data-type={t.type}
        onmouseenter={() => pauseToast(t.id)}
        onmouseleave={() => resumeToast(t.id)}
      >
        <Icon name={META[t.type].icon} size={16} class={META[t.type].color} />
        <span class="flex-1 min-w-0 break-words">{t.message}</span>
        <button
          type="button"
          class="text-zinc-400 hover:text-zinc-600 dark:hover:text-zinc-200 transition-colors shrink-0 cursor-pointer border-0 bg-transparent p-0"
          aria-label="关闭提示"
          onclick={() => dismissToast(t.id)}
        >
          <Icon name="x" size={14} />
        </button>
        {#if t.duration > 0}
          <span
            aria-hidden="true"
            class="toast-bar absolute bottom-0 left-0 h-0.5 w-full origin-left {META[t.type].bar}"
            style="animation: toast-shrink {t.duration}ms linear forwards; animation-play-state: {t.paused ? 'paused' : 'running'};"
          ></span>
        {/if}
      </div>
    {/each}
  </div>
{/if}

<style>
  @keyframes toast-shrink {
    from {
      transform: scaleX(1);
    }
    to {
      transform: scaleX(0);
    }
  }
</style>
