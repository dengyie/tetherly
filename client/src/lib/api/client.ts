// Typed client for the /api/v1 contract (ADR-139 §4.2). One method per
// endpoint; pages never build fetch calls themselves. Everything rides on
// the Transport seam so the same methods work under MockTransport tests and
// the Tauri loopback proxy.
import type {
  ActionHistory,
  ActionTriggerReport,
  ActionTriggerRequest,
  Activity,
  AirPlayStartRequest,
  AirPlayStatus,
  AudioAttachRequest,
  AudioDecision,
  AudioDetachRequest,
  AudioPolicyDto,
  AudioPolicyPatch,
  AudioStatus,
  AuditClearReport,
  AuditTrail,
  AutoAcceptPolicyDto,
  AutoAcceptPolicyPatch,
  BlockRequest,
  ClipClearReport,
  ClipContent,
  ClipHistory,
  ClipPolicyDto,
  ClipPolicyPatch,
  ClipStatus,
  ClipSyncReport,
  ClipSyncRequest,
  ClientTransferRequest,
  ConnectRequest,
  Device,
  DevicePatch,
  Diagnostics,
  DialReport,
  DialRequest,
  DisplayAttachRequest,
  DisplayDecision,
  DisplayDetachRequest,
  DisplayVirtualStatus,
  DoctorReport,
  FileDecisionReport,
  FileDecisionRequest,
  FileOffers,
  FileSendReport,
  FileSendRequest,
  GestureMapDto,
  GestureMapPatch,
  HandoffInbox,
  HandoffInboxActionReport,
  HandoffInboxActionRequest,
  HandoffInboxClearReport,
  HandoffPolicyDto,
  HandoffPolicyPatch,
  HandoffSendReport,
  HandoffSendRequest,
  Health,
  HotkeysConfigDto,
  HotkeysConfigPatch,
  HotkeysSuspendReport,
  Inbox,
  InboxOpenReport,
  InboxOpenRequest,
  Input,
  InputAttachRequest,
  InputControl,
  InputJumpReport,
  InputJumpRequest,
  InputLockRequest,
  InputLockStatus,
  InputPolicyDto,
  InputPolicyPatch,
  InputStartRequest,
  InputStatus,
  InputTrace,
  InputTunnelDecision,
  InputTunnelStatus,
  Layout,
  LocalActionRequest,
  LocalActions,
  LogLevel,
  LogLevelRequest,
  LogTail,
  MediaCommandReport,
  MediaCommandRequest,
  MediaPolicyDto,
  MediaPolicyPatch,
  MediaState,
  MessageClearReport,
  MessageHistory,
  MessageSendReport,
  MessageSendRequest,
  NotifyActionReport,
  NotifyCandidates,
  NotifyConfigPatch,
  NotifyConfigReportDto,
  NotifyDismissReport,
  NotifyDismissRequest,
  NotifyIdRequest,
  NotifyOpenReport,
  NotifyOtpReport,
  NotifyReplySendRequest,
  NotifyReplyTakeReport,
  NotifyReplyTakeRequest,
  NotifyTestReportDto,
  NotifyTestRequestDto,
  Outbox,
  OutboxClearReport,
  OutboxResendReport,
  Pairing,
  PeerProfilePatch,
  PeerProfileUpdated,
  PeerTopologies,
  PinGrant,
  RelayConfigPatch,
  RelayStatus,
  RemoteActionRefreshRequest,
  RemoteActions,
  RemoteSessionAudioPatch,
  RemoteSessionAudioStatus,
  RemoteSessionInputReport,
  RemoteSessionInputRequest,
  RemoteSessionPresetRequest,
  RemoteSessionStartRequest,
  RemoteSessionStatus,
  RemoteSessionStopRequest,
  ScreenControl,
  ScreenDisplays,
  ScreenPrivacy,
  ScreenPrivacyPatch,
  ScreenSnapshot,
  ScreenStatus,
  Settings,
  SettingsPatch,
  Shelf,
  ShelfAddReport,
  System,
  Topology,
  TopologyConfigPatch,
  TopologyConfigReport,
  TopologyLayoutPutReport,
  TopologyLayoutPutRequest,
  TopologyLinkReport,
  TopologyLinkRequest,
  TopologyPolicy,
  TopologyPolicyPatch,
  TopologySyncReport,
  TopologyUnlinkReport,
  TopologyUnlinkRequest,
  TrafficTelemetry,
  Transfers,
  UpdateApplyRequest,
  UpdateCheckRequest,
  UpdateConfigPatch,
  UpdateStatus,
} from "./gen/api";
import { copyToClipboard } from "../pairing";
import type { Transport } from "../transport/transport";

