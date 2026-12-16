import type { UpdatePhase, UpdateStatus } from "./api/gen/api";

export type UpdateStatusEventPayload = {
  phase?: unknown;
  latest_tag?: unknown;
  latest_version?: unknown;
  update_available?: unknown;
  bytes_downloaded?: unknown;
  bytes_total?: unknown;
  last_error?: unknown;
};

const VALID_PHASES = new Set<UpdatePhase>([
  "idle",
  "checking",
  "available",
  "downloading",
  "verifying",
  "installing",
  "restarting",
  "deferred",
  "up_to_date",
  "error",
]);

/**
 * Return true only when `phase` entered a new terminal / metadata-bearing state
 * that warrants a single `GET /api/v1/system/update` refresh.
 */
export function isUpdateTerminalTransition(
  prevPhase: UpdatePhase | undefined,
  nextPhase: UpdatePhase | undefined,
): boolean {
  if (!nextPhase || nextPhase === prevPhase) return false;
  return (
    nextPhase === "available" ||
    nextPhase === "up_to_date" ||
    nextPhase === "error" ||
    nextPhase === "deferred"
  );
}

/**
 * Apply an `update_status_changed` diagnostic SSE payload directly onto an existing
 * `UpdateStatus` snapshot so 250ms download progress ticks do not trigger duplicate REST polls.
 */
export function patchUpdateStatusFromEvent(
  prev: UpdateStatus | null,
  rawPayload: unknown,
): UpdateStatus | null {
  if (!prev || !rawPayload || typeof rawPayload !== "object") return prev;
  const p = rawPayload as UpdateStatusEventPayload;
  const nextPhase =
    typeof p.phase === "string" && VALID_PHASES.has(p.phase as UpdatePhase)
      ? (p.phase as UpdatePhase)
      : prev.phase;
  const updateAvailable =
    typeof p.update_available === "boolean" ? p.update_available : prev.update_available;
  const latestTag =
    typeof p.latest_tag === "string"
      ? p.latest_tag
      : p.latest_tag === null
        ? undefined
        : prev.latest_tag;
  const latestVersion =
    typeof p.latest_version === "string"
      ? p.latest_version
      : p.latest_version === null
        ? undefined
        : prev.latest_version;
  const bytesDownloaded =
    typeof p.bytes_downloaded === "number" && Number.isFinite(p.bytes_downloaded)
      ? p.bytes_downloaded
      : prev.bytes_downloaded;
  const bytesTotal =
    typeof p.bytes_total === "number" && Number.isFinite(p.bytes_total)
      ? p.bytes_total
      : prev.bytes_total;
  const lastError =
    typeof p.last_error === "string"
      ? p.last_error
      : nextPhase === "error"
        ? prev.last_error
        : undefined;

  return {
    ...prev,
    phase: nextPhase,
    update_available: updateAvailable,
    latest_tag: latestTag,
    latest_version: latestVersion,
    bytes_downloaded: bytesDownloaded,
    bytes_total: bytesTotal,
    last_error: lastError,
  };
}
