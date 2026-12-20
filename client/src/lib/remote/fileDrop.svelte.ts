import type { Api } from "../api/client";
import type { Transfer } from "../api/gen/api";
import { listenFileDrops } from "../shelf";
import { unstageSendFiles } from "../shell/bridge";
import { MAX_INLINE_TRANSFER_MB, uploadInlineClientFiles } from "../transfers";
import { isTauri, type TauriBridge } from "../transport/tauri";
import { pushToast } from "../ui/toast";

export type PeerFileDropApi = Pick<Api, "sendClientFile" | "sendFile"> &
  Partial<Pick<Api, "cancelTransfer" | "transfers" | "outbox">>;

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
  pollIntervalMs?: number;
  offerGraceMs?: number;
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
  let disposed = false;
  let watchEpoch = 0;
  let pollSleepCancel: (() => void) | null = null;
  let trackedTransferIds: string[] = [];

  function wakeWatcher(): void {
    watchEpoch += 1;
    const cancel = pollSleepCancel;
    pollSleepCancel = null;
    cancel?.();
  }

  function waitPoll(ms: number, epoch: number): Promise<void> {
    if (disposed || cancelRequested || watchEpoch !== epoch) return Promise.resolve();
    return new Promise((resolve) => {
      let done = false;
      const finish = () => {
        if (done) return;
        done = true;
        if (pollSleepCancel === cancel) {
          pollSleepCancel = null;
        }
        resolve();
      };
      const timer = setTimeout(finish, ms);
      const cancel = () => {
        clearTimeout(timer);
        finish();
      };
      pollSleepCancel = cancel;
    });
  }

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

  type TrackedSendEntry = {
    id: string;
    name: string;
    size: number;
  };

  async function watchTrackedTransfers(
    api: PeerFileDropApi,
    entries: TrackedSendEntry[],
  ): Promise<{ succeeded: string[]; failed: Array<{ name: string; error: string }> }> {
    const succeeded: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    if (entries.length === 0) return { succeeded, failed };
    const myEpoch = watchEpoch;
    if (typeof api.transfers !== "function" || cancelRequested || disposed) {
      return { succeeded: cancelRequested || disposed ? [] : entries.map((e) => e.name), failed };
    }

    const pending = new Map<string, TrackedSendEntry>(entries.map((e) => [e.id, e]));
    const pollMs = Math.max(0, opts.pollIntervalMs ?? 350);
    const maxOfferGraceMs = Math.max(pollMs, opts.offerGraceMs ?? 30_000);
    const startMs = Date.now();
    let seenInStore = false;
    let emptyPollMisses = 0;

    while (pending.size > 0 && !cancelRequested && !disposed && watchEpoch === myEpoch) {
      let snapshot;
      try {
        snapshot = await api.transfers();
      } catch {
        break;
      }
      if (cancelRequested || disposed || watchEpoch !== myEpoch) break;
      if (!snapshot || !Array.isArray(snapshot.transfers)) {
        break;
      }

      let foundAnyMatch = false;
      for (const [id, entry] of [...pending.entries()]) {
        const match = snapshot.transfers.find((t) => t.transfer_id === id);
        if (!match) continue;
        foundAnyMatch = true;
        seenInStore = true;
        if (match.phase === "completed") {
          succeeded.push(entry.name);
          completedFiles += 1;
          sentBytes += match.total > 0 ? match.total : entry.size;
          pending.delete(id);
        } else if (match.phase === "failed") {
          failed.push({
            name: entry.name,
            error: match.error?.trim() || "对端拒绝接收或传输失败",
          });
          pending.delete(id);
        } else {
          updateProgressFromTransfer(match);
        }
      }

      if (pending.size === 0 || cancelRequested || disposed || watchEpoch !== myEpoch) break;

      let outboxPending = false;
      if (!foundAnyMatch && typeof api.outbox === "function") {
        try {
          const ob = await api.outbox();
          if (cancelRequested || disposed || watchEpoch !== myEpoch) break;
          if (ob && Array.isArray(ob.entries)) {
            for (const [id, entry] of [...pending.entries()]) {
              const obMatch = ob.entries.find((e) => e.transfer_id === id);
              if (!obMatch) continue;
              foundAnyMatch = true;
              seenInStore = true;
              if (obMatch.status === "sent") {
                succeeded.push(entry.name);
                completedFiles += 1;
                sentBytes += obMatch.size > 0 ? obMatch.size : entry.size;
                pending.delete(id);
              } else if (obMatch.status === "failed" || obMatch.status === "cancelled") {
                failed.push({
                  name: entry.name,
                  error:
                    obMatch.error?.trim() ||
                    (obMatch.status === "cancelled" ? "传输已取消" : "对端拒绝接收或传输失败"),
                });
                pending.delete(id);
              } else if (obMatch.status === "pending") {
                outboxPending = true;
              }
            }
          }
        } catch {
          // ignore transient outbox query errors
        }
      }

      if (pending.size === 0 || cancelRequested || disposed || watchEpoch !== myEpoch) break;

      if (!foundAnyMatch && !seenInStore) {
        emptyPollMisses += 1;
        if (emptyPollMisses >= 2) {
          // Neither transfers nor outbox recorded the ID (e.g. instant synchronous completion or unit mock).
          for (const entry of pending.values()) {
            succeeded.push(entry.name);
            completedFiles += 1;
            sentBytes += entry.size;
          }
          pending.clear();
          break;
        }
        await waitPoll(Math.min(pollMs, 80), myEpoch);
        continue;
      }

      if (!foundAnyMatch && seenInStore) {
        // Previously tracked transfer left active store without terminal entry.
        break;
      }

      if (outboxPending && Date.now() - startMs >= maxOfferGraceMs) {
        for (const entry of pending.values()) {
          failed.push({ name: entry.name, error: "等待对端确认超时，请在「传输」页查看状态" });
        }
        pending.clear();
        break;
      }

      await waitPoll(pollMs, myEpoch);
    }

    return { succeeded, failed };
  }

  async function processPathsBatch(batch: Extract<QueuedDropBatch, { kind: "paths" }>): Promise<void> {
    const api = opts.getApi();
    const tauriBridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
    const immediateSucceeded: string[] = [];
    const failed: Array<{ name: string; error: string }> = [];
    const trackedEntries: TrackedSendEntry[] = [];

    if (tauriBridge?.core?.invoke) {
      totalFiles = Math.max(totalFiles, batch.paths.length);
      currentFileName = batch.paths[0] ?? "";
      const staged = await tauriBridge.core.invoke<Array<{ name: string; staged_rel: string; size: number }>>(
        "stage_send_files",
        { paths: batch.paths },
      );
      const remainingRels = new Set(
        staged
          .map((item) => item.staged_rel)
          .filter((rel): rel is string => typeof rel === "string" && rel.length > 0),
      );
      const cleanupRemainingStaged = async () => {
        if (remainingRels.size === 0) return;
        const rels = [...remainingRels];
        remainingRels.clear();
        await unstageSendFiles(rels);
      };
      if (cancelRequested || disposed) {
        await cleanupRemainingStaged();
        return;
      }
      totalFiles = staged.length;
      totalBytes = staged.reduce((sum, item) => sum + (item.size ?? 0), 0);
      completedFiles = 0;
      sentBytes = 0;

      for (const item of staged) {
        if (cancelRequested || disposed) break;
        currentFileName = item.name;
        try {
          const rep = await api.sendClientFile({
            peer: batch.peerId,
            name: item.name,
            staged_rel: item.staged_rel,
          });
          remainingRels.delete(item.staged_rel);
          if (rep?.transfer_id && typeof api.transfers === "function") {
            trackedEntries.push({ id: rep.transfer_id, name: item.name, size: item.size ?? 0 });
            trackedTransferIds = [...trackedTransferIds, rep.transfer_id];
            activeTransfer = {
              transferId: rep.transfer_id,
              filename: item.name,
              transferred: 0,
              total: item.size ?? 0,
              speedBps: 0,
              percent: 0,
            };
          } else {
            immediateSucceeded.push(item.name);
            sentBytes += item.size ?? 0;
            completedFiles += 1;
          }
        } catch (err) {
          failed.push({
            name: item.name,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
      if (cancelRequested || disposed) {
        await cleanupRemainingStaged();
        return;
      }
    } else {
      totalFiles = batch.paths.length;
      completedFiles = 0;
      for (const path of batch.paths) {
        if (cancelRequested) break;
        currentFileName = path;
        try {
          const rep = await api.sendFile({ peer: batch.peerId, path });
          if (rep?.transfer_id && typeof api.transfers === "function") {
            trackedEntries.push({ id: rep.transfer_id, name: rep.name || path, size: rep.size ?? 0 });
            trackedTransferIds = [...trackedTransferIds, rep.transfer_id];
            activeTransfer = {
              transferId: rep.transfer_id,
              filename: rep.name || path,
              transferred: 0,
              total: rep.size ?? 0,
              speedBps: 0,
              percent: 0,
            };
          } else {
            immediateSucceeded.push(path);
            completedFiles += 1;
          }
        } catch (err) {
          failed.push({
            name: path,
            error: err instanceof Error ? err.message : String(err),
          });
        }
      }
    }

    const watched =
      !cancelRequested && !disposed && trackedEntries.length > 0
        ? await watchTrackedTransfers(api, trackedEntries)
        : { succeeded: [], failed: [] };

    if (!cancelRequested && !disposed) {
      emitSent([...immediateSucceeded, ...watched.succeeded]);
      for (const item of [...failed, ...watched.failed].slice(0, 3)) {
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
        while (queue.length > 0 && !cancelRequested && !disposed) {
          const next = queue.shift()!;
          queuedCount = queue.length;
          try {
            if (next.kind === "paths") {
              await processPathsBatch(next);
            } else {
              await processFilesBatch(next);
            }
          } catch (err) {
            if (!cancelRequested && !disposed) {
              pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
            }
          }
          trackedTransferIds = [];
          activeTransfer = null;
        }
      } finally {
        queue.length = 0;
        if (!disposed) {
          cancelRequested = false;
        }
        sendingDropFiles = false;
        resetProgress();
        workerPromise = null;
      }
    })();
    return workerPromise;
  }

  async function sendDroppedPaths(paths: string[], peerId = opts.getPeerId()): Promise<void> {
    if (disposed || paths.length === 0 || !opts.isEnabled() || !peerId) return;
    queue.push({ kind: "paths", paths: [...paths], peerId });
    queuedCount = queue.length;
    await ensureWorker();
  }

  async function sendFiles(files: File[], peerId = opts.getPeerId()): Promise<void> {
    if (disposed || !opts.isEnabled() || !peerId || files.length === 0) return;
    queue.push({ kind: "files", files: [...files], peerId });
    queuedCount = queue.length;
    await ensureWorker();
  }

  async function cancelActiveTransfers(): Promise<void> {
    if (!sendingDropFiles && !activeTransfer && trackedTransferIds.length === 0) return;
    cancelRequested = true;
    wakeWatcher();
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
    if (!disposed) {
      pushToast("已取消文件发送", "info");
    }
  }

  function dispose(): void {
    disposed = true;
    cancelRequested = true;
    queue.length = 0;
    queuedCount = 0;
    dragOver = false;
    htmlDragDepth = 0;
    wakeWatcher();
  }

  function bindTauriDrops(): () => void {
    const enabled = opts.isEnabled();
    const peerId = opts.getPeerId();
    if (disposed || !enabled || !peerId) {
      dragOver = false;
      htmlDragDepth = 0;
      return () => {
        wakeWatcher();
      };
    }
    const unlisten = listenFileDrops(
      (paths) => void sendDroppedPaths(paths, peerId),
      (over) => {
        dragOver = over;
        if (!over) htmlDragDepth = 0;
      },
    );
    return () => {
      unlisten();
      wakeWatcher();
    };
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
    dispose,
    onDragEnter,
    onDragOver,
    onDragLeave,
    onDrop,
  };
}
