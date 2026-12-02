<script lang="ts">
  // Ported from awesome-ui/vanilla/ShortcutsOverlay.js (#40):
  // Searchable modal displaying grouped keyboard shortcuts with <kbd> badges.
  import { tick } from "svelte";
  import Icon from "./Icon.svelte";

  export type ShortcutItem = { label: string; keys: string[]; group?: string };
  export type ShortcutGroup = { id?: string; label: string; items: ShortcutItem[] };

  let {
    open = $bindable(false),
    title = "键盘快捷键",
    placeholder = "搜索快捷键或功能…",
    groups = [],
    onclose,
  }: {
    open?: boolean;
    title?: string;
    placeholder?: string;
    groups: ShortcutGroup[];
    onclose?: () => void;
  } = $props();

  let query = $state("");
  let searchEl: HTMLInputElement | undefined = $state();

  const totalCount = $derived(groups.reduce((acc, g) => acc + g.items.length, 0));
  const filteredGroups = $derived.by(() => {
    const q = query.trim().toLowerCase();
    if (!q) return groups;
    return groups
      .map((g) => ({
        ...g,
        items: g.items.filter(
          (item) =>
            item.label.toLowerCase().includes(q) ||
            item.keys.join(" ").toLowerCase().includes(q),
        ),
      }))
      .filter((g) => g.items.length > 0);
  });

  $effect(() => {
    if (open) {
      query = "";
      void tick().then(() => searchEl?.focus());
    }
  });

  function close() {
    open = false;
    onclose?.();
  }
</script>

<svelte:document
  onkeydown={(e) => {
    if (open && e.key === "Escape") {
      e.preventDefault();
      close();
    }
  }}
/>

{#if open}
  <div
    class="fixed inset-0 z-50 flex items-start justify-center bg-black/40 p-4 pt-[10vh] backdrop-blur-sm"
    role="dialog"
    aria-modal="true"
    aria-label={title}
    data-testid="shortcuts-overlay"
    tabindex="-1"
    onclick={(e) => {
      if (e.target === e.currentTarget) close();
    }}
    onkeydown={(e) => {
      if (e.key === "Escape") close();
    }}
  >
    <div class="flex max-h-[75vh] w-full max-w-2xl flex-col overflow-hidden rounded-2xl border border-[var(--line)] bg-[var(--card)] text-[var(--fg)] shadow-2xl">
      <div class="flex items-center gap-2.5 border-b border-[var(--line-2)] px-4 py-3">
        <span class="shrink-0 text-[var(--muted)]"><Icon name="keyboard" size={16} /></span>
        <h2 class="m-0 text-sm font-semibold">{title}</h2>
        <span class="font-mono text-[11px] text-[var(--muted)]">{totalCount}</span>
        <button
          type="button"
          class="ml-auto rounded-md border-0 bg-transparent p-1 text-[var(--muted)] hover:bg-[var(--pill)] hover:text-[var(--fg)] cursor-pointer"
          aria-label="关闭快捷键面板"
          onclick={close}
        >
          <Icon name="x" size={14} />
        </button>
      </div>

      <div class="border-b border-[var(--line-2)] px-4 py-2.5">
        <div class="flex items-center gap-2 rounded-lg border border-[var(--line)] bg-[var(--card-2)] px-2.5 py-1.5">
          <Icon name="search" size={13} class="text-[var(--muted)]" />
          <input
            bind:this={searchEl}
            bind:value={query}
            type="text"
            class="w-full border-none bg-transparent text-xs text-[var(--fg)] placeholder:text-[var(--muted)] focus:outline-none"
            {placeholder}
          />
        </div>
      </div>

      <div class="flex-1 overflow-y-auto p-4">
        {#if filteredGroups.length === 0}
          <div class="py-8 text-center text-xs text-[var(--muted)]">没有匹配的快捷键</div>
        {:else}
          <div class="grid gap-x-8 gap-y-5 sm:grid-cols-2">
            {#each filteredGroups as g (g.id ?? g.label)}
              <section>
                <h3 class="mb-2 mt-0 text-[10px] font-semibold uppercase tracking-wider text-[var(--muted)]">{g.label}</h3>
                <ul class="m-0 list-none space-y-1.5 p-0">
                  {#each g.items as item (item.label)}
                    <li class="flex items-center gap-2 text-xs">
                      <span class="min-w-0 flex-1 truncate text-[var(--fg-2)]">{item.label}</span>
                      <span class="flex shrink-0 items-center gap-1">
                        {#each item.keys as k}
                          <kbd class="kbd">{k}</kbd>
                        {/each}
                      </span>
                    </li>
                  {/each}
                </ul>
              </section>
            {/each}
          </div>
        {/if}
      </div>

      <div class="flex items-center justify-end gap-2 border-t border-[var(--line-2)] bg-[var(--card-2)] px-4 py-2 text-[10.5px] text-[var(--muted)]">
        <kbd class="kbd">esc</kbd>
        <span>关闭</span>
      </div>
    </div>
  </div>
{/if}
