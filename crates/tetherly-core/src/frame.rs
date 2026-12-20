// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::error::CoreError;
use serde::{Deserialize, Serialize};

/// Bytes [`InnerFrame::encode`] prepends to every payload: `ty u16 | flags u16 |
/// msg_id u64`.
pub const INNER_HEADER: usize = 12;

/// One Noise transport message is capped at 65535 bytes (`snow`), and the
/// 16-byte AEAD tag rides inside that budget, so the transport refuses any
/// plaintext above `65535 - 16`. The 12-byte inner header is part of that
/// plaintext. The largest payload an inner frame can carry and still encrypt
/// in a single transport message is therefore `65535 - 16 - 12`. This is the
/// single source of that budget — measured in
/// `tetherly-crypto/tests/limits.rs` — so no frame layer can drift above it
/// and hand the transport a plaintext it cannot encrypt.
pub const NOISE_MESSAGE_MAX: usize = 65_535;
pub const INNER_PAYLOAD_MAX: usize = NOISE_MESSAGE_MAX - 16 - INNER_HEADER;

pub const FILE_FRAME_MAX: usize = 256 * 1024;
pub const FLAG_MUST_UNDERSTAND: u16 = 0x0001;

pub const TYPE_PING: u16 = 0x0001;
pub const TYPE_PONG: u16 = 0x0002;
pub const TYPE_CAPS_UPDATE: u16 = 0x00F0;
pub const TYPE_NOTIFY_PUSH: u16 = 0x0101;
pub const TYPE_NOTIFY_DISMISS: u16 = 0x0102;
pub const TYPE_NOTIFY_REPLY: u16 = 0x0103;
pub const TYPE_CLIP_SET: u16 = 0x0201;
pub const TYPE_TEXT_MESSAGE: u16 = 0x0202;
pub const TYPE_RESOURCE_HANDOFF: u16 = 0x0203;
pub const TYPE_MEDIA_COMMAND: u16 = 0x0204;
pub const TYPE_MEDIA_STATE: u16 = 0x0205;
pub const TYPE_BATTERY_STATE: u16 = 0x0206;
pub const TYPE_LOCATE_REQUEST: u16 = 0x0207;
pub const TYPE_LOCATE_STOP: u16 = 0x0208;
pub const TYPE_ACTION_LIST_REQ: u16 = 0x0209;
pub const TYPE_ACTION_LIST_RESP: u16 = 0x020A;
pub const TYPE_ACTION_TRIGGER: u16 = 0x020B;
pub const TYPE_ACTION_RESULT: u16 = 0x020C;
pub const TYPE_FOCUS_STATE: u16 = 0x020D;
pub const TYPE_FOCUS_SYNC_REQ: u16 = 0x020E;
pub const TYPE_TOPOLOGY_STATE: u16 = 0x020F;
pub const TYPE_TOPOLOGY_SYNC_REQ: u16 = 0x0210;
pub const TYPE_INPUT_TUNNEL_REQUEST: u16 = 0x0211;
pub const TYPE_INPUT_TUNNEL_RESP: u16 = 0x0212;
pub const TYPE_INPUT_TUNNEL_RELEASE: u16 = 0x0213;
pub const TYPE_INPUT_TUNNEL_HEARTBEAT: u16 = 0x0214;
pub const TYPE_VIRTUAL_DISPLAY_ANNOUNCE: u16 = 0x0215;
pub const TYPE_VIRTUAL_DISPLAY_ATTACH: u16 = 0x0216;
pub const TYPE_VIRTUAL_DISPLAY_DETACH: u16 = 0x0217;
pub const TYPE_VIRTUAL_DISPLAY_FRAME_ACK: u16 = 0x0218;
pub const TYPE_AUDIO_ROUTING_ANNOUNCE: u16 = 0x0219;
pub const TYPE_AUDIO_ROUTING_ATTACH: u16 = 0x021A;
pub const TYPE_AUDIO_ROUTING_DETACH: u16 = 0x021B;
pub const TYPE_AUDIO_ROUTING_CHUNK: u16 = 0x021C;
pub const TYPE_CAMERA_ANNOUNCE: u16 = 0x021D;
pub const TYPE_CAMERA_ATTACH: u16 = 0x021E;
pub const TYPE_CAMERA_DETACH: u16 = 0x021F;
pub const TYPE_CAMERA_FRAME_CHUNK: u16 = 0x0220;
pub const TYPE_MIC_ANNOUNCE: u16 = 0x0221;
pub const TYPE_MIC_ATTACH: u16 = 0x0222;
pub const TYPE_MIC_DETACH: u16 = 0x0223;
pub const TYPE_MIC_AUDIO_CHUNK: u16 = 0x0224;
pub const TYPE_BENCH_REQUEST: u16 = 0x0225;
pub const TYPE_BENCH_ACCEPT: u16 = 0x0226;
pub const TYPE_BENCH_DATA: u16 = 0x0227;
pub const TYPE_BENCH_REPORT: u16 = 0x0228;
pub const TYPE_REMOTE_SESSION_REQUEST: u16 = 0x0229;
pub const TYPE_REMOTE_SESSION_RESP: u16 = 0x022A;
pub const TYPE_REMOTE_SESSION_CLOSE: u16 = 0x022B;
pub const TYPE_FILE_OFFER: u16 = 0x0301;
pub const TYPE_FILE_ACCEPT: u16 = 0x0302;
pub const TYPE_FILE_REJECT: u16 = 0x0303;
pub const TYPE_FILE_DONE: u16 = 0x0304;
pub const TYPE_DRAG_CONTROL: u16 = 0x0305;
/// v0.2.89 shared shelf catalog / fetch (`crate::shelf::ShelfMsg`).
pub const TYPE_SHELF: u16 = 0x0306;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InnerFrame {
    pub ty: u16,
    pub flags: u16,
    /// Monotonic per Noise session. Assigned by the sender.
    pub msg_id: u64,
    pub payload: Vec<u8>,
}