export type SysTelemetry = {
  ok: boolean;
  node_name: string;
  device_id: string;
  process: {
    pid: number;
    uptime_secs: number;
    rss_bytes: number;
    virt_bytes: number;
    thread_count: number;
    open_fds: number | null;
    cpu_time_ms: number;
    memory_rss_formatted: string;
    memory_virt_formatted: string;
  };
  host: {
    os: string;
    arch: string;
    num_cpus: number;
    total_memory_bytes: number | null;
    total_memory_formatted: string | null;
  };
  timestamp_ms: number;
};

export type TopologyLinkInput = Omit<TopologyLinkRequest, "replace_other_edges"> & {
  replace_other_edges?: boolean;
};

export class Api {
  constructor(private readonly t: Transport) {}

  // Open to everyone: lets the client tell "daemon down" from "token wrong".
  health(): Promise<Health> {
    return this.t.request("GET", "/api/v1/health");
  }

  system(): Promise<System> {
    return this.t.request("GET", "/api/v1/system");
  }
  restartSystem(body: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    return this.t.request("POST", "/api/v1/system/restart", body);
  }
  shutdownSystem(): Promise<Record<string, unknown>> {
    return this.t.request("POST", "/api/v1/system/shutdown", {});
  }
  updateStatus(): Promise<UpdateStatus> {
    return this.t.request("GET", "/api/v1/system/update");
  }
  patchUpdateConfig(patch: UpdateConfigPatch): Promise<UpdateStatus> {
    return this.t.request("PATCH", "/api/v1/system/update", patch);
  }
  checkUpdate(req: UpdateCheckRequest = {}): Promise<UpdateStatus> {
    return this.t.request("POST", "/api/v1/system/update/check", req);
  }
  applyUpdate(req: UpdateApplyRequest = {}): Promise<UpdateStatus> {
    return this.t.request("POST", "/api/v1/system/update/apply", req);
  }

  devices(): Promise<Device[]> {
    return this.t.request("GET", "/api/v1/devices");
  }
  device(id: string): Promise<Device> {
    return this.t.request("GET", `/api/v1/devices/${encodeURIComponent(id)}`);
  }
  patchDevice(id: string, patch: DevicePatch): Promise<Device> {
    return this.t.request("PATCH", `/api/v1/devices/${encodeURIComponent(id)}`, patch);
  }
  forgetDevice(id: string): Promise<void> {
    return this.t.request("DELETE", `/api/v1/devices/${encodeURIComponent(id)}`);
  }
  connectDevice(id: string, req: ConnectRequest = {}): Promise<void> {
    return this.t.request("POST", `/api/v1/devices/${encodeURIComponent(id)}/connect`, req);
  }
  pingDevice(id: string): Promise<Record<string, unknown>> {
    return this.t.request("POST", `/api/v1/devices/${encodeURIComponent(id)}/ping`, {});
  }
  probeDevice(id: string, req: Record<string, unknown> = {}): Promise<Record<string, unknown>> {
    return this.t.request("POST", `/api/v1/devices/${encodeURIComponent(id)}/probe`, req);
  }
  blockDevice(id: string, req: BlockRequest = {}): Promise<void> {
    return this.t.request("POST", `/api/v1/devices/${encodeURIComponent(id)}/block`, req);
  }
  unblockDevice(id: string): Promise<void> {
    return this.t.request("DELETE", `/api/v1/devices/${encodeURIComponent(id)}/block`);
  }
  disconnectDevice(id: string): Promise<void> {
    return this.t.request("POST", `/api/v1/devices/${encodeURIComponent(id)}/disconnect`);
  }

