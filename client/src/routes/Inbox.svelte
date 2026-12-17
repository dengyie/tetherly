<script lang="ts">
  import type { Inbox } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { bytes, whenSecs } from "../lib/fmt";
  import { withToast } from "../lib/ui/toast";
  import { revealInboxFile } from "../lib/shell/bridge";
  import { isTauri } from "../lib/transport/tauri";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";

  let { data, api }: { data: Inbox | null; api: Api } = $props();

  let query = $state("");
  let sortBy: "newest" | "size" | "name" = $state("newest");
  let busyName: string | null = $state(null);
  let confirmDelete: { name: string } | null = $state(null);
  let confirmClearAll = $state(false);

  const visibleFiles = $derived.by(() => {
    const files = data?.files ?? [];
    const q = query.trim().toLowerCase();
    const filtered = q ? files.filter((f) => f.name.toLowerCase().includes(q)) : [...files];
    filtered.sort((a, b) => {
      if (sortBy === "size") return b.size - a.size;
      if (sortBy === "name") return a.name.localeCompare(b.name);
      return b.modified_at_secs - a.modified_at_secs;
    });
    return filtered;
  });

  async function run(name: string, op: () => Promise<unknown>, ok: string) {
    busyName = name;
    await withToast(op, ok);
    busyName = null;
  }
  const open = (f: { name: string }) => run(f.name, () => api.openInboxFile(f.name), `已打开 ${f.name}`);
  const openDir = () => run("__dir__", () => api.openInboxDir(), "已打开收件箱目录");

  async function downloadInBrowser(name: string) {
    if (isTauri()) {
      await run(name, () => revealInboxFile(name), `已在文件管理器中定位 ${name}`);
      return;
    }
    busyName = name;
    await withToast(async () => {
      const token = typeof sessionStorage !== "undefined" ? sessionStorage.getItem("tetherly_token") : null;
      const headers: Record<string, string> = {};
      if (token) headers.Authorization = `Bearer ${token}`;
      const res = await fetch(api.inboxContentUrl(name), { headers });
      if (!res.ok) throw new Error(`下载失败 (${res.status})`);
      const blob = await res.blob();
      const url = URL.createObjectURL(blob);
      const a = document.createElement("a");
      a.href = url;
      a.download = name;
      document.body.appendChild(a);
      a.click();
      a.remove();
      URL.revokeObjectURL(url);
    }, `已开始下载 ${name}`);
    busyName = null;
  }

  const delConfirmed = async () => {
    if (!confirmDelete) return;
    const f = confirmDelete;
    confirmDelete = null;
    await run(f.name, () => api.deleteInboxFile(f.name), `已删除 ${f.name}`);
  };
  const clearConfirmed = async () => {
    confirmClearAll = false;
    await run("__all__", () => api.clearInbox(), "收件箱已清空");
  };
</script>

<PageHeader subtitle="其他设备发来的文件，支持本机直接打开或浏览器下载">
  <button type="button" class="btn btn-sm" disabled={busyName === "__dir__"} onclick={openDir}><Icon name="folder" size={12} />打开目录</button>
</PageHeader>

<div class="flex flex-wrap items-center gap-2">
  <div class="relative flex items-center flex-1 min-w-[200px]">
    <span class="pointer-events-none absolute left-2.5 text-[var(--muted)] inline-flex"><Icon name="search" size={13} /></span>
    <input class="input w-full pl-7" bind:value={query} placeholder="按文件名搜索…" aria-label="搜索收件箱文件" />
  </div>
  <label class="inline-flex items-center gap-1.5 text-xs text-[var(--muted)]">
    <Icon name="arrows-sort" size={13} />
    <select class="field" bind:value={sortBy} aria-label="收件箱排序">
      <option value="newest">最新优先</option>
      <option value="size">文件最大优先</option>
      <option value="name">文件名排序</option>
    </select>
  </label>
</div>

<div class="list-title">
  已接收文件 <span class="dim font-normal">{visibleFiles.length} / {data?.count ?? 0} · {bytes(data?.total_bytes ?? 0)}</span>
  {#if (data?.count ?? 0) > 0}
    <span class="acts"><button type="button" class="btn btn-sm btn-text" disabled={busyName === "__all__"} onclick={() => (confirmClearAll = true)}><Icon name="trash" size={12} />清空</button></span>
  {/if}
</div>
<div class="list">
  {#if !data || data.files.length === 0}
    <EmptyState icon="inbox" title="收件箱是空的" description="接收到的文件会出现在这里。" />
  {:else if visibleFiles.length === 0}
    <EmptyState compact icon="search" title="没有匹配的文件" description="请更换关键词或清除筛选。" />
  {:else}
    {#each visibleFiles as f (f.name)}
      <div class="row hov flex-wrap">
        <span class="ic lg"><Icon name="file" size={15} /></span>
        <div class="main">
          <div class="name truncate">{f.name}</div>
          <div class="sub">{bytes(f.size)} · {whenSecs(f.modified_at_secs)}</div>
        </div>
        {#if !f.is_safe}
          <span class="badge badge-warn"><Icon name="alert-triangle" size={11} />文件名不安全</span>
        {/if}
        <div class="acts">
          {#if f.is_safe}
            <button type="button" class="btn btn-sm" disabled={busyName === f.name} onclick={() => void downloadInBrowser(f.name)}><Icon name={isTauri() ? "folder" : "download"} size={12} />{isTauri() ? "定位" : "保存"}</button>
            <button type="button" class="btn btn-sm" disabled={busyName === f.name} onclick={() => open(f)}><Icon name="external-link" size={12} />打开</button>
          {/if}
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyName === f.name} onclick={() => (confirmDelete = f)}>删除</button>
        </div>
      </div>
    {/each}
  {/if}
</div>

<ConfirmDialog
  open={!!confirmDelete}
  title="确认删除文件？"
  description={confirmDelete ? `将永久删除收件箱中的 ${confirmDelete.name}。` : ""}
  confirmText="删除"
  tone="danger"
  onconfirm={() => void delConfirmed()}
  oncancel={() => (confirmDelete = null)}
/>

<ConfirmDialog
  bind:open={confirmClearAll}
  title="确认清空收件箱？"
  description="将永久删除收件箱中的全部文件，此操作不可撤销。"
  confirmText="清空收件箱"
  tone="danger"
  onconfirm={() => void clearConfirmed()}
/>