impl InnerFrame {
    pub fn new(ty: u16, payload: Vec<u8>) -> Result<Self, CoreError> {
        if payload.len() > INNER_PAYLOAD_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        Ok(Self {
            ty,
            flags: 0,
            msg_id: 0,
            payload,
        })
    }

    pub fn encode(&self) -> Result<Vec<u8>, CoreError> {
        if self.payload.len() > INNER_PAYLOAD_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        let mut out = Vec::with_capacity(INNER_HEADER + self.payload.len());
        out.extend_from_slice(&self.ty.to_be_bytes());
        out.extend_from_slice(&self.flags.to_be_bytes());
        out.extend_from_slice(&self.msg_id.to_be_bytes());
        out.extend_from_slice(&self.payload);
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, CoreError> {
        if bytes.len() < INNER_HEADER {
            return Err(CoreError::TruncatedFrame);
        }
        let ty = u16::from_be_bytes([bytes[0], bytes[1]]);
        let flags = u16::from_be_bytes([bytes[2], bytes[3]]);
        let msg_id = u64::from_be_bytes(
            bytes[4..12]
                .try_into()
                .map_err(|_| CoreError::TruncatedFrame)?,
        );
        let payload = bytes[INNER_HEADER..].to_vec();
        if payload.len() > INNER_PAYLOAD_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        if flags & FLAG_MUST_UNDERSTAND != 0
            && !is_known_type(ty)
            && !crate::input::is_input_type(ty)
            && !crate::screen::is_screen_type(ty)
        {
            return Err(CoreError::MustUnderstand(ty));
        }
        Ok(Self {
            ty,
            flags,
            msg_id,
            payload,
        })
    }
}

pub fn is_known_type(ty: u16) -> bool {
    matches!(
        ty,
        TYPE_PING
            | TYPE_PONG
            | TYPE_CAPS_UPDATE
            | TYPE_NOTIFY_PUSH
            | TYPE_NOTIFY_DISMISS
            | TYPE_NOTIFY_REPLY
            | TYPE_CLIP_SET
            | TYPE_TEXT_MESSAGE
            | TYPE_RESOURCE_HANDOFF
            | TYPE_MEDIA_COMMAND
            | TYPE_MEDIA_STATE
            | TYPE_BATTERY_STATE
            | TYPE_LOCATE_REQUEST
            | TYPE_LOCATE_STOP
            | TYPE_ACTION_LIST_REQ
            | TYPE_ACTION_LIST_RESP
            | TYPE_ACTION_TRIGGER
            | TYPE_ACTION_RESULT
            | TYPE_FOCUS_STATE
            | TYPE_FOCUS_SYNC_REQ
            | TYPE_TOPOLOGY_STATE
            | TYPE_TOPOLOGY_SYNC_REQ
            | TYPE_INPUT_TUNNEL_REQUEST
            | TYPE_INPUT_TUNNEL_RESP
            | TYPE_INPUT_TUNNEL_RELEASE
            | TYPE_INPUT_TUNNEL_HEARTBEAT
            | TYPE_VIRTUAL_DISPLAY_ANNOUNCE
            | TYPE_VIRTUAL_DISPLAY_ATTACH
            | TYPE_VIRTUAL_DISPLAY_DETACH
            | TYPE_VIRTUAL_DISPLAY_FRAME_ACK
            | TYPE_AUDIO_ROUTING_ANNOUNCE
            | TYPE_AUDIO_ROUTING_ATTACH
            | TYPE_AUDIO_ROUTING_DETACH
            | TYPE_AUDIO_ROUTING_CHUNK
            | TYPE_CAMERA_ANNOUNCE
            | TYPE_CAMERA_ATTACH
            | TYPE_CAMERA_DETACH
            | TYPE_CAMERA_FRAME_CHUNK
            | TYPE_MIC_ANNOUNCE
            | TYPE_MIC_ATTACH
            | TYPE_MIC_DETACH
            | TYPE_MIC_AUDIO_CHUNK
            | TYPE_BENCH_REQUEST
            | TYPE_BENCH_ACCEPT
            | TYPE_BENCH_DATA
            | TYPE_BENCH_REPORT
            | TYPE_REMOTE_SESSION_REQUEST
            | TYPE_REMOTE_SESSION_RESP
            | TYPE_REMOTE_SESSION_CLOSE
            | TYPE_FILE_OFFER
            | TYPE_FILE_ACCEPT
            | TYPE_FILE_REJECT
            | TYPE_FILE_DONE
            | TYPE_DRAG_CONTROL
            | TYPE_SHELF
    )
}

pub fn ping(unix_ms: u64) -> InnerFrame {
    InnerFrame {
        ty: TYPE_PING,
        flags: 0,
        msg_id: 0,
        payload: unix_ms.to_be_bytes().to_vec(),
    }
}

pub fn pong(unix_ms: u64) -> InnerFrame {
    InnerFrame {
        ty: TYPE_PONG,
        flags: 0,
        msg_id: 0,
        payload: unix_ms.to_be_bytes().to_vec(),
    }
}

pub fn decode_unix_ms(payload: &[u8]) -> Option<u64> {
    if payload.len() != 8 {
        return None;
    }
    let mut buf = [0u8; 8];
    buf.copy_from_slice(payload);
    Some(u64::from_be_bytes(buf))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyPush {
    pub uid: String,
    pub app_id: String,
    pub app_name: String,
    pub title: String,
    pub body: String,
    pub ts: u64,
    #[serde(default)]
    pub actions: Vec<String>,
}

/// Notification text cap, shared by the title/body of a push and the text of a
/// reply. Bounded well under the 64 KiB inner payload limit.
pub const NOTIFY_TEXT_MAX: usize = 4 * 1024;

impl NotifyPush {
    pub fn truncate(mut self) -> Self {
        truncate_utf8(&mut self.title, NOTIFY_TEXT_MAX);
        truncate_utf8(&mut self.body, NOTIFY_TEXT_MAX);
        self.actions.retain(|a| a != "url" && !a.contains("://"));
        self
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_NOTIFY_PUSH, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        let parsed: Self = serde_json::from_slice(payload)?;
        Ok(parsed.truncate())
    }
}

pub const CLIP_TEXT_MAX: usize = 1024 * 1024;
pub const CANDIDATE_TTL_MS: u64 = 120_000;
pub const CLIPBOARD_OTP_CLEAR_MS: u64 = 60_000;
pub const FILE_TOKEN_TTL_MS: u64 = 60_000;
/// File data chunk size shared by the sender and the resume planner. A resumed
/// transfer restarts at a multiple of this, so a persisted partial is always
/// truncatable back to a chunk boundary.
pub const FILE_CHUNK: usize = 64 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyDismiss {
    pub uid: String,
    pub app_id: String,
}

impl NotifyDismiss {
    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_NOTIFY_DISMISS, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        Ok(serde_json::from_slice(payload)?)
    }
}

/// A reply typed on the desktop and delivered back to the phone so it can be
/// sent from the notification in place (quick reply). `text` is user content:
/// it is surfaced to the local UI but never written to tracing, the same rule
/// the notification body follows.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NotifyReply {
    pub uid: String,
    pub app_id: String,
    pub text: String,
}

