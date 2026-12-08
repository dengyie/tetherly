<script lang="ts">
  // Ported from awesome-ui/vanilla/ZoomControlBar.js (#125):
  // Stepper (- / pct% preset dropdown / +) + optional Fit button.
  import Icon from "./Icon.svelte";

  let {
    value = $bindable(100),
    min = 50,
    max = 200,
    step = 10,
    presets = [50, 75, 100, 125, 150, 200],
    showFit = true,
    fitActive = false,
    menuDirection = "up",
    onchange,
    onfit,
  }: {
    value?: number;
    min?: number;
    max?: number;
    step?: number;
    presets?: number[];
    showFit?: boolean;
    fitActive?: boolean;
    menuDirection?: "up" | "down";
    onchange?: (value: number) => void;
    onfit?: () => void;
  } = $props();

  let menuOpen = $state(false);
  let rootEl = $state<HTMLDivElement | null>(null);

  $effect(() => {
    if (!menuOpen || typeof window === "undefined") return;
    const onPointerDown = (e: PointerEvent) => {
      const target = e.target as Node | null;
      if (rootEl && target && rootEl.contains(target)) return;
      menuOpen = false;
    };
    const onClick = (e: MouseEvent) => {
      const target = e.target as Node | null;
      if (rootEl && target && rootEl.contains(target)) return;
      menuOpen = false;
    };
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        menuOpen = false;
      }
    };
    window.addEventListener("pointerdown", onPointerDown, true);
    window.addEventListener("click", onClick, true);
    window.addEventListener("keydown", onKeyDown, true);
    return () => {
      window.removeEventListener("pointerdown", onPointerDown, true);
      window.removeEventListener("click", onClick, true);
      window.removeEventListener("keydown", onKeyDown, true);
    };
  });

  function setZoom(next: number) {
    const clamped = Math.min(max, Math.max(min, Math.round(next)));
    value = clamped;
    menuOpen = false;
    onchange?.(clamped);
  }
</script>

<div
  bind:this={rootEl}
  class="relative inline-flex items-center gap-0.5 rounded-lg border border-[var(--line)] bg-[var(--card)] px-1 py-0.5 shadow-xs"
  data-testid="zoom-control-bar"
>
  <button
    type="button"
    class="flex h-6 w-6 items-center justify-center rounded-md text-[var(--muted)] transition-colors hover:bg-[var(--pill)] hover:text-[var(--fg)] disabled:cursor-not-allowed disabled:opacity-40 cursor-pointer border-0 bg-transparent"
    title="缩小画布"
    aria-label="缩小画布"
    disabled={value <= min}
    onclick={() => setZoom(value - step)}
  >
    <Icon name="zoom-out" size={13} />
  </button>

  <div class="relative">
    <button
      type="button"
      class="rounded px-1.5 py-0.5 text-[11px] font-medium text-[var(--fg-2)] tabular-nums hover:bg-[var(--pill)] cursor-pointer border-0 bg-transparent"
      title="选择缩放比例"
      onclick={() => (menuOpen = !menuOpen)}
    >
      {value}%
    </button>
    {#if menuOpen}
      <div
        class="menu absolute right-0 z-30 w-24 {menuDirection === 'down' ? 'top-full mt-1' : 'bottom-full mb-1'}"
        role="menu"
      >
        {#each presets as p (p)}
          <button
            type="button"
            role="menuitem"
            class="menu-item justify-between tabular-nums {p === value ? 'font-semibold text-[var(--accent)]' : ''}"
            onclick={() => setZoom(p)}
          >
            <span>{p}%</span>
            {#if p === value}<Icon name="check" size={11} />{/if}
          </button>
        {/each}
      </div>
    {/if}
  </div>

  <button
    type="button"
    class="flex h-6 w-6 items-center justify-center rounded-md text-[var(--muted)] transition-colors hover:bg-[var(--pill)] hover:text-[var(--fg)] disabled:cursor-not-allowed disabled:opacity-40 cursor-pointer border-0 bg-transparent"
    title="放大画布"
    aria-label="放大画布"
    disabled={value >= max}
    onclick={() => setZoom(value + step)}
  >
    <Icon name="zoom-in" size={13} />
  </button>

  {#if showFit}
    <span class="mx-0.5 h-3.5 w-px bg-[var(--line)]"></span>
    <button
      type="button"
      aria-pressed={fitActive}
      class="flex h-6 items-center gap-1 rounded-md px-1.5 text-[11px] transition-colors cursor-pointer border-0 {fitActive
        ? 'bg-[var(--accent-soft)] font-semibold text-[var(--accent)]'
        : 'bg-transparent text-[var(--muted)] hover:bg-[var(--pill)] hover:text-[var(--fg)]'}"
      title="自适应画布"
      aria-label="自适应画布"
      onclick={() => {
        menuOpen = false;
        setZoom(100);
        onfit?.();
      }}
    >
      <Icon name="maximize" size={12} />
      <span>重置</span>
    </button>
  {/if}
</div>
