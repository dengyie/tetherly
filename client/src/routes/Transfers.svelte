<script lang="ts">
  import type { AutoAcceptPolicyDto, Device, FileOffers, Outbox, Shelf, ShelfItem, Transfers } from "../lib/api/gen/api";
  import type { Api } from "../lib/api/client";
  import { bytes, whenMs } from "../lib/fmt";
  import { pushToast, withAdminToast, withToast } from "../lib/ui/toast";
  import { listenFileDrops, type DropPosition } from "../lib/shelf";
  import { pickSendFiles, stageSendFiles, unstageSendFiles } from "../lib/shell/bridge";
  import { MAX_INLINE_TRANSFER_MB, uploadInlineClientFiles } from "../lib/transfers";
  import { isTauri } from "../lib/transport/tauri";
  import ConfirmDialog from "../lib/ui/ConfirmDialog.svelte";
  import FileDropzone from "../lib/ui/FileDropzone.svelte";
  import Icon from "../lib/ui/Icon.svelte";
  import PageHeader from "../lib/ui/PageHeader.svelte";
  import EmptyState from "../lib/ui/EmptyState.svelte";
  import ProgressBar from "../lib/ui/ProgressBar.svelte";
  import Switch from "../lib/ui/Switch.svelte";

  let {
    data,
    devices = [],
    api,
    shelfTick = 0,
    domainTick = 0,
    onOffersChanged,
  }: {
    data: Transfers | null;
    devices?: Device[];
    api: Api;
    shelfTick?: number;
    domainTick?: number;
    onOffersChanged?: () => void;
  } = $props();

  const onlinePeers = $derived(devices.filter((d) => d.trusted && !d.blocked && d.online));
  let shelf: Shelf | null = $state(null);
  let offers = $state<FileOffers | null>(null);
  let outbox = $state<Outbox | null>(null);
  let autoAccept = $state<AutoAcceptPolicyDto | null>(null);
  let dropOver = $state(false);
  let directDropOver = $state(false);
  let directSendZoneEl = $state<HTMLDivElement | null>(null);
  let confirmClearOpen = $state(false);

  // Direct send form state
  let sendPeer = $state("");
  let sendPath = $state("");
  let sending = $state(false);

  $effect(() => {
    if (sendPeer && !onlinePeers.some((d) => d.id === sendPeer)) {
      sendPeer = onlinePeers[0]?.id ?? "";
    } else if (!sendPeer && onlinePeers.length > 0) {
      sendPeer = onlinePeers[0].id;
    }
  });

  let disposed = false;
  let loading = false;
  let queued = false;
  let dirtyWhileHidden = false;
  let debounceTimer: ReturnType<typeof setTimeout> | null = null;

  async function loadAll() {
    if (disposed) return;
    if (loading) {
      queued = true;
      return;
    }
    loading = true;
    try {
      const [sh, of, ob, aa] = await Promise.all([
        api.shelf().catch(() => null),
        api.offers().catch(() => null),
        api.outbox().catch(() => null),
        api.autoAcceptPolicy().catch(() => null),
      ]);
      if (disposed) return;
      if (sh && Array.isArray(sh.mine)) shelf = sh;
      if (of && Array.isArray(of.offers)) offers = of;
      if (ob && Array.isArray(ob.entries)) outbox = ob;
      if (aa && typeof aa.enabled === "boolean") autoAccept = aa;
    } finally {
      loading = false;
      if (!disposed && queued) {
        queued = false;
        scheduleLoad();
      }
    }
  }

  function scheduleLoad() {
    if (disposed) return;
    if (typeof document !== "undefined" && document.hidden) {
      dirtyWhileHidden = true;
      return;
    }
    if (debounceTimer) clearTimeout(debounceTimer);
    debounceTimer = setTimeout(() => {
      debounceTimer = null;
      if (!disposed) void loadAll();
    }, 250);
  }

  $effect(() => {
    void shelfTick;
    void domainTick;
    scheduleLoad();
  });

  $effect(() => {
    const onVis = () => {
      if (typeof document !== "undefined" && !document.hidden && dirtyWhileHidden) {
        dirtyWhileHidden = false;
        scheduleLoad();
      }
    };
    if (typeof document !== "undefined") {
      document.addEventListener("visibilitychange", onVis);
    }
    return () => {
      disposed = true;
      queued = false;
      if (typeof document !== "undefined") {
        document.removeEventListener("visibilitychange", onVis);
      }
      if (debounceTimer) {
        clearTimeout(debounceTimer);
        debounceTimer = null;
      }
    };
  });

  async function addPaths(paths: string[]) {
    try {
      const r = await api.addShelf(paths);
      if (disposed) return;
      if (r.added.length > 0) pushToast(`已加入共享架 ${r.added.length} 个文件`, "success");
      for (const e of r.errors.slice(0, 3)) pushToast(e, "error", 6000);
      await loadAll();
    } catch (e) {
      if (!disposed) pushToast(e instanceof Error ? e.message : String(e), "error");
    }
  }
  function isPointInDirectSendZone(pos: DropPosition | null): boolean {
    if (!pos || !directSendZoneEl) return false;
    const rect = directSendZoneEl.getBoundingClientRect();
    return (
      rect.width > 0 &&
      rect.height > 0 &&
      pos.x >= rect.left &&
      pos.x <= rect.right &&
      pos.y >= rect.top &&
      pos.y <= rect.bottom
    );
  }

  async function sendNativePaths(paths: string[]): Promise<boolean> {
    if (disposed || paths.length === 0 || sending) return false;
    sending = true;
    try {
      const staged = await stageSendFiles(paths);
      if (disposed) {
        void unstageSendFiles(staged.map((item) => item.staged_rel));
        return false;
      }
      let okCount = 0;
      const errors: string[] = [];
      for (const item of staged) {
        try {
          await api.sendClientFile({
            name: item.name,
            staged_rel: item.staged_rel,
            peer: sendPeer || undefined,
          });
          okCount += 1;
        } catch (err) {
          errors.push(`${item.name}: ${err instanceof Error ? err.message : String(err)}`);
        }
      }
      if (!disposed) {
        if (okCount > 0) {
          pushToast(`已直接发送 ${okCount} 个文件`, "success");
        }
        for (const msg of errors.slice(0, 3)) {
          pushToast(msg, "error", 6000);
        }
        await loadAll();
      }
      return okCount > 0 && errors.length === 0;
    } catch (e) {
      if (!disposed) {
        const raw = e instanceof Error ? e.message : String(e);
        const msg = /not authorized by native drop|allowlist/i.test(raw)
          ? "出于安全策略限制，桌面端请点击「选择文件…」或直接将文件拖入此区域授权后再发送。"
          : raw;
        pushToast(msg, "error", 5500);
      }
      return false;
    } finally {
      sending = false;
    }
  }

  async function pickAndSendLocalFiles() {
    if (disposed || sending || !isTauri()) return;
    try {
      const paths = await pickSendFiles();
      if (disposed || paths.length === 0) return;
      await sendNativePaths(paths);
    } catch (e) {
      if (!disposed) pushToast(e instanceof Error ? e.message : String(e), "error", 5000);
    }
  }

  $effect(() =>
    listenFileDrops(
      (p, pos) => {
        if (isPointInDirectSendZone(pos)) {
          void sendNativePaths(p);
        } else {
          void addPaths(p);
        }
      },
      (over, pos) => {
        if (!over) {
          directDropOver = false;
          dropOver = false;
        } else if (isPointInDirectSendZone(pos)) {
          directDropOver = true;
          dropOver = false;
        } else {
          directDropOver = false;
          dropOver = true;
        }
      },
    ),
  );

  async function submitDirectSend() {
    const path = sendPath.trim();
    if (disposed || !path || sending) return;
    if (isTauri()) {
      const sent = await sendNativePaths([path]);
      if (!disposed && sent) {
        sendPath = "";
      }
      return;
    }
    sending = true;
    try {
      await withAdminToast(
        async () => {
          await api.sendFile({ path, peer: sendPeer || undefined });
          if (disposed) return;
          sendPath = "";
          await loadAll();
        },
        "已发起文件发送",
        "直接发送本机路径文件",
      );
    } finally {
      sending = false;
    }
  }

  async function sendClientFiles(files: File[]) {
    if (disposed || files.length === 0 || sending) return;
    sending = true;
    try {
      const res = await uploadInlineClientFiles(api, files, sendPeer || undefined);
      if (disposed) return;
      for (const file of res.oversized) {
        pushToast(`${file.name} 超过 ${MAX_INLINE_TRANSFER_MB} MiB 浏览器直传限制，请填写本地路径或拖入共享架`, "warning", 5000);
      }
      for (const name of res.sent) {
        pushToast(`已发送 ${name}`, "success");
      }
      for (const item of res.failed) {
        pushToast(`${item.file.name} 发送失败：${item.error}`, "error", 6000);
      }
    } finally {
      sending = false;
      if (!disposed) {
        await loadAll();
      }
    }
  }

  async function batchOffers(accept: boolean) {
    const list = offers?.offers ?? [];
    if (list.length === 0) return;
    await run(accept ? "__batch_acc__" : "__batch_rej__", async () => {
      if (accept) await api.acceptOffer({ all: true });
      else await api.rejectOffer({ all: true });
      await loadAll();
      onOffersChanged?.();
    }, accept ? `已接收 ${list.length} 个传入文件` : `已拒绝 ${list.length} 个传入文件`);
  }

  function peerDisplay(id: string): string {
    const d = devices.find((x) => x.id === id);
    return d?.alias || d?.name || id;
  }

  function formatEta(t: { transferred: number; total: number; speed_bps: number; phase: string }): string {
    if (t.phase !== "transferring" || t.speed_bps <= 0 || t.total <= t.transferred) return "";
    const secs = Math.max(1, Math.ceil((t.total - t.transferred) / t.speed_bps));
    if (secs < 60) return ` · 约 ${secs}s`;
    const mins = Math.floor(secs / 60);
    return ` · 约 ${mins}m${secs % 60}s`;
  }

  const unshare = (it: ShelfItem) =>
    run(`mine:${it.id}`, async () => {
      await api.removeShelf(it.id);
      await loadAll();
    }, `已移出共享 ${it.name}`);

  const fetchItem = (owner: string, it: ShelfItem) =>
    run(`${owner}:${it.id}`, () => api.fetchShelf(owner, it.id), `已请求下载 ${it.name}，完成后在收件箱查看`);

  const acceptOffer = (id: string, filename: string) =>
    run(`acc:${id}`, async () => {
      await api.acceptOffer({ id });
      await loadAll();
      onOffersChanged?.();
    }, `已接收 ${filename}`);

  const rejectOffer = (id: string, filename: string) =>
    run(`rej:${id}`, async () => {
      await api.rejectOffer({ id });
      await loadAll();
      onOffersChanged?.();
    }, `已拒绝 ${filename}`);

  const resendOutbox = (id: string, filename: string) =>
    run(`resend:${id}`, async () => {
      await api.resendOutbox(id);
      await loadAll();
    }, `已重新发送 ${filename}`);

  const toggleAutoAccept = (enabled: boolean) =>
    run("aa", async () => {
      autoAccept = await api.patchAutoAcceptPolicy({ enabled });
    }, enabled ? "已开启自动接收文件" : "已关闭自动接收文件");

  const phaseLabel: Record<string, string> = {
    transferring: "传输中",
    verifying: "校验中",
    completed: "已完成",
    failed: "失败",
  };
  const phaseBadge: Record<string, string> = { failed: "badge-err", completed: "badge-ok", transferring: "badge-accent", verifying: "badge-warn" };
  const dirLabel: Record<string, string> = { inbound: "接收", outbound: "发送" };
  function pctNum(t: { total: number; transferred: number }): number | null {
    if (t.total === 0) return null;
    return Math.min(100, Math.round((t.transferred / t.total) * 100));
  }
  const isActive = (p: string) => p === "transferring" || p === "verifying";
  const barStatus = (p: string) => (p === "failed" ? "error" : p === "completed" ? "done" : "streaming");

  let busyId: string | null = $state(null);
  async function run(id: string, op: () => Promise<unknown>, ok: string) {
    busyId = id;
    await withToast(op, ok);
    busyId = null;
  }
  const cancel = (t: { transfer_id: string; filename: string }) =>
    run(t.transfer_id, () => api.cancelTransfer(t.transfer_id), `已取消 ${t.filename}`);
  const clearConfirmed = async () => {
    confirmClearOpen = false;
    await run("__all__", () => api.clearTransfers(), "已清空历史记录");
  };