impl NotifyReply {
    pub fn truncate(mut self) -> Self {
        truncate_utf8(&mut self.text, NOTIFY_TEXT_MAX);
        self
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_NOTIFY_REPLY, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        let parsed: Self = serde_json::from_slice(payload)?;
        Ok(parsed.truncate())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ClipSet {
    pub mime: String,
    pub text: Option<String>,
    pub blob_ref: Option<String>,
    pub clip_seq: u64,
    pub hash: String,
}

impl ClipSet {
    pub fn text(clip_seq: u64, text: impl Into<String>) -> Result<Self, CoreError> {
        Self::text_with_hash_and_frame(clip_seq, text, None).map(|(set, _)| set)
    }

    /// Build a `ClipSet` and its encoded `InnerFrame` in a single pass,
    /// reusing `precomputed_hash` when no interior NULs were stripped.
    pub fn text_with_hash_and_frame(
        clip_seq: u64,
        text: impl Into<String>,
        precomputed_hash: Option<String>,
    ) -> Result<(Self, InnerFrame), CoreError> {
        let raw = text.into();
        let (text, stripped_nul) = if raw.contains('\0') {
            (raw.replace('\0', ""), true)
        } else {
            (raw, false)
        };
        if text.len() > CLIP_TEXT_MAX || text.len() > INNER_PAYLOAD_MAX.saturating_sub(256) {
            return Err(CoreError::ClipboardTooLarge);
        }
        let hash = match precomputed_hash {
            Some(h) if !stripped_nul => h,
            _ => hex_sha256(text.as_bytes()),
        };
        let candidate = Self {
            mime: "text/plain".into(),
            text: Some(text),
            blob_ref: None,
            clip_seq,
            hash,
        };
        // JSON escaping (`\n` -> `\\n`, `"` -> `\"`) can expand a 50 KB string
        // past INNER_PAYLOAD_MAX; reject here while building the single frame.
        let payload = serde_json::to_vec(&candidate).map_err(CoreError::from)?;
        if payload.len() > INNER_PAYLOAD_MAX {
            return Err(CoreError::ClipboardTooLarge);
        }
        let frame = InnerFrame::new(TYPE_CLIP_SET, payload)?;
        Ok((candidate, frame))
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_CLIP_SET, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        Ok(serde_json::from_slice(payload)?)
    }
}

pub const TEXT_MESSAGE_MAX: usize = 32 * 1024;

/// A direct secure text or note message sent point-to-point between paired peers.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct TextMessage {
    pub id: String,
    pub text: String,
    pub timestamp_ms: u64,
}

impl TextMessage {
    pub fn new(
        id: impl Into<String>,
        text: impl Into<String>,
        timestamp_ms: u64,
    ) -> Result<Self, CoreError> {
        let text = text.into();
        if text.len() > TEXT_MESSAGE_MAX || text.len() > INNER_PAYLOAD_MAX.saturating_sub(256) {
            return Err(CoreError::PayloadTooLarge);
        }
        Ok(Self {
            id: id.into(),
            text,
            timestamp_ms,
        })
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_TEXT_MESSAGE, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        let parsed: Self = serde_json::from_slice(payload)?;
        if parsed.text.len() > TEXT_MESSAGE_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        Ok(parsed)
    }
}

pub const HANDOFF_URL_MAX: usize = 4096;
pub const HANDOFF_TITLE_MAX: usize = 256;

/// A cross-device resource or URL handoff frame sent to a peer for controlled opening or caching.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResourceHandoffFrame {
    pub id: String,
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub auto_open_requested: bool,
    #[serde(default)]
    pub timestamp_ms: u64,
}