  // Layout / topology: reads are store-driven (`layout.changed` follows every
  // topology write, apiv1/project.rs), writes go through these.
  layout(): Promise<Layout> {
    return this.t.request("GET", "/api/v1/layout");
  }
  topology(): Promise<Topology> {
    return this.t.request("GET", "/api/v1/topology");
  }
  peerTopologies(): Promise<PeerTopologies> {
    return this.t.request("GET", "/api/v1/topology/peers");
  }
  topologyPolicy(): Promise<TopologyPolicy> {
    return this.t.request("GET", "/api/v1/topology/policy");
  }
  linkEdge(req: TopologyLinkInput): Promise<TopologyLinkReport> {
    return this.t.request("POST", "/api/v1/topology/links", req);
  }
  putTopologyLayout(body: TopologyLayoutPutRequest): Promise<TopologyLayoutPutReport> {
    return this.t.request("PUT", "/api/v1/topology/layout", body);
  }
  unlinkEdge(req: TopologyUnlinkRequest): Promise<TopologyUnlinkReport> {
    return this.t.request("POST", "/api/v1/topology/unlinks", req);
  }
  syncTopology(): Promise<TopologySyncReport> {
    return this.t.request("POST", "/api/v1/topology/sync");
  }
  patchTopologyConfig(patch: TopologyConfigPatch): Promise<TopologyConfigReport> {
    return this.t.request("PATCH", "/api/v1/topology/config", patch);
  }
  patchTopologyPolicy(patch: TopologyPolicyPatch): Promise<TopologyPolicy> {
    return this.t.request("PATCH", "/api/v1/topology/policy", patch);
  }

  pairing(): Promise<Pairing> {
    return this.t.request("GET", "/api/v1/pairing");
  }
  pin(): Promise<PinGrant> {
    return this.t.request("GET", "/api/v1/pairing/pin");
  }
  rotatePin(): Promise<PinGrant> {
    return this.t.request("POST", "/api/v1/pairing/pin/rotate");
  }
  revokePin(): Promise<void> {
    return this.t.request("DELETE", "/api/v1/pairing/pin");
  }
  dial(req: DialRequest): Promise<DialReport> {
    return this.t.request("POST", "/api/v1/pairing/dial", req);
  }

  relayStatus(): Promise<RelayStatus> {
    return this.t.request("GET", "/api/v1/relay");
  }
  patchRelay(body: RelayConfigPatch): Promise<RelayStatus> {
    return this.t.request("PATCH", "/api/v1/relay", body);
  }

  airplayStatus(): Promise<AirPlayStatus> {
    return this.t.request("GET", "/api/v1/airplay");
  }
  startAirplay(body: AirPlayStartRequest = {}): Promise<AirPlayStatus> {
    return this.t.request("POST", "/api/v1/airplay/start", body);
  }
  stopAirplay(): Promise<AirPlayStatus> {
    return this.t.request("POST", "/api/v1/airplay/stop", {});
  }

