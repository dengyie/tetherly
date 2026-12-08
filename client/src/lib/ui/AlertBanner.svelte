<script lang="ts">
  // Ported from awesome-ui/vanilla/AlertBanner.js (ledger #62): semantic status/warning
  // banner with icon, optional action button, and optional dismiss action.
  import Icon from "./Icon.svelte";

  export type AlertTone = "info" | "success" | "warning" | "danger";

  let {
    tone = "info" as AlertTone,
    title = "",
    description = "",
    actionText = "",
    secondaryActionText = "",
    dismissible = false,
    onaction,
    onsecondary,
    ondismiss,
  }: {
    tone?: AlertTone;
    title?: string;
    description?: string;
    actionText?: string;
    secondaryActionText?: string;
    dismissible?: boolean;
    onaction?: () => void;
    onsecondary?: () => void;
    ondismiss?: () => void;
  } = $props();

  const META: Record<
    AlertTone,
    { icon: string; wrap: string; iconCls: string; titleCls: string; bodyCls: string; role: "status" | "alert" }
  > = {
    info: {
      icon: "info",
      wrap: "border-[var(--line)] bg-[var(--card)]",
      iconCls: "text-[var(--accent)]",
      titleCls: "text-[var(--fg)]",
      bodyCls: "text-[var(--muted)]",
      role: "status",
    },
    success: {
      icon: "check-circle",
      wrap: "border-emerald-500/30 bg-emerald-500/10",
      iconCls: "text-emerald-500",
      titleCls: "text-[var(--fg)]",
      bodyCls: "text-[var(--fg-2)]",
      role: "status",
    },
    warning: {
      icon: "alert-triangle",
      wrap: "border-amber-500/35 bg-amber-500/10",
      iconCls: "text-amber-500",
      titleCls: "text-[var(--fg)]",
      bodyCls: "text-[var(--fg-2)]",
      role: "alert",
    },
    danger: {
      icon: "circle-x",
      wrap: "border-rose-500/35 bg-rose-500/10",
      iconCls: "text-rose-500",
      titleCls: "text-[var(--fg)]",
      bodyCls: "text-[var(--fg-2)]",
      role: "alert",
    },
  };

  const style = $derived(META[tone] ?? META.info);
</script>

<div role={style.role} class="flex items-start gap-2.5 rounded-xl border px-3.5 py-2.5 {style.wrap}">
  <span class="mt-0.5 shrink-0 {style.iconCls}">
    <Icon name={style.icon} size={16} />
  </span>
  <div class="min-w-0 flex-1">
    <p class="text-[13px] font-semibold leading-snug m-0 {style.titleCls}">{title}</p>
    {#if description}
      <p class="mt-0.5 text-[11.5px] leading-relaxed m-0 {style.bodyCls}">{description}</p>
    {/if}
  </div>
  {#if actionText || secondaryActionText || dismissible}
    <div class="flex shrink-0 items-center gap-1.5">
      {#if secondaryActionText}
        <button
          type="button"
          class="rounded-md bg-[var(--pill)] px-2 py-1 text-[11px] font-medium text-[var(--fg)] transition-colors hover:bg-[var(--pill-hover)] cursor-pointer"
          onclick={() => onsecondary?.()}
        >
          {secondaryActionText}
        </button>
      {/if}
      {#if actionText}
        <button
          type="button"
          class="rounded-md bg-[var(--pill)] px-2 py-1 text-[11px] font-medium text-[var(--fg)] transition-colors hover:bg-[var(--pill-hover)] cursor-pointer"
          onclick={() => onaction?.()}
        >
          {actionText}
        </button>
      {/if}
      {#if dismissible}
        <button
          type="button"
          aria-label="关闭提醒"
          class="rounded p-1 text-[var(--muted)] hover:text-[var(--fg)] cursor-pointer"
          onclick={() => ondismiss?.()}
        >
          <Icon name="x" size={13} />
        </button>
      {/if}
    </div>
  {/if}
</div>