impl ResourceHandoffFrame {
    pub fn new(
        id: impl Into<String>,
        url: impl Into<String>,
        title: impl Into<String>,
        auto_open_requested: bool,
        timestamp_ms: u64,
    ) -> Result<Self, CoreError> {
        let url = url.into();
        let title = title.into();
        if url.len() > HANDOFF_URL_MAX || title.len() > HANDOFF_TITLE_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        Ok(Self {
            id: id.into(),
            url,
            title,
            auto_open_requested,
            timestamp_ms,
        })
    }

    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_RESOURCE_HANDOFF, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        let parsed: Self = serde_json::from_slice(payload)?;
        if parsed.url.len() > HANDOFF_URL_MAX || parsed.title.len() > HANDOFF_TITLE_MAX {
            return Err(CoreError::PayloadTooLarge);
        }
        Ok(parsed)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
    pub sha256: String,
    /// v0.3.3: how the payload is packed. `Some(BUNDLE_DIR_TAR)` is a tar of
    /// a folder (`name` is `<folder>.tar`) that the receiver unpacks; older
    /// receivers ignore the field and keep the `.tar`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle: Option<String>,
    /// v0.4.1: the payload is generated while it is sent (a streamed folder
    /// tar), so `sha256` is a placeholder and the real digest follows the
    /// data on the file channel (`filechan::send_digest_trailer`). Offered
    /// only to peers advertising [`FILE_STREAM_CAP`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sha256_trailer: bool,
}