  input(): Promise<Input | InputStatus> {
    return this.t.request("GET", "/api/v1/input");
  }
  inputStatus(): Promise<InputStatus> {
    return this.t.request("GET", "/api/v1/input");
  }
  inputTrace(): Promise<InputTrace> {
    return this.t.request("GET", "/api/v1/input/trace");
  }
  startInput(req: InputStartRequest = {}): Promise<InputControl> {
    return this.t.request("POST", "/api/v1/input/start", req);
  }
  stopInput(): Promise<InputControl> {
    return this.t.request("POST", "/api/v1/input/stop", {});
  }
  inputTunnel(): Promise<InputTunnelStatus> {
    return this.t.request("GET", "/api/v1/input/tunnel");
  }
  attachInput(req: InputAttachRequest): Promise<InputTunnelDecision> {
    return this.t.request("POST", "/api/v1/input/tunnel/attach", req);
  }
  releaseInput(): Promise<void> {
    return this.t.request("POST", "/api/v1/input/release");
  }
  inputPolicy(): Promise<InputPolicyDto> {
    return this.t.request("GET", "/api/v1/input/policy");
  }
  patchInputPolicy(patch: InputPolicyPatch): Promise<InputPolicyDto> {
    return this.t.request("PATCH", "/api/v1/input/policy", patch);
  }
  inputLockStatus(): Promise<InputLockStatus> {
    return this.t.request("GET", "/api/v1/input/lock");
  }
  setInputLock(req: InputLockRequest): Promise<InputLockStatus> {
    return this.t.request("POST", "/api/v1/input/lock", req);
  }
  jumpInput(req: InputJumpRequest): Promise<InputJumpReport> {
    return this.t.request("POST", "/api/v1/input/jump", req);
  }
  hotkeys(): Promise<HotkeysConfigDto> {
    return this.t.request("GET", "/api/v1/input/hotkeys");
  }
  patchHotkeys(patch: HotkeysConfigPatch): Promise<HotkeysConfigDto> {
    return this.t.request("PATCH", "/api/v1/input/hotkeys", patch);
  }
  suspendHotkeys(suspend_ms: number): Promise<HotkeysSuspendReport> {
    return this.t.request("POST", "/api/v1/input/hotkeys/suspend", { suspend_ms });
  }
  gestureMap(): Promise<GestureMapDto> {
    return this.t.request("GET", "/api/v1/input/gesture");
  }
  patchGestureMap(patch: GestureMapPatch): Promise<GestureMapDto> {
    return this.t.request("PATCH", "/api/v1/input/gesture", patch);
  }