</script>

<PageHeader subtitle="设备间点对点发送、接收报价确认、共享架与传输队列">
  {#if autoAccept}
    <div class="flex items-center gap-2 text-xs text-[var(--muted)]">
      <span>自动接收</span>
      <Switch checked={autoAccept.enabled} label="自动接收传入文件" onchange={(v) => void toggleAutoAccept(v)} />
    </div>
  {/if}
</PageHeader>

{#if data}
  <div class="grid grid-cols-2 gap-3 sm:grid-cols-4">
    <div class="list row stat"><span class="k">活跃</span><span class="v">{data.active_count}</span></div>
    <div class="list row stat"><span class="k">历史</span><span class="v">{data.terminal_count}</span></div>
    <div class="list row stat"><span class="k">已发送</span><span class="v" style="font-size: 16px">{bytes(data.stats.bytes_sent)}</span></div>
    <div class="list row stat"><span class="k">已接收</span><span class="v" style="font-size: 16px">{bytes(data.stats.bytes_received)}</span></div>
  </div>
{/if}

<div class="list-title">直接发送文件</div>
<div
  class="list shelf-drop"
  class:over={directDropOver}
  bind:this={directSendZoneEl}
  data-testid="direct-send-dropzone"
>
  {#if isTauri()}
    <div class="row flex-wrap gap-2">
      <span class="ic lg"><Icon name="send" size={15} /></span>
      <select class="field" bind:value={sendPeer} aria-label="目标设备">
        <option value="">自动（当前或唯一在线对端）</option>
        {#each onlinePeers as d (d.id)}
          <option value={d.id}>{d.alias || d.name}</option>
        {/each}
      </select>
      <button
        type="button"
        class="btn btn-sm btn-primary"
        data-testid="transfers-pick-files"
        disabled={sending}
        onclick={() => void pickAndSendLocalFiles()}
      >
        <Icon name="folder" size={12} />选择文件…
      </button>
      <span class="text-xs text-[var(--muted)]">或直接将文件拖入此区域发送</span>
    </div>
  {:else}
    <form class="row flex-wrap gap-2" onsubmit={(e) => { e.preventDefault(); void submitDirectSend(); }}>
      <span class="ic lg"><Icon name="send" size={15} /></span>
      <select class="field" bind:value={sendPeer} aria-label="目标设备">
        <option value="">自动（当前或唯一在线对端）</option>
        {#each onlinePeers as d (d.id)}
          <option value={d.id}>{d.alias || d.name}</option>
        {/each}
      </select>
      <input class="input mono min-w-[200px] flex-1" bind:value={sendPath} placeholder="本机文件路径，例如 D:\Share\demo.zip" aria-label="本机文件路径" disabled={sending} />
      <button type="submit" class="btn btn-sm btn-primary" disabled={sending || !sendPath.trim()}>
        <Icon name="send" size={12} />发送路径
      </button>
    </form>
  {/if}
  <div class="border-t border-[var(--line-2)] p-3">
    <FileDropzone
      maxSizeMb={MAX_INLINE_TRANSFER_MB}
      disabled={sending}
      hint={isTauri() ? "拖拽或点击选择文件（≤ 16 MiB 快捷直传；大文件请点击上方「选择文件…」或直接拖入此处发送）" : "拖拽或点击选择文件上传（单文件上限 16 MiB）"}
      onfiles={(accepted) => void sendClientFiles(accepted)}
      onreject={(rej) => pushToast(`${rej[0].name} 超过 16 MiB 直传上限`, "warning")}
    />
  </div>
</div>

{#if offers && offers.offers.length > 0}
  <div class="list-title">
    待确认的传入文件 <span class="dim font-normal">{offers.offers.length}</span>
    {#if offers.offers.length > 1}
      <span class="acts flex items-center gap-1.5">
        <button type="button" class="btn btn-sm btn-primary" disabled={busyId === "__batch_acc__"} onclick={() => void batchOffers(true)}>全部接收</button>
        <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyId === "__batch_rej__"} onclick={() => void batchOffers(false)}>全部拒绝</button>
      </span>
    {/if}
  </div>
  <div class="list">
    {#each offers.offers as o (o.transfer_id)}
      <div class="row hov flex-wrap">
        <span class="ic lg text-amber-500"><Icon name="inbox" size={15} /></span>
        <div class="main">
          <div class="flex items-center gap-2">
            <span class="name truncate">{o.filename}</span>
            <span class="badge badge-warn">待确认</span>
          </div>
          <div class="sub">来自 {o.peer_alias || o.peer} · {bytes(o.size)} · {whenMs(o.offered_ms)}</div>
        </div>
        <div class="acts">
          <button type="button" class="btn btn-sm btn-primary" disabled={busyId === `acc:${o.transfer_id}`} onclick={() => acceptOffer(o.transfer_id, o.filename)}>接收</button>
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyId === `rej:${o.transfer_id}`} onclick={() => rejectOffer(o.transfer_id, o.filename)}>拒绝</button>
        </div>
      </div>
    {/each}
  </div>
{/if}

<div class="list-title">
  共享架 <span class="dim font-normal">把文件拖进此窗口即可共享，其他设备点「下载」时才真正传输</span>
</div>
<div class="list shelf-drop" class:over={dropOver}>
  {#if !shelf || shelf.mine.length === 0}
    <EmptyState icon="upload" title="我的共享为空" description="拖拽文件到此窗口，登记路径后会出现在其他已信任设备的列表中。" />
  {:else}
    {#each shelf.mine as it (it.id)}
      <div class="row hov">
        <span class="ic lg text-leaf-600"><Icon name="file" size={15} /></span>
        <div class="main">
          <div class="flex items-center gap-2">
            <span class="name truncate">{it.name}</span>
            {#if !it.available}<span class="badge badge-warn">已失效</span>{/if}
          </div>
          <div class="sub">{bytes(it.size)}</div>
        </div>
        <div class="acts">
          <button type="button" class="btn btn-sm btn-text" disabled={busyId === `mine:${it.id}`} onclick={() => unshare(it)}><Icon name="x" size={12} />移除</button>
        </div>
      </div>
    {/each}
  {/if}
</div>

{#if shelf && (shelf.peers?.length ?? 0) > 0}
  {#each shelf.peers as peer (peer.device_id)}
    <div class="list-title">{peer.name} 的共享 <span class="dim font-normal">{peer.items.length} 个文件</span></div>
    <div class="list">
      {#each peer.items as it (it.id)}
        <div class="row hov">
          <span class="ic lg text-sky-600"><Icon name="file" size={15} /></span>
          <div class="main">
            <div class="flex items-center gap-2">
              <span class="name truncate">{it.name}</span>
              {#if !it.available}<span class="badge badge-warn">已失效</span>{/if}
            </div>
            <div class="sub">{bytes(it.size)}</div>
          </div>
          <div class="acts">
            <button type="button" class="btn btn-sm" disabled={!it.available || busyId === `${peer.device_id}:${it.id}`} onclick={() => fetchItem(peer.device_id, it)}><Icon name="download" size={12} />下载</button>
          </div>
        </div>
      {/each}
    </div>
  {/each}
{/if}

<div class="list-title">
  传输队列 <span class="dim font-normal">活跃 {data?.active_count ?? 0} · 历史 {data?.terminal_count ?? 0}</span>
  {#if (data?.terminal_count ?? 0) > 0}
    <span class="acts"><button type="button" class="btn btn-sm btn-text" disabled={busyId === "__all__"} onclick={() => (confirmClearOpen = true)}><Icon name="trash" size={12} />清空历史</button></span>
  {/if}
</div>
<div class="list">
  {#if !data || data.transfers.length === 0}
    <EmptyState icon="send" title="暂无传输记录" description="跨屏拖拽、使用上方发送表单或共享架，进度会显示在这里。" />
  {:else}
    {#each data.transfers as t (t.transfer_id)}
      <div class="row hov">
        <span class="ic lg {t.direction === 'inbound' ? 'text-sky-600' : 'text-leaf-600'}"><Icon name={t.direction === "inbound" ? "download" : "upload"} size={15} /></span>
        <div class="main">
          <div class="flex items-center gap-2">
            <span class="name truncate">{t.filename}</span>
            <span class="badge">{dirLabel[t.direction] ?? t.direction}</span>
            <span class="dim text-[11px] truncate">{peerDisplay(t.peer)}</span>
          </div>
          <div class="mt-1.5">
            <ProgressBar
              value={pctNum(t)}
              label={`${t.filename} — ${phaseLabel[t.phase] ?? t.phase}`}
              status={barStatus(t.phase)}
            />
            <div class="sub mono mt-0.5">{bytes(t.transferred)} / {bytes(t.total)}{t.speed_bps > 0 ? ` · ${bytes(t.speed_bps)}/s` : ""}{formatEta(t)}{t.error ? ` · ${t.error}` : ""}</div>
          </div>
        </div>
        <span class="badge {phaseBadge[t.phase] ?? ''}">{phaseLabel[t.phase] ?? t.phase}</span>
        {#if isActive(t.phase)}
          <button type="button" class="btn btn-sm btn-text btn-danger" disabled={busyId === t.transfer_id} onclick={() => cancel(t)}><Icon name="x" size={12} />取消</button>
        {/if}
      </div>
    {/each}
  {/if}
</div>

{#if outbox && outbox.entries.length > 0}
  <div class="list-title">发件箱记录 <span class="acts dim">{outbox.entries.length}</span></div>
  <div class="list">
    {#each outbox.entries.slice(0, 12) as e (e.id)}
      <div class="row compact hov">
        <span class="ic"><Icon name="upload" size={14} /></span>
        <div class="main">
          <div class="name truncate">{e.filename} <span class="dim font-normal">→ {e.peer_alias || e.peer}</span></div>
          <div class="sub">{bytes(e.size)} · {e.status}{e.error ? ` · ${e.error}` : ""}</div>
        </div>
        {#if e.status === "failed" || e.status === "cancelled"}
          <button type="button" class="btn btn-sm" disabled={busyId === `resend:${e.id}`} onclick={() => resendOutbox(e.id, e.filename)}>
            <Icon name="rotate" size={12} />重发
          </button>
        {/if}
      </div>
    {/each}
  </div>
{/if}

<ConfirmDialog
  bind:open={confirmClearOpen}
  title="确认清空已完成/失败的传输历史？"
  description="此操作仅清理队列历史展示，不会删除收件箱中已保存的文件。"
  confirmText="清空历史"
  tone="warning"
  onconfirm={() => void clearConfirmed()}
/>