/// Peer capability: understands [`FileMeta::sha256_trailer`].
pub const FILE_STREAM_CAP: &str = "filestream";

/// Peer capability: carries a secret 32-byte per-transfer `file_key` inside the
/// Noise-encrypted [`FileOffer`] and derives the file-channel key via
/// `file_token_v2` instead of the public Noise transcript hash.
pub const FILE_KEY_CAP: &str = "filekey=1";

/// Peer capability: enforces post-handshake Noise IK initiator key confirmation
/// and binds in-band `TAG_REKEY` prologues to the active transport handshake hash.
pub const IK_CONFIRM_CAP: &str = "ikconfirm=1";

/// The `sha256` of an offer whose digest travels as a trailer.
pub const SHA256_TRAILER_PLACEHOLDER: &str =
    "0000000000000000000000000000000000000000000000000000000000000000";

/// [`FileMeta::bundle`] for a tarred folder.
pub const BUNDLE_DIR_TAR: &str = "dir-tar";

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileOffer {
    pub transfer_id: String,
    pub files: Vec<FileMeta>,
    /// Secret 32-byte per-transfer key encoded as 64 lowercase hex characters,
    /// carried exclusively inside the Noise-encrypted `TYPE_FILE_OFFER` control
    /// frame when the peer advertises [`FILE_KEY_CAP`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_key: Option<String>,
}

impl std::fmt::Debug for FileOffer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileOffer")
            .field("transfer_id", &self.transfer_id)
            .field("files", &self.files)
            .field("file_key", &self.file_key.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

impl FileOffer {
    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_FILE_OFFER, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        Ok(serde_json::from_slice(payload)?)
    }

    /// Decode and validate [`Self::file_key`]: `None` returns `Ok(None)`;
    /// `Some(hex)` must be exactly 64 lowercase ASCII hex characters (32 bytes).
    pub fn decode_file_key(&self) -> Result<Option<[u8; 32]>, CoreError> {
        let Some(hex) = self.file_key.as_deref() else {
            return Ok(None);
        };
        let bytes = hex.as_bytes();
        if bytes.len() != 64 {
            return Err(CoreError::InvalidPayload(
                "file_key must be 64 lowercase hex characters".into(),
            ));
        }
        let hex_nibble = |b: u8| -> Result<u8, CoreError> {
            match b {
                b'0'..=b'9' => Ok(b - b'0'),
                b'a'..=b'f' => Ok(b - b'a' + 10),
                _ => Err(CoreError::InvalidPayload(
                    "file_key must be lowercase hex".into(),
                )),
            }
        };
        let mut out = [0u8; 32];
        for i in 0..32 {
            let hi = hex_nibble(bytes[i * 2])?;
            let lo = hex_nibble(bytes[i * 2 + 1])?;
            out[i] = (hi << 4) | lo;
        }
        Ok(Some(out))
    }
}

