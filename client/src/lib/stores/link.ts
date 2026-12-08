import { writable } from "svelte/store";
import { listenLinkDetail, type LinkDetail } from "../shell/bridge";
import type { LinkState } from "../transport/transport";
import { lastSeq, linkState } from "./connection";

export { lastSeq, linkState };

export const linkDetail = writable<LinkDetail | null>(null);

export function subscribeLinkDetail(): () => void {
  return listenLinkDetail((detail) => {
    linkDetail.set(detail);
  });
}

export function formatOfflineReason(detail: LinkDetail | null | undefined, state: LinkState = "offline"): string {
  if (state === "resyncing") {
    return "SSE 连接正在补全断线期间的增量事件。";
  }
  if (state === "connecting") {
    return "正在建立与本机 Daemon 的本地连接…";
  }
  const errSuffix = detail?.last_error ? `（${detail.last_error}）` : "";
  switch (detail?.reason) {
    case "refused":
      return `后台 Daemon 服务未运行或拒绝了本地连接${errSuffix}。`;
    case "auth_failed":
      return `本地 API 鉴权令牌校验失败，Daemon 可能已重启并轮换了令牌${errSuffix}。`;
    case "timed_out":
      return `后台 Daemon 响应超时，服务可能处于高负载或挂起状态${errSuffix}。`;
    case "disconnected":
      return `与后台 Daemon 的实时事件流意外断开${errSuffix}。`;
    default:
      return detail?.last_error
        ? `与本机 Daemon 的连接已断开（${detail.last_error}）。`
        : "控制面暂不可用，可尝试重启后台服务或立即重连。";
  }
}
