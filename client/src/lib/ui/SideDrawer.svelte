<script lang="ts">
  // Ported from awesome-ui/vanilla/SideDrawer.js (ledger #46): slide-over panel with
  // header, scrollable body snippet, optional sticky footer, backdrop and Esc close.
  import type { Snippet } from "svelte";
  import Icon from "./Icon.svelte";

  export type DrawerSide = "left" | "right";
  export type DrawerSize = "sm" | "md" | "lg";

  let {
    open = $bindable(false),
    title = "",
    description = "",
    side = "right" as DrawerSide,
    size = "md" as DrawerSize,
    onclose,
    children,
    footer,
  }: {
    open?: boolean;
    title?: string;
    description?: string;
    side?: DrawerSide;
    size?: DrawerSize;
    onclose?: () => void;
    children?: Snippet;
    footer?: Snippet;
  } = $props();

  const widthClass = $derived(size === "sm" ? "max-w-xs" : size === "lg" ? "max-w-xl" : "max-w-md");

  function close() {
    open = false;
    onclose?.();
  }

  function onKey(e: KeyboardEvent) {
    if (open && e.key === "Escape") {
      e.preventDefault();
      close();
    }
  }
</script>

<svelte:document onkeydown={onKey} />

{#if open}
  <div class="fixed inset-0 z-50 flex">
    <div
      class="absolute inset-0 bg-black/40 backdrop-blur-[1px]"
      aria-hidden="true"
      onclick={close}
    ></div>
    <div
      role="dialog"
      aria-modal="true"
      aria-label={title || "详情"}
      class="relative z-10 flex h-full w-full flex-col border-[var(--line)] bg-[var(--card)] text-[var(--fg)] shadow-2xl {widthClass} {side === 'right'
        ? 'ml-auto border-l'
        : 'mr-auto border-r'}"
    >
      <header class="flex items-start gap-2 border-b border-[var(--line-2)] px-4 py-3">
        <div class="min-w-0 flex-1">
          <h2 class="truncate text-sm font-semibold text-[var(--fg)]">{title}</h2>
          {#if description}
            <p class="mt-0.5 text-[11px] leading-snug text-[var(--muted)]">{description}</p>
          {/if}
        </div>
        <button
          type="button"
          class="shrink-0 rounded-md p-1 text-[var(--muted)] transition-colors hover:bg-[var(--pill)] hover:text-[var(--fg)] cursor-pointer"
          aria-label="关闭抽屉"
          onclick={close}
        >
          <Icon name="x" size={14} />
        </button>
      </header>
      <div class="flex-1 overflow-y-auto px-4 py-3 text-xs leading-relaxed text-[var(--fg-2)]">
        {#if children}
          {@render children()}
        {/if}
      </div>
      {#if footer}
        <footer class="border-t border-[var(--line-2)] px-4 py-3">
          {@render footer()}
        </footer>
      {/if}
    </div>
  </div>
{/if}