/// Wire magic for authenticated reverse-pull file requests (`TFLR | token[32] | tid_len u16be | tid | start u64be`).
pub const FILE_REVERSE_PULL_MAGIC: [u8; 4] = *b"TFLR";

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileDecision {
    pub transfer_id: String,
    /// Bytes the receiver already holds from a persisted partial transfer; the
    /// data sender skips these. `None` on first accept (start at 0). Chunk-aligned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from: Option<u64>,
    /// When `true`, the receiver cannot accept an inbound TCP file push (e.g.
    /// behind NAT/CGNAT/relay) and will pull chunks using [`FILE_REVERSE_PULL_MAGIC`].
    #[serde(default, skip_serializing_if = "is_false")]
    pub reverse_pull: bool,
}

impl FileDecision {
    pub fn accept(&self, transfer_id: impl Into<String>) -> Self {
        Self {
            transfer_id: transfer_id.into(),
            resume_from: None,
            reverse_pull: false,
        }
    }

    pub fn accept_resuming(transfer_id: impl Into<String>, resume_from: u64) -> Self {
        Self {
            transfer_id: transfer_id.into(),
            resume_from: Some(resume_from),
            reverse_pull: false,
        }
    }

    pub fn accept_reverse_pull(transfer_id: impl Into<String>, resume_from: Option<u64>) -> Self {
        Self {
            transfer_id: transfer_id.into(),
            resume_from,
            reverse_pull: true,
        }
    }

