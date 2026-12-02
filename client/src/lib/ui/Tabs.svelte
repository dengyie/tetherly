<script lang="ts">
  // Ported from awesome-ui/vanilla/Tabs.js (ledger #55): accessible keyboard-navigable
  // tab bar supporting pills or underline variant, optional icons and numeric badges.
  import Icon from "./Icon.svelte";

  export type TabItem = {
    id: string;
    label: string;
    icon?: string;
    badge?: string | number;
    disabled?: boolean;
  };

  let {
    tabs = [],
    activeId = $bindable(""),
    variant = "pills" as "pills" | "underline",
    ariaLabel = "标签页",
    onchange,
  }: {
    tabs?: TabItem[];
    activeId?: string;
    variant?: "pills" | "underline";
    ariaLabel?: string;
    onchange?: (id: string) => void;
  } = $props();

  const current = $derived(activeId || tabs[0]?.id || "");

  function select(tab: TabItem) {
    if (tab.disabled) return;
    activeId = tab.id;
    onchange?.(tab.id);
  }

  function onKey(e: KeyboardEvent, index: number) {
    if (!["ArrowRight", "ArrowLeft", "Home", "End"].includes(e.key)) return;
    e.preventDefault();
    const enabled = tabs.map((tab, i) => ({ tab, i })).filter((x) => !x.tab.disabled);
    if (enabled.length === 0) return;
    const pos = enabled.findIndex((x) => x.i === index);
    let next = pos;
    if (e.key === "ArrowRight") next = (pos + 1) % enabled.length;
    if (e.key === "ArrowLeft") next = (pos - 1 + enabled.length) % enabled.length;
    if (e.key === "Home") next = 0;
    if (e.key === "End") next = enabled.length - 1;
    const target = enabled[next];
    if (target) select(target.tab);
  }
</script>

<div
  role="tablist"
  aria-label={ariaLabel}
  class={variant === "pills"
    ? "inline-flex items-center gap-1 rounded-lg bg-[var(--seg-track)] p-0.5 flex-wrap"
    : "flex items-center gap-1 overflow-x-auto border-b border-[var(--line)]"}
>
  {#each tabs as tab, idx (tab.id)}
    {@const active = tab.id === current}
    <button
      type="button"
      role="tab"
      id={`tab-${tab.id}`}
      data-tab-id={tab.id}
      aria-selected={active}
      tabindex={active ? 0 : -1}
      disabled={tab.disabled}
      onclick={() => select(tab)}
      onkeydown={(e) => onKey(e, idx)}
      class="inline-flex items-center gap-1.5 text-xs font-medium transition-colors disabled:cursor-not-allowed disabled:opacity-40 cursor-pointer {variant ===
      'pills'
        ? active
          ? 'rounded-md px-3 py-1.5 bg-[var(--seg-thumb)] text-[var(--fg)] shadow-[var(--seg-edge)]'
          : 'rounded-md px-3 py-1.5 text-[var(--muted)] hover:text-[var(--fg)]'
        : active
          ? '-mb-px border-b-2 border-[var(--accent)] px-3 py-2 text-[var(--accent)]'
          : '-mb-px border-b-2 border-transparent px-3 py-2 text-[var(--muted)] hover:text-[var(--fg)]'}"
    >
      {#if tab.icon}
        <Icon name={tab.icon} size={13} />
      {/if}
      <span>{tab.label}</span>
      {#if tab.badge !== undefined && tab.badge !== ""}
        <span class="rounded-full bg-[var(--pill)] px-1.5 text-[10px] tabular-nums text-[var(--muted)]">
          {tab.badge}
        </span>
      {/if}
    </button>
  {/each}
</div>
