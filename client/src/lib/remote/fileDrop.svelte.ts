import type { Api } from "../api/client";
import type { Transfer } from "../api/gen/api";
import { listenFileDrops } from "../shelf";
import { MAX_INLINE_TRANSFER_MB, uploadInlineClientFiles } from "../transfers";
import { isTauri, type TauriBridge } from "../transport/tauri";
import { pushToast } from "../ui/toast";

export type PeerFileDropApi = Pick<Api, "sendClientFile" | "sendFile"> &
  Partial<Pick<Api, "cancelTransfer" | "transfers">>;

export type ActiveDropTransfer = {
  transferId: string;
  filename: string;
  transferred: number;
  total: number;
  speedBps: number;
  percent: number;
};

export type PeerFileDropOptions = {
  getApi: () => PeerFileDropApi;
  getPeerId: () => string;
  isEnabled: () => boolean;
  onSent?: (names: string[]) => void;
  formatSent?: (names: string[]) => string;
  oversizedHint?: string;
};

type QueuedDropBatch =
  | { kind: "paths"; paths: string[]; peerId: string }
  | { kind: "files"; files: File[]; peerId: string };

/**
 * Shared Svelte 5 controller for queued Tauri native file drag-and-drop (`stage_send_files`)
 * and HTML5 inline drag-and-drop fallback across RemoteDesktop and PhoneMirror, with
 * per-file error isolation, live transfer progress tracking, and cancellation.
 */