    pub fn accept_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_FILE_ACCEPT, serde_json::to_vec(self)?)
    }

    pub fn reject_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_FILE_REJECT, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        Ok(serde_json::from_slice(payload)?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FileDone {
    pub transfer_id: String,
    pub sha256: String,
}

impl FileDone {
    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_FILE_DONE, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        Ok(serde_json::from_slice(payload)?)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CapsUpdate {
    pub caps: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_name: Option<String>,
}

impl CapsUpdate {
    pub fn to_frame(&self) -> Result<InnerFrame, CoreError> {
        InnerFrame::new(TYPE_CAPS_UPDATE, serde_json::to_vec(self)?)
    }

    pub fn from_payload(payload: &[u8]) -> Result<Self, CoreError> {
        Ok(serde_json::from_slice(payload)?)
    }
}

pub fn hex_sha256(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    hex_lower(&digest)
}

/// Incremental SHA-256 computation over streaming bytes (OS-free and pure).
#[derive(Clone, Default)]
pub struct IncrementalSha256 {
    hasher: sha2::Sha256,
}

impl IncrementalSha256 {
    pub fn new() -> Self {
        use sha2::Digest;
        Self {
            hasher: sha2::Sha256::new(),
        }
    }

    pub fn update(&mut self, bytes: &[u8]) {
        use sha2::Digest;
        self.hasher.update(bytes);
    }

    pub fn finalize_hex(self) -> String {
        use sha2::Digest;
        let digest = self.hasher.finalize();
        hex_lower(&digest)
    }

    pub fn finalize_bytes(self) -> [u8; 32] {
        use sha2::Digest;
        self.hasher.finalize().into()
    }
}

pub fn hex_lower(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub(crate) fn truncate_utf8(s: &mut String, max_bytes: usize) {
    if s.len() <= max_bytes {
        return;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s.truncate(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ping_roundtrip() {
        let f = ping(1_760_054_400_000);
        let enc = f.encode().unwrap();
        let dec = InnerFrame::decode(&enc).unwrap();
        assert_eq!(dec.ty, TYPE_PING);
        assert_eq!(decode_unix_ms(&dec.payload), Some(1_760_054_400_000));
    }

    #[test]
    fn unknown_must_understand_disconnects() {
        let f = InnerFrame {
            ty: 0xFFFF,
            flags: FLAG_MUST_UNDERSTAND,
            msg_id: 1,
            payload: vec![],
        };
        let enc = f.encode().unwrap();
        assert!(matches!(
            InnerFrame::decode(&enc),
            Err(CoreError::MustUnderstand(0xFFFF))
        ));
    }

    #[test]
    fn unknown_without_flag_is_kept() {
        let f = InnerFrame {
            ty: 0xFFFF,
            flags: 0,
            msg_id: 1,
            payload: b"x".to_vec(),
        };
        let dec = InnerFrame::decode(&f.encode().unwrap()).unwrap();
        assert_eq!(dec.ty, 0xFFFF);
    }

    #[test]
    fn notify_truncates_and_strips_urls() {
        let n = NotifyPush {
            uid: "1".into(),
            app_id: "com.apple.MobileSMS".into(),
            app_name: "信息".into(),
            title: "x".repeat(5000),
            body: "y".repeat(5000),
            ts: 1,
            actions: vec!["copy".into(), "https://evil".into()],
        }
        .truncate();
        assert_eq!(n.title.len(), 4096);
        assert_eq!(n.body.len(), 4096);
        assert_eq!(n.actions, vec!["copy".to_string()]);
    }

    #[test]
    fn truncate_does_not_split_multibyte_char() {
        // 4094 ASCII + one CJK char (3 bytes) would land mid-character at 4096.
        let n = NotifyPush {
            uid: "1".into(),
            app_id: "sms".into(),
            app_name: "信息".into(),
            title: format!("{}验", "x".repeat(4094)),
            body: format!("{}码", "y".repeat(4095)),
            ts: 1,
            actions: vec![],
        }
        .truncate();
        assert!(n.title.is_char_boundary(n.title.len()));
        assert!(n.body.is_char_boundary(n.body.len()));
        assert!(n.title.len() <= 4096);
        assert!(n.body.len() <= 4096);
        assert!(!n.title.contains('验'));
        assert!(!n.body.contains('码'));
    }

    #[test]
    fn notify_reply_roundtrip_and_cap() {
        let r = NotifyReply {
            uid: "42".into(),
            app_id: "com.apple.MobileSMS".into(),
            text: "收到,我马上回电话".into(),
        };
        let dec = NotifyReply::from_payload(&r.to_frame().unwrap().payload).unwrap();
        assert_eq!(dec, r);

        let long = NotifyReply {
            uid: "42".into(),
            app_id: "sms".into(),
            text: "好".repeat(NOTIFY_TEXT_MAX),
        }
        .truncate();
        assert!(long.text.len() <= NOTIFY_TEXT_MAX);
        assert!(long.text.is_char_boundary(long.text.len()));

        // A reply is a known type, so MUST_UNDERSTAND never fires on it.
        let mut f = r.to_frame().unwrap();
        f.flags = FLAG_MUST_UNDERSTAND;
        assert!(InnerFrame::decode(&f.encode().unwrap()).is_ok());
    }

    #[test]
    fn incremental_sha256_matches_one_shot_hex_sha256() {
        let data: Vec<u8> = (0..200_000).map(|i| (i % 251) as u8).collect();
        let expected = hex_sha256(&data);

        let mut inc = IncrementalSha256::new();
        for chunk in data.chunks(1024) {
            inc.update(chunk);
        }
        assert_eq!(inc.finalize_hex(), expected);

        let mut inc2 = IncrementalSha256::new();
        inc2.update(&data);
        let bytes = inc2.finalize_bytes();
        assert_eq!(hex_lower(&bytes), expected);
    }

    #[test]
    fn file_decision_reverse_pull_roundtrip_and_compat() {
        let legacy_no_field = br#"{"transfer_id":"tr_legacy"}"#;
        let dec_legacy = FileDecision::from_payload(legacy_no_field).unwrap();
        assert_eq!(
            dec_legacy,
            FileDecision {
                transfer_id: "tr_legacy".into(),
                resume_from: None,
                reverse_pull: false,
            }
        );

        let resume_only = FileDecision::accept_resuming("tr_res", 65_536);
        let resume_frame = resume_only.accept_frame().unwrap();
        let resume_json = std::str::from_utf8(&resume_frame.payload).unwrap();
        assert!(
            !resume_json.contains("reverse_pull"),
            "reverse_pull=false must be omitted for wire compatibility: {resume_json}"
        );
        assert_eq!(
            FileDecision::from_payload(&resume_frame.payload).unwrap(),
            resume_only
        );

        for resume_from in [None, Some(65_536)] {
            let rev = FileDecision::accept_reverse_pull("tr_rev", resume_from);
            assert!(rev.reverse_pull);
            let frame = rev.accept_frame().unwrap();
            let dec = FileDecision::from_payload(&frame.payload).unwrap();
            assert_eq!(dec, rev);
        }
    }

    #[test]
    fn clip_set_text_with_hash_and_frame_matches_text_and_to_frame() {
        let pre_hash = hex_sha256(b"hello\nworld");
        let (set, frame) =
            ClipSet::text_with_hash_and_frame(42, "hello\nworld", Some(pre_hash.clone())).unwrap();
        let expected_set = ClipSet::text(42, "hello\nworld").unwrap();
        assert_eq!(set, expected_set);
        assert_eq!(set.hash, pre_hash);
        assert_eq!(frame, expected_set.to_frame().unwrap());

        // Even if a stale hash is supplied for NUL-containing input, stripping
        // interior NULs recomputes the digest for the sanitized text.
        let (nul_set, nul_frame) =
            ClipSet::text_with_hash_and_frame(7, "a\0b", Some("bogus".into())).unwrap();
        assert_eq!(nul_set.text.as_deref(), Some("ab"));
        assert_eq!(nul_set.hash, hex_sha256(b"ab"));
        assert_eq!(nul_frame, nul_set.to_frame().unwrap());
    }

    #[test]
    fn file_offer_debug_redacts_file_key_and_validates_hex() {
        let secret_bytes = [0xab_u8; 32];
        let secret_hex = hex_lower(&secret_bytes);
        let offer = FileOffer {
            transfer_id: "tr_secret".into(),
            files: vec![FileMeta {
                name: "doc.pdf".into(),
                size: 123,
                sha256: "0".repeat(64),
                bundle: None,
                sha256_trailer: false,
            }],
            file_key: Some(secret_hex.clone()),
        };

        let dbg = format!("{offer:?}");
        assert!(
            !dbg.contains(&secret_hex),
            "Debug output must never leak file_key: {dbg}"
        );
        assert!(
            dbg.contains("Some(\"[redacted]\")"),
            "Debug output must redact file_key as Some(\"[redacted]\"): {dbg}"
        );
        assert_eq!(offer.decode_file_key().unwrap(), Some(secret_bytes));

        // Roundtrip with file_key present.
        let frame = offer.to_frame().unwrap();
        let decoded = FileOffer::from_payload(&frame.payload).unwrap();
        assert_eq!(decoded, offer);

        // Legacy offer without file_key omits field on wire and decodes to None.
        let legacy = FileOffer {
            file_key: None,
            ..offer.clone()
        };
        let legacy_frame = legacy.to_frame().unwrap();
        let legacy_json = std::str::from_utf8(&legacy_frame.payload).unwrap();
        assert!(
            !legacy_json.contains("file_key"),
            "None file_key must be omitted on wire: {legacy_json}"
        );
        assert_eq!(legacy.decode_file_key().unwrap(), None);
        assert!(format!("{legacy:?}").contains("file_key: None"));

        // Malformed file_key values must be rejected.
        for bad in [
            "".to_string(),
            "ab".repeat(31),                  // too short
            "ab".repeat(33),                  // too long
            "AB".repeat(32),                  // uppercase rejected
            format!("{}zz", "ab".repeat(31)), // non-hex
        ] {
            let malformed = FileOffer {
                file_key: Some(bad.clone()),
                ..offer.clone()
            };
            assert!(
                malformed.decode_file_key().is_err(),
                "expected decode_file_key error for {bad:?}"
            );
        }
    }
}