  remoteSession(): Promise<RemoteSessionStatus> {
    return this.t.request("GET", "/api/v1/remote/session");
  }
  startRemoteSession(req: RemoteSessionStartRequest): Promise<RemoteSessionStatus> {
    return this.t.request("POST", "/api/v1/remote/session/start", req);
  }
  stopRemoteSession(req: RemoteSessionStopRequest = {}): Promise<RemoteSessionStatus> {
    return this.t.request("POST", "/api/v1/remote/session/stop", req);
  }
  patchRemotePreset(req: RemoteSessionPresetRequest): Promise<RemoteSessionStatus> {
    return this.t.request("PATCH", "/api/v1/remote/session/preset", req);
  }
  sendRemoteInput(req: RemoteSessionInputRequest): Promise<RemoteSessionInputReport> {
    return this.t.request("POST", "/api/v1/remote/session/input", req);
  }
  getRemoteSessionAudio(): Promise<RemoteSessionAudioStatus> {
    return this.t.request("GET", "/api/v1/remote/session/audio");
  }
  patchRemoteSessionAudio(patch: RemoteSessionAudioPatch): Promise<RemoteSessionAudioStatus> {
    return this.t.request("PATCH", "/api/v1/remote/session/audio", patch);
  }
  fetchScreenFrame(afterSeq: number, timeoutMs = 200, signal?: AbortSignal): Promise<Uint8Array | null> {
    return this.t.fetchFrame ? this.t.fetchFrame(afterSeq, timeoutMs, signal) : Promise.resolve(null);
  }
  fetchScreenH264Frame(afterSeq: number, timeoutMs = 200, signal?: AbortSignal): Promise<ArrayBuffer | null> {
    return this.t.fetchH264Frame
      ? this.t.fetchH264Frame(afterSeq, timeoutMs, signal)
      : Promise.resolve(null);
  }
  screenStatus(): Promise<ScreenStatus> {
    return this.t.request("GET", "/api/v1/screen");
  }
  screenDisplays(): Promise<ScreenDisplays> {
    return this.t.request("GET", "/api/v1/screen/displays");
  }
  screenSwitchDisplay(display_id: number): Promise<ScreenDisplays> {
    return this.t.request("POST", "/api/v1/screen/switch", { display_id });
  }
  screenKeyframe(): Promise<ScreenControl> {
    return this.t.request("POST", "/api/v1/screen/keyframe", {});
  }
  screenSnapshot(format: "png" | "bmp_base64" = "png"): Promise<ScreenSnapshot> {
    const q = format === "png" ? "?format=png" : "";
    return this.t.request("GET", `/api/v1/screen/snapshot${q}`);
  }
  screenPrivacy(): Promise<ScreenPrivacy> {
    return this.t.request("GET", "/api/v1/screen/privacy");
  }
  patchScreenPrivacy(patch: ScreenPrivacyPatch): Promise<ScreenPrivacy> {
    return this.t.request("PATCH", "/api/v1/screen/privacy", patch);
  }
  virtualDisplayStatus(): Promise<DisplayVirtualStatus> {
    return this.t.request("GET", "/api/v1/display/virtual");
  }
  attachVirtualDisplay(req: DisplayAttachRequest = {}): Promise<DisplayDecision> {
    return this.t.request("POST", "/api/v1/display/virtual/attach", req);
  }
  detachVirtualDisplay(req: DisplayDetachRequest = {}): Promise<DisplayDecision> {
    return this.t.request("POST", "/api/v1/display/virtual/detach", req);
  }
  localActions(): Promise<LocalActions> {
    return this.t.request("GET", "/api/v1/action/local");
  }
  addLocalAction(req: LocalActionRequest): Promise<LocalActions> {
    return this.t.request("POST", "/api/v1/action/local", req);
  }
  removeLocalAction(id: string): Promise<LocalActions> {
    return this.t.request("DELETE", `/api/v1/action/local/${encodeURIComponent(id)}`);
  }
  remoteActions(peer: string): Promise<RemoteActions> {
    return this.t.request("GET", `/api/v1/action/remote?peer=${encodeURIComponent(peer)}`);
  }
  refreshRemoteActions(req: RemoteActionRefreshRequest): Promise<RemoteActions> {
    return this.t.request("POST", "/api/v1/action/remote/refresh", req);
  }
  triggerRemoteAction(req: ActionTriggerRequest): Promise<ActionTriggerReport> {
    return this.t.request("POST", "/api/v1/action/trigger", req);
  }
  actionHistory(): Promise<ActionHistory> {
    return this.t.request("GET", "/api/v1/action/history");
  }
  audioStatus(): Promise<AudioStatus> {
    return this.t.request("GET", "/api/v1/audio");
  }
  audioAttach(req: AudioAttachRequest = {}): Promise<AudioDecision> {
    return this.t.request("POST", "/api/v1/audio/attach", req);
  }
  audioDetach(req: AudioDetachRequest = {}): Promise<AudioDecision> {
    return this.t.request("POST", "/api/v1/audio/detach", req);
  }
  audioPolicy(): Promise<AudioPolicyDto> {
    return this.t.request("GET", "/api/v1/audio/policy");
  }
  patchAudioPolicy(patch: AudioPolicyPatch): Promise<AudioPolicyDto> {
    return this.t.request("PATCH", "/api/v1/audio/policy", patch);
  }
  patchProfile(id: string, patch: Partial<PeerProfilePatch>): Promise<PeerProfileUpdated> {
    return this.t.request("PATCH", `/api/v1/profiles/${encodeURIComponent(id)}`, patch);
  }

