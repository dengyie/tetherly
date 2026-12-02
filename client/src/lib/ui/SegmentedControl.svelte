<script lang="ts">
  // Ported from awesome-ui/vanilla/SegmentedControl.js (#265):
  // Accessible radiogroup segmented switch with pill sliding thumb or underline indicator.
  import Icon from "./Icon.svelte";

  export type SegmentedOption = {
    value: string;
    label: string;
    icon?: string;
    badge?: string | number;
  };

  let {
    options = [],
    value = $bindable(""),
    variant = "pill",
    size = "md",
    disabled = false,
    fullWidth = false,
    ariaLabel = "选项切换",
    onchange,
  }: {
    options: SegmentedOption[];
    value?: string;
    variant?: "pill" | "underline";
    size?: "sm" | "md";
    disabled?: boolean;
    fullWidth?: boolean;
    ariaLabel?: string;
    onchange?: (value: string) => void;
  } = $props();

  const current = $derived(
    options.some((o) => o.value === value) ? value : (options[0]?.value ?? ""),
  );
  const activeIndex = $derived(
    Math.max(
      0,
      options.findIndex((o) => o.value === current),
    ),
  );

  function select(next: string) {
    if (disabled || next === current) return;
    value = next;
    onchange?.(next);
  }
</script>

<div
  role="radiogroup"
  aria-label={ariaLabel}
  class={variant === "underline"
    ? "inline-flex items-stretch border-b border-[var(--line)]"
    : `relative inline-flex rounded-full bg-[var(--seg-track)] p-0.5 ${fullWidth ? "flex w-full" : ""}`}
  data-testid="segmented-control"
>
  {#if variant === "pill" && options.length > 0}
    <span
      aria-hidden="true"
      class="pointer-events-none absolute inset-y-0.5 rounded-full bg-[var(--seg-thumb)] shadow-[var(--seg-edge)] transition-[left,width] duration-200"
      style="left: calc({(activeIndex / options.length) * 100}% + 2px); width: calc({100 / options.length}% - 4px)"
    ></span>
  {/if}

  {#each options as opt (opt.value)}
    {@const active = opt.value === current}
    <button
      type="button"
      role="radio"
      aria-checked={active ? "true" : "false"}
      data-segment={opt.value}
      {disabled}
      onclick={() => select(opt.value)}
      class={variant === "underline"
        ? `inline-flex items-center gap-1.5 whitespace-nowrap border-b-2 px-3 py-1.5 text-xs font-medium transition-colors cursor-pointer bg-transparent ${
            active
              ? "border-[var(--accent)] text-[var(--fg)]"
              : "border-transparent text-[var(--muted)] hover:text-[var(--fg)]"
          } ${disabled ? "cursor-not-allowed opacity-50" : ""}`
        : `relative z-[1] flex flex-1 items-center justify-center gap-1.5 whitespace-nowrap rounded-full border-0 bg-transparent text-xs font-medium transition-colors cursor-pointer ${
            active ? "text-[var(--fg)]" : "text-[var(--muted)] hover:text-[var(--fg)]"
          } ${size === "sm" ? "h-6 px-2.5 text-[11px]" : "h-7 px-3"} ${disabled ? "cursor-not-allowed opacity-50" : ""}`}
    >
      {#if opt.icon}<Icon name={opt.icon} size={13} />{/if}
      <span>{opt.label}</span>
      {#if opt.badge !== undefined && opt.badge !== null}
        <span class="rounded-full bg-[var(--pill)] px-1.5 py-px font-mono text-[10px] text-[var(--muted)]">{opt.badge}</span>
      {/if}
    </button>
  {/each}
</div>
