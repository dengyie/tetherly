import type { RemoteInputItem } from "../api/gen/api";

export const INPUT_RETRY_DELAYS_MS = [50, 100, 200] as const;

/**
 * Append remote input events to the outbound queue. On `release_all`, strip
 * any pending `move` or down events first so stuck keys/buttons cannot trail
 * behind the reset. On queue overflow (> maxQueue), evict oldest `move`
 * events only and never drop `key`, `button`, `text`, or `release_all`.
 */
export function enqueueRemoteInput(
  queue: RemoteInputItem[],
  incoming: RemoteInputItem[],
  maxQueue = 64,
): void {
  if (incoming.some((e) => e.kind === "release_all")) {
    for (let i = queue.length - 1; i >= 0; i -= 1) {
      const ev = queue[i];
      if (ev.kind === "move" || ((ev.kind === "key" || ev.kind === "button") && ev.down)) {
        queue.splice(i, 1);
      }
    }
  }
  queue.push(...incoming);
  if (queue.length > maxQueue) {
    let excess = queue.length - maxQueue;
    for (let i = 0; i < queue.length && excess > 0; ) {
      if (queue[i].kind === "move") {
        queue.splice(i, 1);
        excess -= 1;
      } else {
        i += 1;
      }
    }
  }
}

export type RemoteInputQueueOptions = {
  send: (events: RemoteInputItem[]) => Promise<unknown>;
  isActive: () => boolean;
  canSendMove?: () => boolean;
  onError?: (err: unknown) => void;
  maxQueue?: number;
  batchSize?: number;
  retryDelaysMs?: readonly number[];
  requestFrame?: (cb: () => void) => number;
  cancelFrame?: (id: number) => void;
};

/**
 * Encapsulates batched remote input delivery with rAF mouse-move coalescing,
 * `sessionEpoch` fencing (so stale in-flight rejections after a session close
 * or switch never unshift old keys into a new session), and bounded retries
 * that clear stranded events and emit `release_all` when exhausted.
 */
export class RemoteInputQueue {
  private readonly opts: RemoteInputQueueOptions;
  private readonly maxQueue: number;
  private readonly batchSize: number;
  private readonly retryDelaysMs: readonly number[];
  private readonly reqFrame: (cb: () => void) => number;
  private readonly cancelFrame: (id: number) => void;

  private _epoch = 0;
  private queue: RemoteInputItem[] = [];
  private pendingMove: { x: number; y: number } | null = null;
  private moveRafId: number | null = null;
  private inFlight = false;
  private retryTimer: ReturnType<typeof setTimeout> | null = null;
  private retryCount = 0;

  constructor(opts: RemoteInputQueueOptions) {
    this.opts = opts;
    this.maxQueue = opts.maxQueue ?? 64;
    this.batchSize = opts.batchSize ?? 32;
    this.retryDelaysMs = opts.retryDelaysMs ?? INPUT_RETRY_DELAYS_MS;
    this.reqFrame = opts.requestFrame ?? ((cb) => requestAnimationFrame(cb));
    this.cancelFrame = opts.cancelFrame ?? ((id) => cancelAnimationFrame(id));
  }

  get epoch(): number {
    return this._epoch;
  }

  get pendingLength(): number {
    return this.queue.length;
  }

  cancelPendingMove(): void {
    if (this.moveRafId !== null) {
      this.cancelFrame(this.moveRafId);
      this.moveRafId = null;
    }
    this.pendingMove = null;
  }

  /**
   * Clear all queued/scheduled input and advance `epoch` so any in-flight
   * `send()` from an earlier session is ignored if it settles later.
   */
  clear(): void {
    this._epoch += 1;
    this.cancelPendingMove();
    if (this.retryTimer !== null) {
      clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    this.retryCount = 0;
    this.queue.length = 0;
    this.inFlight = false;
  }

  scheduleMove(x: number, y: number): void {
    this.pendingMove = { x, y };
    if (this.moveRafId !== null) return;
    const scheduledEpoch = this._epoch;
    this.moveRafId = this.reqFrame(() => {
      this.moveRafId = null;
      if (this._epoch !== scheduledEpoch || !this.pendingMove || !this.opts.isActive()) {
        this.pendingMove = null;
        return;
      }
      if (this.opts.canSendMove && !this.opts.canSendMove()) {
        this.pendingMove = null;
        return;
      }
      const pt = this.pendingMove;
      this.pendingMove = null;
      this.enqueue([{ kind: "move", x: pt.x, y: pt.y }]);
    });
  }

  enqueue(events: RemoteInputItem[]): void {
    if (!this.opts.isActive() || events.length === 0) return;
    if (events.some((e) => e.kind === "release_all")) {
      this.cancelPendingMove();
      if (this.retryTimer !== null) {
        clearTimeout(this.retryTimer);
        this.retryTimer = null;
      }
      this.retryCount = 0;
    }
    enqueueRemoteInput(this.queue, events, this.maxQueue);
    void this.flush();
  }

  async flush(): Promise<void> {
    if (this.inFlight || this.queue.length === 0 || !this.opts.isActive()) return;
    if (this.retryTimer !== null) {
      clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    const flushEpoch = this._epoch;
    this.inFlight = true;
    let batch: RemoteInputItem[] = [];
    try {
      while (this.queue.length > 0 && this.opts.isActive() && this._epoch === flushEpoch) {
        batch = this.queue.splice(0, this.batchSize);
        await this.opts.send(batch);
        if (this._epoch !== flushEpoch) return;
        batch = [];
        this.retryCount = 0;
      }
    } catch (err) {
      if (this._epoch !== flushEpoch) return;
      const keep = batch.filter((e) => e.kind !== "move");
      if (keep.length > 0) {
        this.queue.unshift(...keep);
      }
      if (
        this.opts.isActive() &&
        this.queue.some((e) => e.kind !== "move") &&
        this.retryCount < this.retryDelaysMs.length
      ) {
        const delay = this.retryDelaysMs[this.retryCount];
        this.retryCount += 1;
        this.retryTimer = setTimeout(() => {
          this.retryTimer = null;
          if (this._epoch === flushEpoch) {
            void this.flush();
          }
        }, delay);
      } else {
        const hadNonReleaseInput = this.queue.some(
          (e) => e.kind !== "move" && e.kind !== "release_all",
        );
        this.queue.length = 0;
        this.retryCount = 0;
        if (hadNonReleaseInput) {
          this.opts.onError?.(err);
        }
        if (this.opts.isActive() && hadNonReleaseInput) {
          void this.opts.send([{ kind: "release_all" }]).catch(() => {});
        }
      }
    } finally {
      if (this._epoch === flushEpoch) {
        this.inFlight = false;
      }
    }
  }
}
