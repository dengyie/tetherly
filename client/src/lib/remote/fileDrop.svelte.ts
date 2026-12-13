import type { Api } from "../api/client";
import { listenFileDrops } from "../shelf";
import { MAX_INLINE_TRANSFER_MB, uploadInlineClientFiles } from "../transfers";
import { isTauri, type TauriBridge } from "../transport/tauri";
import { pushToast } from "../ui/toast";

export type PeerFileDropApi = Pick<Api, "sendClientFile" | "sendFile">;

export type PeerFileDropOptions = {
  getApi: () => PeerFileDropApi;
  getPeerId: () => string;
  isEnabled: () => boolean;
  onSent?: (names: string[]) => void;
  formatSent?: (names: string[]) => string;
  oversizedHint?: string;
};

/**
 * Shared Svelte 5 controller for Tauri native file drag-and-drop (`stage_send_files`)
 * and HTML5 inline drag-and-drop fallback across RemoteDesktop and PhoneMirror.
 */
export function createPeerFileDrop(opts: PeerFileDropOptions) {
  let dragOver = $state(false);
  let sendingDropFiles = $state(false);
  let htmlDragDepth = 0;

  function emitSent(names: string[]): void {
    if (names.length === 0) return;
    if (opts.onSent) {
      opts.onSent(names);
      return;
    }
    const msg = opts.formatSent ? opts.formatSent(names) : `已发送 ${names.length} 个文件`;
    pushToast(msg, "success");
  }

  async function sendDroppedPaths(paths: string[], peerId = opts.getPeerId()): Promise<void> {
    if (paths.length === 0 || !opts.isEnabled() || !peerId || sendingDropFiles) return;
    sendingDropFiles = true;
    try {
      const api = opts.getApi();
      const tauriBridge = isTauri() ? (globalThis as { __TAURI__?: TauriBridge }).__TAURI__ : undefined;
      if (tauriBridge?.core?.invoke) {
        const staged = await tauriBridge.core.invoke<Array<{ name: string; staged_rel: string; size: number }>>(
          "stage_send_files",
          { paths },
        );
        for (const item of staged) {
          await api.sendClientFile({
            peer: peerId,
            name: item.name,
            staged_rel: item.staged_rel,
          });
        }
        emitSent(staged.map((s) => s.name));
        return;
      }
      for (const path of paths) {
        await api.sendFile({ peer: peerId, path });
      }
      emitSent(paths);
    } catch (err) {
      pushToast(err instanceof Error ? err.message : String(err), "error", 5000);
    } finally {
      sendingDropFiles = false;
    }
  }

  async function sendFiles(files: File[], peerId = opts.getPeerId()): Promise<void> {
    if (!opts.isEnabled() || !peerId || sendingDropFiles || files.length === 0) return;
    sendingDropFiles = true;
    try {
      const res = await uploadInlineClientFiles(opts.getApi(), files, peerId);
      const hint = opts.oversizedHint ?? "";
      for (const file of res.oversized) {
        pushToast(`${file.name} 超过 ${MAX_INLINE_TRANSFER_MB} MiB 浏览器直传限制${hint}`, "warning", 5000);
      }
      if (res.sent.length > 0) {
        emitSent(res.sent);
      }
      for (const item of res.failed.slice(0, 3)) {
        pushToast(`${item.file.name} 发送失败：${item.error}`, "error", 6000);
      }
    } finally {
      sendingDropFiles = false;
    }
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
    if (!opts.isEnabled() || !peerId || sendingDropFiles) return;
    const files = Array.from(e.dataTransfer?.files ?? []);
    if (files.length === 0) return;
    await sendFiles(files, peerId);
  }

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
    bindTauriDrops,
    sendDroppedPaths,
    sendFiles,
    onDragEnter,
    onDragOver,
    onDragLeave,
    onDrop,
  };
}