  transfers(): Promise<Transfers> {
    return this.t.request("GET", "/api/v1/transfers");
  }
  sendFile(req: FileSendRequest): Promise<FileSendReport> {
    return this.t.request("POST", "/api/v1/transfers", req);
  }
  sendClientFile(req: ClientTransferRequest): Promise<FileSendReport> {
    return this.t.request("POST", "/api/v1/transfers/client", req);
  }
  cancelTransfer(id: string): Promise<Transfers> {
    return this.t.request("POST", `/api/v1/transfers/${encodeURIComponent(id)}/cancel`);
  }
  clearTransfers(): Promise<Transfers> {
    return this.t.request("DELETE", "/api/v1/transfers");
  }
  offers(): Promise<FileOffers> {
    return this.t.request("GET", "/api/v1/offers");
  }
  acceptOffer(req: FileDecisionRequest): Promise<FileDecisionReport> {
    return this.t.request("POST", "/api/v1/offers/accept", req);
  }
  rejectOffer(req: FileDecisionRequest): Promise<FileDecisionReport> {
    return this.t.request("POST", "/api/v1/offers/reject", req);
  }
  outbox(): Promise<Outbox> {
    return this.t.request("GET", "/api/v1/outbox");
  }
  clearOutbox(): Promise<OutboxClearReport> {
    return this.t.request("DELETE", "/api/v1/outbox");
  }
  resendOutbox(id: string): Promise<OutboxResendReport> {
    return this.t.request("POST", `/api/v1/outbox/${encodeURIComponent(id)}/resend`, {});
  }

  shelf(): Promise<Shelf> {
    return this.t.request("GET", "/api/v1/shelf");
  }
  addShelf(paths: string[]): Promise<ShelfAddReport> {
    return this.t.request("POST", "/api/v1/shelf", { paths });
  }
  removeShelf(id: string): Promise<void> {
    return this.t.request("DELETE", `/api/v1/shelf/${encodeURIComponent(id)}`);
  }
  fetchShelf(owner: string, id: string): Promise<{ requested: boolean }> {
    return this.t.request(
      "POST",
      `/api/v1/shelf/${encodeURIComponent(owner)}/${encodeURIComponent(id)}/fetch`,
    );
  }

  inbox(search?: string, limit?: number): Promise<Inbox> {
    const q = new URLSearchParams();
    if (search) q.set("search", search);
    if (limit !== undefined) q.set("limit", String(limit));
    const qs = q.toString();
    return this.t.request("GET", qs ? `/api/v1/inbox?${qs}` : "/api/v1/inbox");
  }
  openInboxFile(name: string, req: InboxOpenRequest = { name }): Promise<void> {
    return this.t.request("POST", `/api/v1/inbox/${encodeURIComponent(name)}/open`, req);
  }
  openInboxDir(): Promise<InboxOpenReport> {
    return this.t.request("POST", "/api/v1/inbox", {});
  }
  inboxContentUrl(name: string): string {
    return `/api/v1/inbox/${encodeURIComponent(name)}/content`;
  }
  deleteInboxFile(name: string): Promise<Inbox> {
    return this.t.request("DELETE", `/api/v1/inbox/${encodeURIComponent(name)}`);
  }
  clearInbox(): Promise<Inbox> {
    return this.t.request("DELETE", "/api/v1/inbox");
  }

  autoAcceptPolicy(): Promise<AutoAcceptPolicyDto> {
    return this.t.request("GET", "/api/v1/policy/auto-accept");
  }
  patchAutoAcceptPolicy(patch: Partial<AutoAcceptPolicyPatch>): Promise<AutoAcceptPolicyDto> {
    return this.t.request("PATCH", "/api/v1/policy/auto-accept", patch);
  }

  settings(): Promise<Settings> {
    return this.t.request("GET", "/api/v1/settings");
  }
  activity(): Promise<Activity> {
    return this.t.request("GET", "/api/v1/activity");
  }
  patchSettings(patch: SettingsPatch): Promise<Settings> {
    return this.t.request("PATCH", "/api/v1/settings", patch);
  }