export function createPeerFileDrop(opts: PeerFileDropOptions) {
  let dragOver = $state(false);
  let sendingDropFiles = $state(false);
  let htmlDragDepth = 0;
  let queuedCount = $state(0);
  let completedFiles = $state(0);
  let totalFiles = $state(0);
  let sentBytes = $state(0);
  let totalBytes = $state(0);
  let currentFileName = $state("");
  let activeTransfer = $state<ActiveDropTransfer | null>(null);

  const queue: QueuedDropBatch[] = [];
  let workerPromise: Promise<void> | null = null;
  let cancelRequested = false;
  let trackedTransferIds: string[] = [];

  function emitSent(names: string[]): void {
    if (names.length === 0) return;
    if (opts.onSent) {
      opts.onSent(names);
      return;
    }
    const msg = opts.formatSent ? opts.formatSent(names) : `已发送 ${names.length} 个文件`;
    pushToast(msg, "success");
  }

  function resetProgress(): void {
    queuedCount = queue.length;
    completedFiles = 0;
    totalFiles = 0;
    sentBytes = 0;
    totalBytes = 0;
    currentFileName = "";
    activeTransfer = null;
    trackedTransferIds = [];
  }

  function updateProgressFromTransfer(item: Transfer): void {
    const total = item.total > 0 ? item.total : totalBytes;
    const transferred = Math.min(item.transferred, total || item.transferred);
    const percent = total > 0 ? Math.min(100, Math.round((transferred / total) * 100)) : 0;
    activeTransfer = {
      transferId: item.transfer_id,
      filename: item.filename || currentFileName,
      transferred,
      total,
      speedBps: item.speed_bps ?? 0,
      percent,
    };
    if (total > 0) {
      sentBytes = transferred;
      totalBytes = total;
    }
  }

  async function watchTrackedTransfers(api: PeerFileDropApi, transferIds: string[]): Promise<void> {
    if (transferIds.length === 0 || typeof api.transfers !== "function" || cancelRequested) return;
    const pending = new Set(transferIds);
    while (pending.size > 0 && !cancelRequested) {
      let snapshot;
      try {
        snapshot = await api.transfers();
      } catch {
        break;
      }
      if (!snapshot || !Array.isArray(snapshot.transfers)) {
        break;
      }
      const activeMatch = snapshot.transfers.find(
        (t) => pending.has(t.transfer_id) && (t.phase === "transferring" || t.phase === "verifying"),
      );
      if (!activeMatch) {
        break;
      }
      updateProgressFromTransfer(activeMatch);
      await new Promise((resolve) => setTimeout(resolve, 350));
    }
  }

  async function processPathsBatch(batch: Extract<QueuedDropBatch, { kind: "paths" }>): Promise<void> {
    const api = opts.getApi();
    const tauriBridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
    const succeeded: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const createdIds: string[] = [];

    if (tauriBridge?.core?.invoke) {
      totalFiles = Math.max(totalFiles, batch.paths.length);
      currentFileName = batch.paths[0] ?? "";
      const staged = await tauriBridge.core.invoke<Array<{ name: string; staged_rel: string; size: number }>>(
        "stage_send_files",
        { paths: batch.paths },
      );
      if (cancelRequested) return;
      totalFiles = staged.length;
      totalBytes = staged.reduce((sum, item) => sum + (item.size ?? 0), 0);
      completedFiles = 0;
      sentBytes = 0;

      for (const item of staged) {
        if (cancelRequested) break;
        currentFileName = item.name;
        try {
          const rep = await api.sendClientFile({
            peer: batch.peerId,
            name: item.name,
            staged_rel: item.staged_rel,
          });
          succeeded.push(item.name);
          sentBytes += item.size ?? 0;
          completedFiles += 1;
          if (rep?.transfer_id) {
            createdIds.push(rep.transfer_id);
            trackedTransferIds = [...trackedTransferIds, rep.transfer_id];
            activeTransfer = {
              transferId: rep.transfer_id,
              filename: item.name,
              transferred: item.size ?? 0,
              total: item.size ?? 0,
              speedBps: 0,
              percent: totalBytes > 0 ? Math.min(100, Math.round((sentBytes / totalBytes) * 100)) : 0,
            };
          }
        } catch (err) {
          failed.push({
            name: item.name,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
    } else {
      totalFiles = batch.paths.length;
      completedFiles = 0;
      for (const path of batch.paths) {
        if (cancelRequested) break;
        currentFileName = path;
        try {
          const rep = await api.sendFile({ peer: batch.peerId, path });
          succeeded.push(path);
          completedFiles += 1;
          if (rep?.transfer_id) {
            createdIds.push(rep.transfer_id);
            trackedTransferIds = [...trackedTransferIds, rep.transfer_id];
            activeTransfer = {
              transferId: rep.transfer_id,
              filename: rep.name || path,
              transferred: 0,
              total: rep.size ?? 0,
              speedBps: 0,
              percent: 0,
            };
          }
        } catch (err) {
          failed.push({
            name: path,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
    }

    if (!cancelRequested && createdIds.length > 0) {
      await watchTrackedTransfers(api, createdIds);
    }
    if (!cancelRequested) {
      emitSent(succeeded);
      for (const item of failed.slice(0, 3)) {
        pushToast(`${item.name} 发送失败：${item.error}`, "error", 6000);
      }
    }
  }

  async function processFilesBatch(batch: Extract<QueuedDropBatch, { kind: "files" }>): Promise<void> {
    const api = opts.getApi();
    totalFiles = batch.files.length;
    totalBytes = batch.files.reduce((sum, f) => sum + (f.size ?? 0), 0);
    completedFiles = 0;
    sentBytes = 0;
    currentFileName = batch.files[0]?.name ?? "";
    const res = await uploadInlineClientFiles(api, batch.files, batch.peerId);
    const hint = opts.oversizedHint ?? "";
    for (const file of res.oversized) {
      pushToast(`${file.name} 超过 ${MAX_INLINE_TRANSFER_MB} MiB 浏览器直传限制${hint}`, "warning", 5000);
    }
    if (!cancelRequested) {
      if (res.sent.length > 0) {
        emitSent(res.sent);
      }
      for (const item of res.failed.slice(0, 3)) {
        pushToast(`${item.file.name} 发送失败：${item.error}`, "error", 6000);
      }
    }
  }

  function ensureWorker(): Promise<void> {
    if (workerPromise) return workerPromise;
    workerPromise = (async () => {
      sendingDropFiles = true;
      try {
        while (queue.length > 0 && !cancelRequested) {
          const next = queue.shift()!;
          queuedCount = queue.length;
          try {
            if (next.kind === "paths") {
              await processPathsBatch(next);
            } else {
              await processFilesBatch(next);
            }
          } catch (err) {
            if (!cancelRequested) {
              pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
            }
          }
          trackedTransferIds = [];
          activeTransfer = null;
        }
      } finally {
        queue.length = 0;
        cancelRequested = false;
        sendingDropFiles = false;
        resetProgress();
        workerPromise = null;
      }
    })();
    return workerPromise;
  }

  async function sendDroppedPaths(paths: string[], peerId = opts.getPeerId()): Promise<void> {
    if (paths.length === 0 || !opts.isEnabled() || !peerId) return;
    queue.push({ kind: "paths", paths: [...paths], peerId });
    queuedCount = queue.length;
    await ensureWorker();
  }

  async function sendFiles(files: File[], peerId = opts.getPeerId()): Promise<void> {
    if (!opts.isEnabled() || !peerId || files.length === 0) return;
    queue.push({ kind: "files", files: [...files], peerId });
    queuedCount = queue.length;
    await ensureWorker();
  }

  async function cancelActiveTransfers(): Promise<void> {
    if (!sendingDropFiles && !activeTransfer && trackedTransferIds.length === 0) return;
    cancelRequested = true;
    queue.length = 0;
    queuedCount = 0;
    const ids = new Set(trackedTransferIds);
    if (activeTransfer?.transferId) {
      ids.add(activeTransfer.transferId);
    }
    const api = opts.getApi();
    if (typeof api.cancelTransfer === "function") {
      for (const id of ids) {
        try {
          await api.cancelTransfer(id);
        } catch {
          // Transfer may have already reached terminal state.
        }
      }
    }
    activeTransfer = null;
    trackedTransferIds = [];
    pushToast("已取消文件发送", "info");
  }

  function bindTauriDrops(): () => void {
    const enabled = opts.isEnabled();
    const peerId = opts.getPeerId();
    if (!enabled || !peerId) {
      dragOver = false;
      htmlDragDepth = 0;
      return () => {};
    }
    return listenFileDrops(
      (paths) => void sendDroppedPaths(paths, peerId),
      (over) => {
        dragOver = over;
        if (!over) htmlDragDepth = 0;
      },
    );
  }

  function onDragEnter(e: DragEvent): void {
    if (!opts.isEnabled() || !opts.getPeerId()) return;
    e.preventDefault();
    htmlDragDepth += 1;
    dragOver = true;
  }

  function onDragOver(e: DragEvent): void {
    if (!opts.isEnabled() || !opts.getPeerId()) return;
    e.preventDefault();
    dragOver = true;
  }

  function onDragLeave(): void {
    if (!opts.isEnabled() || !opts.getPeerId()) return;
    htmlDragDepth = Math.max(0, htmlDragDepth - 1);
    if (htmlDragDepth === 0) dragOver = false;
  }

  async function onDrop(e: DragEvent): Promise<void> {
    e.preventDefault();
    htmlDragDepth = 0;
    dragOver = false;
    const peerId = opts.getPeerId();
    if (!opts.isEnabled() || !peerId) return;
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    await sendFiles(files, peerId);
  }

  const percent = $derived.by(() => {
    if (activeTransfer && activeTransfer.total > 0) {
      return activeTransfer.percent;
    }
    if (totalBytes > 0) {
      return Math.min(100, Math.round((sentBytes / totalBytes) * 100));
    }
    if (totalFiles > 0) {
      return Math.min(100, Math.round((completedFiles / totalFiles) * 100));
    }
    return 0;
  });

  return {
    get dragOver() {
      return dragOver;
    },
    get htmlDragDepth() {
      return htmlDragDepth;
    },
    get sendingDropFiles() {
      return sendingDropFiles;
    },
    get queuedCount() {
      return queuedCount;
    },
    get completedFiles() {
      return completedFiles;
    },
    get totalFiles() {
      return totalFiles;
    },
    get sentBytes() {
      return sentBytes;
    },
    get totalBytes() {
      return totalBytes;
    },
    get currentFileName() {
      return currentFileName;
    },
    get activeTransfer() {
      return activeTransfer;
    },
    get percent() {
      return percent;
    },
    get canCancel() {
      return sendingDropFiles || activeTransfer !== null;
    },
    bindTauriDrops,
    sendDroppedPaths,
    sendFiles,
    cancelActiveTransfers,
    onDragEnter,
    onDragOver,
    onDragLeave,
    onDrop,
  };
}
