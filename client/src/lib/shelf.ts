// v0.2.89 共享架 (shelf): registering a file only records its path/size/mtime;
// bytes move when another device fetches it. Two small seams live here so
// the Transfers page stays declarative and both are unit-testable.
export { listenFileDrops, type DropPosition } from "./shell/bridge";

/** The shelf view must be refetched: the daemon invalidated it, or the
 * stream (re)connected (a snapshot), after which nothing was missed. */
export function isShelfInvalidation(ev: { type: string; data: unknown }): boolean {
  if (ev.type === "snapshot") return true;
  if (ev.type !== "invalidated") return false;
  const topic = (ev.data as { topic?: unknown } | null)?.topic;
  return topic === "shelf";
}