  clip(): Promise<ClipContent> {
    return this.t.request("GET", "/api/v1/clip");
  }
  clipStatus(): Promise<ClipStatus> {
    return this.t.request("GET", "/api/v1/clip/status");
  }
  clipHistory(): Promise<ClipHistory> {
    return this.t.request("GET", "/api/v1/clip/history");
  }
  clearClip(): Promise<ClipClearReport> {
    return this.t.request("DELETE", "/api/v1/clip");
  }
  syncClip(req: ClipSyncRequest = {}): Promise<ClipSyncReport> {
    return this.t.request("POST", "/api/v1/clip/sync", req);
  }
  clipPolicy(): Promise<ClipPolicyDto> {
    return this.t.request("GET", "/api/v1/clip/policy");
  }
  patchClipPolicy(patch: ClipPolicyPatch): Promise<ClipPolicyDto> {
    return this.t.request("PATCH", "/api/v1/clip/policy", patch);
  }

  messages(): Promise<MessageHistory> {
    return this.t.request("GET", "/api/v1/messages");
  }
  sendMessage(req: MessageSendRequest): Promise<MessageSendReport> {
    return this.t.request("POST", "/api/v1/messages", req);
  }
  clearMessages(): Promise<MessageClearReport> {
    return this.t.request("DELETE", "/api/v1/messages", {});
  }

  handoffInbox(status?: string): Promise<HandoffInbox> {
    const q = new URLSearchParams();
    if (status?.trim()) q.set("status", status.trim());
    const qs = q.toString();
    return this.t.request("GET", qs ? `/api/v1/handoff/inbox?${qs}` : "/api/v1/handoff/inbox");
  }
  handoffPolicy(): Promise<HandoffPolicyDto> {
    return this.t.request("GET", "/api/v1/handoff/policy");
  }
  patchHandoffPolicy(patch: HandoffPolicyPatch): Promise<HandoffPolicyDto> {
    return this.t.request("PATCH", "/api/v1/handoff/policy", patch);
  }
  sendHandoff(req: HandoffSendRequest): Promise<HandoffSendReport> {
    return this.t.request("POST", "/api/v1/handoff/send", req);
  }
  openHandoff(req: HandoffInboxActionRequest): Promise<HandoffInboxActionReport> {
    return this.t.request("POST", "/api/v1/handoff/inbox/open", req);
  }
  dismissHandoff(req: HandoffInboxActionRequest): Promise<HandoffInboxActionReport> {
    return this.t.request("POST", "/api/v1/handoff/inbox/dismiss", req);
  }
  clearHandoffInbox(): Promise<HandoffInboxClearReport> {
    return this.t.request("DELETE", "/api/v1/handoff/inbox");
  }

