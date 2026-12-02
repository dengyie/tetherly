<script lang="ts">
  // Ported from awesome-ui/vanilla/FileDropzone.js (#41):
  // Drag-and-drop or browse file selector with accept/maxSizeMb checks and file list.
  import Icon from "./Icon.svelte";
  import { bytes } from "../fmt";

  export type DropFileItem = { name: string; size: number; type?: string };

  let {
    accept = "",
    multiple = true,
    maxSizeMb = 0,
    hint = "",
    disabled = false,
    files = [],
    title = "",
    onfiles,
    onreject,
    onremove,
  }: {
    accept?: string;
    multiple?: boolean;
    maxSizeMb?: number;
    hint?: string;
    disabled?: boolean;
    files?: DropFileItem[];
    title?: string;
    onfiles?: (accepted: File[]) => void;
    onreject?: (rejected: Array<{ name: string; reason: "type" | "size" }>) => void;
    onremove?: (item: { file: DropFileItem; index: number }) => void;
  } = $props();

  let dragging = $state(false);
  let error = $state<string | null>(null);
  let inputEl: HTMLInputElement | undefined = $state();

  function matchesAccept(file: File): boolean {
    if (!accept) return true;
    return accept
      .split(",")
      .map((t) => t.trim().toLowerCase())
      .filter(Boolean)
      .some((tok) => {
        if (tok.startsWith(".")) return file.name.toLowerCase().endsWith(tok);
        if (tok.endsWith("/*")) return Boolean(file.type && file.type.toLowerCase().startsWith(tok.slice(0, -1)));
        return Boolean(file.type && file.type.toLowerCase() === tok);
      });
  }

  function fileIcon(file: DropFileItem): string {
    if (file.type && file.type.startsWith("image/")) return "image";
    if (/\.(ts|tsx|js|jsx|py|go|rs|json|css|html|svelte|md|toml)$/i.test(file.name)) return "code";
    return "paperclip";
  }

  function handleIncoming(list: FileList | null | undefined) {
    const incoming = Array.from(list ?? []);
    if (incoming.length === 0 || disabled) return;
    const rejected: Array<{ name: string; reason: "type" | "size" }> = [];
    const accepted = incoming.filter((f) => {
      if (!matchesAccept(f)) {
        rejected.push({ name: f.name, reason: "type" });
        return false;
      }
      if (maxSizeMb > 0 && f.size > maxSizeMb * 1024 * 1024) {
        rejected.push({ name: f.name, reason: "size" });
        return false;
      }
      return true;
    });
    if (rejected.length > 0) {
      error =
        rejected[0].reason === "size"
          ? `${rejected[0].name} 超过 ${maxSizeMb} MB 大小限制`
          : `${rejected[0].name} 不是允许的文件类型`;
      onreject?.(rejected);
    } else {
      error = null;
    }
    if (accepted.length > 0) {
      onfiles?.(multiple ? accepted : accepted.slice(0, 1));
    }
  }

  const hintText = $derived(
    hint ||
      [accept ? `支持 ${accept}` : null, maxSizeMb > 0 ? `单文件上限 ${maxSizeMb} MB` : null]
        .filter(Boolean)
        .join(" · ") ||
      "支持任意文件类型",
  );
</script>

<div class="block" data-testid="file-dropzone">
  <div
    class="flex cursor-pointer flex-col items-center justify-center gap-1.5 rounded-xl border-2 border-dashed px-4 py-5 text-center transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] {dragging
      ? 'border-[var(--accent)] bg-[var(--accent-soft)]'
      : 'border-[var(--line)] hover:border-[var(--muted)]'} {disabled ? 'cursor-not-allowed opacity-60' : ''}"
    role="button"
    tabindex={disabled ? -1 : 0}
    aria-label={title || hintText}
    aria-disabled={disabled ? "true" : undefined}
    onclick={() => !disabled && inputEl?.click()}
    onkeydown={(e) => {
      if ((e.key === "Enter" || e.key === " ") && !disabled) {
        e.preventDefault();
        inputEl?.click();
      }
    }}
    ondragover={(e) => {
      e.preventDefault();
      if (!disabled) dragging = true;
    }}
    ondragleave={() => (dragging = false)}
    ondrop={(e) => {
      e.preventDefault();
      dragging = false;
      handleIncoming(e.dataTransfer?.files);
    }}
  >
    <span class="flex h-8 w-8 items-center justify-center rounded-full bg-[var(--pill)] text-[var(--muted)]">
      <Icon name="upload" size={16} />
    </span>
    <p class="m-0 text-xs font-medium text-[var(--fg)]">
      {title || `拖拽${multiple ? "多个文件" : "文件"}到此处，或`}<span class="text-[var(--accent)]">点击选择文件</span>
    </p>
    <p class="m-0 text-[11px] text-[var(--muted)]">{hintText}</p>
    <input
      bind:this={inputEl}
      type="file"
      class="hidden"
      accept={accept || undefined}
      {multiple}
      {disabled}
      onchange={(e) => {
        const target = e.currentTarget as HTMLInputElement;
        handleIncoming(target.files);
        target.value = "";
      }}
    />
  </div>

  {#if error}
    <p role="alert" class="mt-2 flex items-center gap-1.5 text-[11px] text-[var(--err)]">
      <Icon name="alert-triangle" size={12} />
      <span>{error}</span>
    </p>
  {/if}

  {#if files.length > 0}
    <ul class="mt-2.5 space-y-1.5 list-none p-0">
      {#each files as f, index (`${f.name}-${index}`)}
        <li class="flex items-center gap-2 rounded-lg border border-[var(--line-2)] bg-[var(--card)] px-2.5 py-1.5">
          <span class="shrink-0 text-[var(--muted)]"><Icon name={fileIcon(f)} size={14} /></span>
          <span class="min-w-0 flex-1">
            <span class="block truncate text-[11.5px] font-medium text-[var(--fg)]">{f.name}</span>
            <span class="block text-[10px] tabular-nums text-[var(--muted)]">{bytes(f.size)}</span>
          </span>
          {#if onremove}
            <button
              type="button"
              class="shrink-0 rounded-md p-1 text-[var(--muted)] hover:bg-[var(--pill)] hover:text-[var(--fg)] cursor-pointer border-0 bg-transparent"
              aria-label={`移除 ${f.name}`}
              onclick={(e) => {
                e.stopPropagation();
                onremove({ file: f, index });
              }}
            >
              <Icon name="x" size={12} />
            </button>
          {/if}
        </li>
      {/each}
    </ul>
  {/if}
</div>
