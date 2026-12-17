// Toast store (ported behaviour of awesome-ui/vanilla/ToastStack.js): push
// returns an id, toasts auto-dismiss after `duration` ms (0 = sticky).
import { writable } from "svelte/store";

export type ToastType = "success" | "error" | "warning" | "info";
export type Toast = { id: number; message: string; type: ToastType; duration: number; paused?: boolean };

export const toasts = writable<Toast[]>([]);
let seq = 0;
const timers = new Map<number, { timer: ReturnType<typeof setTimeout>; startedAt: number; remaining: number }>();

function scheduleDismiss(id: number, ms: number) {
  if (ms <= 0) return;
  const startedAt = Date.now();
  const timer = setTimeout(() => dismissToast(id), ms);
  timers.set(id, { timer, startedAt, remaining: ms });
}

export function pushToast(message: string, type: ToastType = "info", duration = 4000): number {
  const id = ++seq;
  toasts.update((list) => [...list, { id, message, type, duration, paused: false }]);
  if (duration > 0) scheduleDismiss(id, duration);
  return id;
}

export function pauseToast(id: number): void {
  const entry = timers.get(id);
  if (!entry) return;
  clearTimeout(entry.timer);
  const elapsed = Date.now() - entry.startedAt;
  entry.remaining = Math.max(0, entry.remaining - elapsed);
  toasts.update((list) => list.map((t) => (t.id === id ? { ...t, paused: true } : t)));
}

export function resumeToast(id: number): void {
  const entry = timers.get(id);
  if (!entry || entry.remaining <= 0) return;
  scheduleDismiss(id, entry.remaining);
  toasts.update((list) => list.map((t) => (t.id === id ? { ...t, paused: false } : t)));
}

export function dismissToast(id: number): void {
  const entry = timers.get(id);
  if (entry) {
    clearTimeout(entry.timer);
    timers.delete(id);
  }
  toasts.update((list) => list.filter((x) => x.id !== id));
}

export function clearToasts(): void {
  for (const entry of timers.values()) clearTimeout(entry.timer);
  timers.clear();
  toasts.set([]);
}

export function isAdminForbiddenError(err: unknown): boolean {
  if (!err || typeof err !== "object") return false;
  const candidate = err as { status?: unknown; code?: unknown };
  return candidate.status === 403 || candidate.code === "forbidden";
}

export function formatActionError(err: unknown, adminHint?: string): string {
  if (isAdminForbiddenError(err) && adminHint) {
    return adminHint;
  }
  return err instanceof Error ? err.message : String(err);
}

/** Run an async op and report its outcome as a toast; returns success. */
export async function withToast(op: () => Promise<unknown>, ok?: string): Promise<boolean> {
  try {
    await op();
    if (ok) pushToast(ok, "success");
    return true;
  } catch (e) {
    pushToast(e instanceof Error ? e.message : String(e), "error", 6000);
    return false;
  }
}

/** Run an Admin-scoped (`api.token`) op and turn 403 into an actionable permission hint. */
export async function withAdminToast(
  op: () => Promise<unknown>,
  ok?: string,
  actionLabel = "此操作",
): Promise<boolean> {
  try {
    await op();
    if (ok) pushToast(ok, "success");
    return true;
  } catch (e) {
    const msg = formatActionError(
      e,
      `${actionLabel}需要管理员权限（api.token），当前客户端凭证仅具备基础写入权限（client.token）。`,
    );
    pushToast(msg, "error", 6500);
    return false;
  }
}