  notifyCandidates(): Promise<NotifyCandidates> {
    return this.t.request("GET", "/api/v1/notify/candidates");
  }
  notifyOtp(req: NotifyIdRequest): Promise<NotifyOtpReport> {
    return this.t.request("POST", "/api/v1/notify/otp", req);
  }
  copyNotify(req: NotifyIdRequest): Promise<NotifyActionReport> {
    return this.t.request("POST", "/api/v1/notify/copies", req);
  }
  openNotify(req: NotifyIdRequest): Promise<NotifyOpenReport> {
    return this.t.request("POST", "/api/v1/notify/open", req);
  }
  insertNotify(req: NotifyIdRequest): Promise<NotifyActionReport> {
    return this.t.request("POST", "/api/v1/notify/insertions", req);
  }
  sendReply(req: NotifyReplySendRequest): Promise<NotifyActionReport> {
    return this.t.request("POST", "/api/v1/replies", req);
  }
  takeReply(req: NotifyReplyTakeRequest): Promise<NotifyReplyTakeReport> {
    return this.t.request("POST", "/api/v1/replies/take", req);
  }
  async copyLatestOtp(candidateId?: string): Promise<NotifyActionReport> {
    let targetId = candidateId?.trim();
    if (!targetId) {
      const list = await this.notifyCandidates();
      const otpCandidates = (list?.candidates ?? []).filter((c) => c.has_otp);
      otpCandidates.sort((a, b) => (b.created_ms ?? 0) - (a.created_ms ?? 0));
      targetId = otpCandidates[0]?.id;
    }
    if (!targetId) {
      throw new Error("暂无可复制的验证码候选");
    }
    try {
      const res = await this.copyNotify({ id: targetId });
      if (res?.ok !== false) {
        return res;
      }
    } catch (copyErr) {
      try {
        const otpReport = await this.notifyOtp({ id: targetId });
        if (otpReport?.otp && (await copyToClipboard(otpReport.otp))) {
          return { ok: true };
        }
      } catch {
        // Fall through to rethrow the primary error.
      }
      throw copyErr;
    }
    const otpReport = await this.notifyOtp({ id: targetId });
    if (otpReport?.otp && (await copyToClipboard(otpReport.otp))) {
      return { ok: true };
    }
    return { ok: false };
  }
  dismissNotify(req: NotifyDismissRequest): Promise<NotifyDismissReport> {
    return this.t.request("POST", "/api/v1/notify/dismissals", req);
  }
  notifyConfig(): Promise<NotifyConfigReportDto> {
    return this.t.request("GET", "/api/v1/notify/config");
  }
  patchNotifyConfig(patch: NotifyConfigPatch): Promise<NotifyConfigReportDto> {
    return this.t.request("PATCH", "/api/v1/notify/config", patch);
  }
  testNotify(req: NotifyTestRequestDto = {}): Promise<NotifyTestReportDto> {
    return this.t.request("POST", "/api/v1/notify/test", req);
  }

  diagnostics(): Promise<Diagnostics> {
    return this.t.request("GET", "/api/v1/diagnostics");
  }
  doctor(): Promise<DoctorReport> {
    return this.t.request("GET", "/api/v1/doctor");
  }
  logs(lines = 200): Promise<LogTail> {
    return this.t.request("GET", `/api/v1/diagnostics/logs?tail=${lines}`);
  }
  setLogLevel(req: LogLevelRequest): Promise<LogLevel> {
    return this.t.request("PATCH", "/api/v1/diagnostics/log-level", req);
  }
  sysTelemetry(): Promise<SysTelemetry> {
    return this.t.request("GET", "/api/v1/diagnostics/sys");
  }
  trafficMetrics(): Promise<TrafficTelemetry> {
    return this.t.request("GET", "/api/v1/diagnostics/metrics");
  }
  resetTrafficMetrics(): Promise<TrafficTelemetry> {
    return this.t.request("PATCH", "/api/v1/diagnostics/metrics", {});
  }
  mediaState(peer?: string): Promise<MediaState> {
    const q = new URLSearchParams();
    if (peer?.trim()) q.set("peer", peer.trim());
    const qs = q.toString();
    return this.t.request("GET", qs ? `/api/v1/media/state?${qs}` : "/api/v1/media/state");
  }
  sendMediaCommand(req: MediaCommandRequest): Promise<MediaCommandReport> {
    return this.t.request("POST", "/api/v1/media/command", req);
  }
  mediaPolicy(): Promise<MediaPolicyDto> {
    return this.t.request("GET", "/api/v1/media/policy");
  }
  patchMediaPolicy(patch: MediaPolicyPatch): Promise<MediaPolicyDto> {
    return this.t.request("PATCH", "/api/v1/media/policy", patch);
  }
  audit(limit = 100): Promise<AuditTrail> {
    return this.t.request("GET", `/api/v1/audit?limit=${limit}`);
  }
  clearAudit(): Promise<AuditClearReport> {
    return this.t.request("DELETE", "/api/v1/audit", {});
  }
}
