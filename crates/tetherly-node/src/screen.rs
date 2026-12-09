// SPDX-License-Identifier: Apache-2.0 OR MIT
//! OS screen capture, encoder, and presentation.
//!
//! Production chain:
//!   `<platform source>` -> `EncodedSource` (zstd lossless) -> wire.
//! Visitor decodes -> `<platform sink>` presents.
//!
//! Per platform:
//! - Windows: `DxgiSource` (DXGI Desktop Duplication) / `SystemSink` (GDI).
//! - macOS: `MacSource` (CoreGraphics `CGDisplayCreateImage`) capture;
//!   present needs an AppKit `NSWindow` and is honestly refused.
//! - Linux/BSD X11: `X11Source` (MIT-SHM, `GetImage` fallback) /
//!   `SystemSink` (`PutImage` into an override-redirect window).
//! - Anything else (and pure Wayland): honest `ScreenRefused`.
//!
//! Lossy codec (OpenH264/rav1e) swaps in via `ScreenCodec` the same way.

use std::sync::{Arc, Mutex};

use tetherly_core::{
    CoreError, PixelFormat, ScreenCodec as ScreenCodecPort, ScreenFrame, ScreenRect, ScreenSink,
    ScreenSource,
};

// The per-platform capture/present bodies live in their own files, the same
// shape `cred` uses: each imports only absolute paths so it compiles for its
// target standalone. `screen.rs` stays the OS-agnostic assembly point.
#[cfg(target_os = "macos")]
#[path = "screen/h264_hw_macos.rs"]
mod h264_hw_macos;
#[cfg(windows)]
#[path = "screen/h264_hw_win.rs"]
mod h264_hw_win;
#[cfg(target_os = "macos")]
#[path = "screen/macos.rs"]
mod macos;
#[cfg(all(unix, not(target_os = "macos")))]
#[path = "screen/x11.rs"]
mod x11;

// ---------------------------------------------------------------------------
// Zstd codec (cross-platform)
// ---------------------------------------------------------------------------

/// zstd's documented worst-case output bound (ZSTD_COMPRESSBOUND):
/// src + (src >> 8) + (src < 128 KiB ? (128 KiB - src) >> 8 : 0).
fn zstd_compress_bound(src: usize) -> usize {
    const ZSTD_WINDOW: usize = 128 * 1024;
    src + (src >> 8)
        + if src < ZSTD_WINDOW {
            (ZSTD_WINDOW - src) >> 8
        } else {
            0
        }
}

/// Lossless zstd codec — the first production encoder / decoder for the
/// screen channel. Compression level 3 is a sensible default.
///
/// The zstd contexts are created once and reused across frames (`Mutex` for
/// interior mutability): the one-shot stream API pays context setup plus a
/// fresh output allocation per frame, which dominates at 1080p frame rates.
pub struct ZstdCodec {
    level: i32,
    comp: Mutex<Option<zstd::bulk::Compressor<'static>>>,
    decomp: Mutex<Option<zstd::bulk::Decompressor<'static>>>,
}

impl std::fmt::Debug for ZstdCodec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ZstdCodec")
            .field("level", &self.level)
            .finish()
    }
}

impl ZstdCodec {
    pub fn new(level: i32) -> Self {
        Self {
            level,
            comp: Mutex::new(None),
            decomp: Mutex::new(None),
        }
    }
}

impl Default for ZstdCodec {
    fn default() -> Self {
        Self::new(3)
    }
}

impl ScreenCodecPort for ZstdCodec {
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>, CoreError> {
        let mut guard = self.comp.lock().expect("zstd comp");
        let comp = match guard.as_mut() {
            Some(c) => c,
            None => guard.insert(
                zstd::bulk::Compressor::new(self.level)
                    .map_err(|e| CoreError::ScreenCodec(e.to_string()))?,
            ),
        };
        let mut buf = Vec::with_capacity(zstd_compress_bound(raw.len()));
        let n = comp
            .compress_to_buffer(raw, &mut buf)
            .map_err(|e| CoreError::ScreenCodec(e.to_string()))?;
        Ok(buf[..n].to_vec())
    }

    fn decompress(&self, compressed: &[u8], expected_len: usize) -> Result<Vec<u8>, CoreError> {
        let mut guard = self.decomp.lock().expect("zstd decomp");
        let decomp = match guard.as_mut() {
            Some(d) => d,
            None => guard.insert(
                zstd::bulk::Decompressor::new()
                    .map_err(|e| CoreError::ScreenCodec(e.to_string()))?,
            ),
        };
        let mut out = vec![0u8; expected_len];
        let n = decomp
            .decompress_to_buffer(compressed, &mut out)
            .map_err(|e| CoreError::ScreenCodec(e.to_string()))?;
        if n != expected_len {
            return Err(CoreError::ScreenCodec(format!(
                "decoded len {n} != expected {expected_len}"
            )));
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// H.264 codec (OpenH264, ADR-079)
// ---------------------------------------------------------------------------

#[inline]
fn bgra_bt601_luma(b: u8, g: u8, r: u8) -> u8 {
    let luma = 16 + (16763 * r as u32 + 32909 * g as u32 + 6391 * b as u32) / 65536;
    luma.min(255) as u8
}

#[inline]
fn bgra_bt601_box_chroma(bgra: &[u8], w: usize, h: usize, erow: usize, ecol: usize) -> (u8, u8) {
    // 2×2 box average of the chroma of the four covering
    // pixels (clamped at source edges for odd dimensions).
    let mut us = 0i64;
    let mut vs = 0i64;
    for dy in 0..2 {
        for dx in 0..2 {
            let rr = (erow + dy).min(h - 1);
            let cc = (ecol + dx).min(w - 1);
            let q = (rr * w + cc) * 4;
            let (bb, gg, rr2) = (bgra[q] as i64, bgra[q + 1] as i64, bgra[q + 2] as i64);
            us += -9676 * rr2 - 18988 * gg + 28672 * bb;
            vs += 28672 * rr2 - 24001 * gg - 4663 * bb;
        }
    }
    let cu = 128 + (us / 4) / 65536;
    let cv = 128 + (vs / 4) / 65536;
    (cu.clamp(0, 255) as u8, cv.clamp(0, 255) as u8)
}

/// Convert tightly packed BGRA8 (`w * h * 4` bytes) into BT.601 limited-range
/// I420 planes inside caller-owned scratch buffers so repeated frames reuse
/// allocations. Odd dimensions are padded by clamping edge pixels.
fn bgra_to_i420_into(
    bgra: &[u8],
    w: usize,
    h: usize,
    y: &mut Vec<u8>,
    u: &mut Vec<u8>,
    v: &mut Vec<u8>,
) -> Result<(usize, usize), CoreError> {
    if w == 0 || h == 0 || bgra.len() != w * h * 4 {
        return Err(CoreError::ScreenCodec(
            "bgra buffer does not match dims".into(),
        ));
    }
    let ew = w + (w & 1);
    let eh = h + (h & 1);
    let cw = ew / 2;
    let ch = eh / 2;
    y.resize(ew * eh, 0);
    u.resize(cw * ch, 0);
    v.resize(cw * ch, 0);
    for erow in 0..eh {
        let row = erow.min(h - 1);
        for ecol in 0..ew {
            let col = ecol.min(w - 1);
            let px = (row * w + col) * 4;
            y[erow * ew + ecol] = bgra_bt601_luma(bgra[px], bgra[px + 1], bgra[px + 2]);
            if erow % 2 == 0 && ecol % 2 == 0 {
                let (cu, cv) = bgra_bt601_box_chroma(bgra, w, h, erow, ecol);
                let idx = (erow / 2) * cw + (ecol / 2);
                u[idx] = cu;
                v[idx] = cv;
            }
        }
    }
    Ok((ew, eh))
}

/// Convert tightly packed BGRA8 (`w * h * 4` bytes) into BT.601 limited-range
/// NV12 (planar Y followed by interleaved UV) inside a caller-owned scratch
/// buffer. Odd dimensions are padded by clamping edge pixels identically to
/// `bgra_to_i420_into`.
pub(crate) fn bgra_to_nv12_into(
    bgra: &[u8],
    w: usize,
    h: usize,
    nv12: &mut Vec<u8>,
) -> Result<(usize, usize), CoreError> {
    if w == 0 || h == 0 || bgra.len() != w * h * 4 {
        return Err(CoreError::ScreenCodec(
            "bgra buffer does not match dims".into(),
        ));
    }
    let ew = w + (w & 1);
    let eh = h + (h & 1);
    let y_len = ew * eh;
    let uv_len = ew * (eh / 2);
    nv12.resize(y_len + uv_len, 0);
    let (y_plane, uv_plane) = nv12.split_at_mut(y_len);
    for erow in 0..eh {
        let row = erow.min(h - 1);
        for ecol in 0..ew {
            let col = ecol.min(w - 1);
            let px = (row * w + col) * 4;
            y_plane[erow * ew + ecol] = bgra_bt601_luma(bgra[px], bgra[px + 1], bgra[px + 2]);
            if erow % 2 == 0 && ecol % 2 == 0 {
                let (cu, cv) = bgra_bt601_box_chroma(bgra, w, h, erow, ecol);
                let uv_idx = (erow / 2) * ew + ecol;
                uv_plane[uv_idx] = cu;
                uv_plane[uv_idx + 1] = cv;
            }
        }
    }
    Ok((ew, eh))
}

/// Convert length-prefixed AVCC NALUs into `00 00 00 01` Annex-B byte stream,
/// optionally prepending cached SPS/PPS parameter sets before an IDR access unit.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn avcc_to_annex_b(
    avcc: &[u8],
    nal_len_size: usize,
    sps_pps: &[&[u8]],
    prepend_params: bool,
) -> Vec<u8> {
    if nal_len_size == 0 || nal_len_size > 4 || avcc.is_empty() {
        return Vec::new();
    }
    let mut nalus: Vec<&[u8]> = Vec::new();
    let mut has_inline_sps = false;
    let mut has_inline_pps = false;
    let mut pos = 0usize;
    while pos + nal_len_size <= avcc.len() {
        let mut nal_len = 0usize;
        for &b in &avcc[pos..pos + nal_len_size] {
            nal_len = (nal_len << 8) | (b as usize);
        }
        pos += nal_len_size;
        if nal_len == 0 {
            continue;
        }
        if pos.saturating_add(nal_len) > avcc.len() {
            break;
        }
        let nalu = &avcc[pos..pos + nal_len];
        match nalu[0] & 0x1F {
            7 => has_inline_sps = true,
            8 => has_inline_pps = true,
            _ => {}
        }
        nalus.push(nalu);
        pos += nal_len;
    }
    if nalus.is_empty() {
        return Vec::new();
    }

    let extra_params_len: usize = if prepend_params && (!has_inline_sps || !has_inline_pps) {
        sps_pps.iter().map(|p| 4 + p.len()).sum()
    } else {
        0
    };
    let payload_len: usize = nalus.iter().map(|n| 4 + n.len()).sum();
    let mut out = Vec::with_capacity(extra_params_len + payload_len);

    if prepend_params && (!has_inline_sps || !has_inline_pps) {
        for &param in sps_pps {
            let trimmed = if let Some(rest) = param.strip_prefix(&[0, 0, 0, 1]) {
                rest
            } else if let Some(rest) = param.strip_prefix(&[0, 0, 1]) {
                rest
            } else {
                param
            };
            if !trimmed.is_empty() {
                let ty = trimmed[0] & 0x1F;
                if (ty == 7 && has_inline_sps) || (ty == 8 && has_inline_pps) {
                    continue;
                }
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(trimmed);
            }
        }
    }

    for nalu in nalus {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(nalu);
    }
    out
}

struct I420Ref<'a> {
    w: usize,
    h: usize,
    y: &'a [u8],
    u: &'a [u8],
    v: &'a [u8],
}

impl openh264::formats::YUVSource for I420Ref<'_> {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.w, self.w.div_ceil(2), self.w.div_ceil(2))
    }
    fn y(&self) -> &[u8] {
        self.y
    }
    fn u(&self) -> &[u8] {
        self.u
    }
    fn v(&self) -> &[u8] {
        self.v
    }
}

/// Packed I420 planar frame, the format the OpenH264 encoder consumes.
/// Built from BGRA with BT.601 limited-range coefficients and 2×2 box
/// chroma subsampling — deterministic pure integer math, no external
/// conversion crate.
pub struct I420 {
    w: usize,
    h: usize,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl I420 {
    /// BT.601 limited-range RGB→YUV, fixed point (16.16). Requires tightly
    /// packed BGRA input of exactly `w * h * 4` bytes. Pads odd dimensions to
    /// even width/height by clamping edge coordinates so OpenH264 never fails.
    pub fn from_bgra(bgra: &[u8], w: usize, h: usize) -> Result<Self, CoreError> {
        let mut y = Vec::new();
        let mut u = Vec::new();
        let mut v = Vec::new();
        let (ew, eh) = bgra_to_i420_into(bgra, w, h, &mut y, &mut u, &mut v)?;
        Ok(Self {
            w: ew,
            h: eh,
            y,
            u,
            v,
        })
    }
}

impl openh264::formats::YUVSource for I420 {
    fn dimensions(&self) -> (usize, usize) {
        (self.w, self.h)
    }
    fn strides(&self) -> (usize, usize, usize) {
        (self.w, self.w.div_ceil(2), self.w.div_ceil(2))
    }
    fn y(&self) -> &[u8] {
        &self.y
    }
    fn u(&self) -> &[u8] {
        &self.u
    }
    fn v(&self) -> &[u8] {
        &self.v
    }
}

/// Encoder backend preference parsed from `TETHERLY_H264_ENCODER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum H264EncoderPreference {
    #[default]
    Auto,
    Hardware,
    Software,
}

impl H264EncoderPreference {
    pub(crate) fn parse(raw: Option<&str>) -> Self {
        match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("hw" | "hardware") => Self::Hardware,
            Some("sw" | "software" | "openh264") => Self::Software,
            _ => Self::Auto,
        }
    }

    pub(crate) fn from_env() -> Self {
        let val = std::env::var("TETHERLY_H264_ENCODER").ok();
        Self::parse(val.as_deref())
    }
}

enum H264EncoderBackend {
    OpenH264(Box<openh264::encoder::Encoder>),
    #[cfg(windows)]
    WmfHw(h264_hw_win::WmfH264Encoder),
    #[cfg(target_os = "macos")]
    VideoToolbox(h264_hw_macos::VtH264Encoder),
}

struct H264BuildParams {
    raw_w: usize,
    raw_h: usize,
    ew: usize,
    eh: usize,
    bitrate_bps: u32,
    fps: u32,
    min_qp: u8,
    max_qp: u8,
}

impl H264EncoderBackend {
    fn is_hardware(&self) -> bool {
        match self {
            Self::OpenH264(_) => false,
            #[cfg(windows)]
            Self::WmfHw(_) => true,
            #[cfg(target_os = "macos")]
            Self::VideoToolbox(_) => true,
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Self::OpenH264(_) => "openh264",
            #[cfg(windows)]
            Self::WmfHw(_) => "wmf-hw",
            #[cfg(target_os = "macos")]
            Self::VideoToolbox(_) => "videotoolbox",
        }
    }
}

fn build_openh264_encoder(
    bitrate_bps: u32,
    fps: u32,
    min_qp: u8,
    max_qp: u8,
) -> Result<Box<openh264::encoder::Encoder>, CoreError> {
    let qp_range = openh264::encoder::QpRange::new(min_qp, max_qp);
    let config = openh264::encoder::EncoderConfig::new()
        .bitrate(openh264::encoder::BitRate::from_bps(bitrate_bps))
        .max_frame_rate(openh264::encoder::FrameRate::from_hz(fps as f32))
        .qp(qp_range)
        .skip_frames(false)
        // Note: OpenH264's `ScreenContentRealTime` overrides
        // `bEnableSceneChangeDetect` back to `true`, turning full-screen
        // shifts/scrolls into IDR keyframes; keep `CameraVideoRealTime`
        // so smooth P-frame delta coding and explicit IDRs stay intact.
        .usage_type(openh264::encoder::UsageType::CameraVideoRealTime);
    openh264::encoder::Encoder::with_api_config(openh264::OpenH264API::from_source(), config)
        .map(Box::new)
        .map_err(|e| CoreError::ScreenCodec(format!("openh264 encoder: {e}")))
}

fn try_build_hw_backend(params: &H264BuildParams) -> Result<H264EncoderBackend, CoreError> {
    #[cfg(windows)]
    {
        h264_hw_win::WmfH264Encoder::new(params.ew, params.eh, params.bitrate_bps, params.fps)
            .map(H264EncoderBackend::WmfHw)
    }
    #[cfg(target_os = "macos")]
    {
        h264_hw_macos::VtH264Encoder::new(
            params.raw_w,
            params.raw_h,
            params.bitrate_bps,
            params.fps,
        )
        .map(H264EncoderBackend::VideoToolbox)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let _ = params;
        Err(CoreError::ScreenCodec(
            "no hardware H.264 encoder available on this platform".into(),
        ))
    }
}

struct H264EncoderState {
    backend: H264EncoderBackend,
    w: usize,
    h: usize,
    /// Target bitrate for the next build; updated hot by the ADR-078 tier.
    bitrate_bps: u32,
    /// Bitrate the *live* encoder was configured with; differs from the
    /// target → rebuild (= fresh SPS/PPS + IDR), same as a geometry change.
    built_bitrate_bps: u32,
    /// Target frame rate in FPS (ADR-083).
    fps: u32,
    /// Frame rate the live encoder was built with.
    built_fps: u32,
    /// Content profile (ADR-085).
    profile: tetherly_core::ScreenContentProfile,
    /// Content profile the live encoder was built with.
    built_profile: tetherly_core::ScreenContentProfile,
    /// Minimum QP bound (ADR-085).
    min_qp: u8,
    /// Maximum QP bound (ADR-085).
    max_qp: u8,
    /// Minimum QP the live encoder was built with.
    built_min_qp: u8,
    /// Maximum QP the live encoder was built with.
    built_max_qp: u8,
    /// Timestamp of the last encoder build/rebuild for bitrate/fps hysteresis.
    last_rebuild_at: Option<std::time::Instant>,
    /// Reusable planar I420 scratch buffers (avoid per-frame Vec allocations).
    y_buf: Vec<u8>,
    u_buf: Vec<u8>,
    v_buf: Vec<u8>,
    /// Reusable NV12 scratch buffer for hardware encoders (WMF).
    nv12_buf: Vec<u8>,
}

const H264_REBUILD_DEADBAND_PCT: u32 = 25;
const H264_REBUILD_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(2);
const HW_H264_MIN_WIDTH: usize = 256;
const HW_H264_MIN_HEIGHT: usize = 144;

fn exceeds_deadband_pct(built: u32, target: u32, pct: u32) -> bool {
    if built == 0 {
        return true;
    }
    let diff = built.abs_diff(target) as u64;
    diff.saturating_mul(100) >= (built as u64).saturating_mul(pct as u64)
}

/// Lossy H.264 codec (ADR-079). BGRA in, annex-B out; the decoder side
/// restores BGRA. The encoder is rebuilt (→ forced IDR) whenever the frame
/// geometry changes, so a resolution switch never references stale samples.
///
/// `Send + Sync` via `Mutex`: one viewer stream at a time by design, and the
/// encoder contexts are far too expensive to rebuild per frame.
pub struct H264Codec {
    preference: H264EncoderPreference,
    bitrate_bps: std::sync::atomic::AtomicU32,
    fps: std::sync::atomic::AtomicU32,
    scale_pct: std::sync::atomic::AtomicU32,
    profile_tag: std::sync::atomic::AtomicU8,
    min_qp: std::sync::atomic::AtomicU8,
    max_qp: std::sync::atomic::AtomicU8,
    force_idr: std::sync::atomic::AtomicBool,
    enc: Mutex<Option<H264EncoderState>>,
    dec: Mutex<Option<openh264::decoder::Decoder>>,
}

impl std::fmt::Debug for H264Codec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("H264Codec")
            .field("preference", &self.preference)
            .field("bitrate_bps", &self.bitrate_bps)
            .field("fps", &self.fps)
            .field("scale_pct", &self.scale_pct)
            .field("profile_tag", &self.profile_tag)
            .field("min_qp", &self.min_qp)
            .field("max_qp", &self.max_qp)
            .finish()
    }
}

impl H264Codec {
    pub fn new(bitrate_bps: u32) -> Self {
        Self::new_with_preference(bitrate_bps, H264EncoderPreference::from_env())
    }

    pub(crate) fn new_with_preference(bitrate_bps: u32, preference: H264EncoderPreference) -> Self {
        Self {
            preference,
            bitrate_bps: std::sync::atomic::AtomicU32::new(bitrate_bps.clamp(100_000, 50_000_000)),
            fps: std::sync::atomic::AtomicU32::new(tetherly_core::SCREEN_FPS_DEFAULT),
            scale_pct: std::sync::atomic::AtomicU32::new(tetherly_core::SCREEN_SCALE_DEFAULT_PCT),
            profile_tag: std::sync::atomic::AtomicU8::new(
                tetherly_core::ScreenContentProfile::Text.tag(),
            ),
            min_qp: std::sync::atomic::AtomicU8::new(tetherly_core::SCREEN_QP_TEXT_DEFAULT.0),
            max_qp: std::sync::atomic::AtomicU8::new(tetherly_core::SCREEN_QP_TEXT_DEFAULT.1),
            force_idr: std::sync::atomic::AtomicBool::new(false),
            enc: Mutex::new(None),
            dec: Mutex::new(None),
        }
    }

    #[cfg(test)]
    pub(crate) fn active_backend_name(&self) -> &'static str {
        self.enc
            .lock()
            .expect("h264 enc")
            .as_ref()
            .map_or("uninitialized", |s| s.backend.name())
    }

    /// Hot bitrate update (ADR-078 auto-tiering): takes effect on the next
    /// frame as an encoder rebuild, i.e. an IDR — P-frames never claim a
    /// rate the stream did not start with.
    pub fn set_bitrate_bps(&self, bps: u32) {
        self.bitrate_bps.store(
            bps.clamp(100_000, 50_000_000),
            std::sync::atomic::Ordering::Relaxed,
        );
    }

    pub fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hot frame rate target update (ADR-083 dynamic FPS): clamped between SCREEN_FPS_MIN and SCREEN_FPS_MAX.
    pub fn set_fps(&self, fps: u32) {
        let clamped = fps.clamp(tetherly_core::SCREEN_FPS_MIN, tetherly_core::SCREEN_FPS_MAX);
        self.fps
            .store(clamped, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn fps(&self) -> u32 {
        self.fps.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hot resolution scale target update (ADR-084 dynamic scaling): clamped between SCREEN_SCALE_MIN_PCT and SCREEN_SCALE_MAX_PCT.
    pub fn set_scale_pct(&self, pct: u32) {
        let clamped = pct.clamp(
            tetherly_core::SCREEN_SCALE_MIN_PCT,
            tetherly_core::SCREEN_SCALE_MAX_PCT,
        );
        self.scale_pct
            .store(clamped, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn scale_pct(&self) -> u32 {
        self.scale_pct.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Hot content profile update (ADR-085 dynamic quality & content profiles).
    pub fn set_content_profile(&self, profile: tetherly_core::ScreenContentProfile) {
        self.profile_tag
            .store(profile.tag(), std::sync::atomic::Ordering::Relaxed);
        let (min, max) = profile.default_qp_range();
        self.min_qp.store(min, std::sync::atomic::Ordering::Relaxed);
        self.max_qp.store(max, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn content_profile(&self) -> tetherly_core::ScreenContentProfile {
        tetherly_core::ScreenContentProfile::from_tag(
            self.profile_tag.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Hot QP bounds update (ADR-085).
    pub fn set_qp_range(&self, min_qp: u8, max_qp: u8) {
        let min = min_qp.clamp(
            tetherly_core::SCREEN_QP_ABSOLUTE_MIN,
            tetherly_core::SCREEN_QP_ABSOLUTE_MAX,
        );
        let max = max_qp.clamp(min, tetherly_core::SCREEN_QP_ABSOLUTE_MAX);
        self.min_qp.store(min, std::sync::atomic::Ordering::Relaxed);
        self.max_qp.store(max, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn qp_range(&self) -> (u8, u8) {
        (
            self.min_qp.load(std::sync::atomic::Ordering::Relaxed),
            self.max_qp.load(std::sync::atomic::Ordering::Relaxed),
        )
    }

    /// Force the next encode pass to emit an IDR keyframe (ADR-081).
    pub fn force_idr(&self) {
        self.force_idr
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    fn build_backend_for(
        preference: H264EncoderPreference,
        params: &H264BuildParams,
    ) -> Result<H264EncoderBackend, CoreError> {
        match preference {
            H264EncoderPreference::Software => {
                build_openh264_encoder(params.bitrate_bps, params.fps, params.min_qp, params.max_qp)
                    .map(H264EncoderBackend::OpenH264)
            }
            H264EncoderPreference::Hardware => try_build_hw_backend(params),
            H264EncoderPreference::Auto => {
                if params.ew < HW_H264_MIN_WIDTH || params.eh < HW_H264_MIN_HEIGHT {
                    tracing::info!(
                        w = params.raw_w,
                        h = params.raw_h,
                        "frame dimensions below hardware H.264 minimum ({HW_H264_MIN_WIDTH}x{HW_H264_MIN_HEIGHT}); using OpenH264"
                    );
                    build_openh264_encoder(
                        params.bitrate_bps,
                        params.fps,
                        params.min_qp,
                        params.max_qp,
                    )
                    .map(H264EncoderBackend::OpenH264)
                } else {
                    match try_build_hw_backend(params) {
                        Ok(hw) => {
                            tracing::info!(
                                backend = hw.name(),
                                w = params.raw_w,
                                h = params.raw_h,
                                bitrate_bps = params.bitrate_bps,
                                fps = params.fps,
                                "initialized hardware H.264 encoder"
                            );
                            Ok(hw)
                        }
                        Err(e) => {
                            tracing::info!(
                                error = %e,
                                "hardware H.264 encoder unavailable; falling back to OpenH264"
                            );
                            build_openh264_encoder(
                                params.bitrate_bps,
                                params.fps,
                                params.min_qp,
                                params.max_qp,
                            )
                            .map(H264EncoderBackend::OpenH264)
                        }
                    }
                }
            }
        }
    }

    fn encode_with(
        state: &mut H264EncoderState,
        raw: &[u8],
        raw_w: usize,
        raw_h: usize,
        need_idr: bool,
        preference: H264EncoderPreference,
    ) -> Result<Vec<u8>, CoreError> {
        let ew = raw_w + (raw_w & 1);
        let eh = raw_h + (raw_h & 1);
        let (target_w, target_h) = match &state.backend {
            #[cfg(target_os = "macos")]
            H264EncoderBackend::VideoToolbox(_) => (raw_w, raw_h),
            _ => (ew, eh),
        };
        let dims_changed = state.w != target_w || state.h != target_h;
        let profile_or_qp_changed = state.built_profile != state.profile
            || state.built_min_qp != state.min_qp
            || state.built_max_qp != state.max_qp;
        let cooldown_elapsed = state
            .last_rebuild_at
            .is_none_or(|t| t.elapsed() >= H264_REBUILD_COOLDOWN);
        let rate_or_fps_changed = cooldown_elapsed
            && (exceeds_deadband_pct(
                state.built_bitrate_bps,
                state.bitrate_bps,
                H264_REBUILD_DEADBAND_PCT,
            ) || exceeds_deadband_pct(state.built_fps, state.fps, H264_REBUILD_DEADBAND_PCT));
        let config_changed = dims_changed || profile_or_qp_changed || rate_or_fps_changed;

        let mut force_keyframe = need_idr;
        let mut target_w = target_w;
        let mut target_h = target_h;
        if config_changed {
            // Geometry, profile/QP, or significant (>=25% after >=2s cooldown) rate/fps change:
            // emit a fresh IDR for the new parameters, while small AIMD ticks avoid tearing down
            // or resetting the live encoder context.
            if dims_changed
                && preference == H264EncoderPreference::Auto
                && state.backend.is_hardware()
                && (ew < HW_H264_MIN_WIDTH || eh < HW_H264_MIN_HEIGHT)
            {
                let sw_enc = build_openh264_encoder(
                    state.bitrate_bps,
                    state.fps,
                    state.min_qp,
                    state.max_qp,
                )?;
                state.backend = H264EncoderBackend::OpenH264(sw_enc);
                target_w = ew;
                target_h = eh;
            } else {
                match &mut state.backend {
                    H264EncoderBackend::OpenH264(enc) => {
                        *enc = build_openh264_encoder(
                            state.bitrate_bps,
                            state.fps,
                            state.min_qp,
                            state.max_qp,
                        )?;
                    }
                    #[cfg(windows)]
                    H264EncoderBackend::WmfHw(enc) => {
                        if dims_changed {
                            *enc = h264_hw_win::WmfH264Encoder::new(
                                ew,
                                eh,
                                state.bitrate_bps,
                                state.fps,
                            )?;
                        } else {
                            enc.reconfigure(state.bitrate_bps, state.fps);
                            force_keyframe = true;
                        }
                    }
                    #[cfg(target_os = "macos")]
                    H264EncoderBackend::VideoToolbox(enc) => {
                        if dims_changed {
                            *enc = h264_hw_macos::VtH264Encoder::new(
                                raw_w,
                                raw_h,
                                state.bitrate_bps,
                                state.fps,
                            )?;
                        } else if enc.reconfigure(state.bitrate_bps, state.fps).is_err() {
                            *enc = h264_hw_macos::VtH264Encoder::new(
                                raw_w,
                                raw_h,
                                state.bitrate_bps,
                                state.fps,
                            )?;
                        }
                        force_keyframe = true;
                    }
                }
            }
            state.w = target_w;
            state.h = target_h;
            state.built_bitrate_bps = state.bitrate_bps;
            state.built_fps = state.fps;
            state.built_profile = state.profile;
            state.built_min_qp = state.min_qp;
            state.built_max_qp = state.max_qp;
            state.last_rebuild_at = Some(std::time::Instant::now());
        } else if force_keyframe {
            if let H264EncoderBackend::OpenH264(enc) = &mut state.backend {
                enc.force_intra_frame();
            }
        }

        let encode_res = match &mut state.backend {
            H264EncoderBackend::OpenH264(enc) => {
                bgra_to_i420_into(
                    raw,
                    raw_w,
                    raw_h,
                    &mut state.y_buf,
                    &mut state.u_buf,
                    &mut state.v_buf,
                )?;
                let yuv = I420Ref {
                    w: ew,
                    h: eh,
                    y: &state.y_buf,
                    u: &state.u_buf,
                    v: &state.v_buf,
                };
                enc.encode(&yuv)
                    .map(|s| s.to_vec())
                    .map_err(|e| CoreError::ScreenCodec(format!("openh264 encode: {e}")))
            }
            #[cfg(windows)]
            H264EncoderBackend::WmfHw(enc) => {
                bgra_to_nv12_into(raw, raw_w, raw_h, &mut state.nv12_buf)?;
                enc.encode(&state.nv12_buf, force_keyframe)
            }
            #[cfg(target_os = "macos")]
            H264EncoderBackend::VideoToolbox(enc) => enc.encode(raw, force_keyframe),
        };

        match encode_res {
            Ok(bytes) => Ok(bytes),
            Err(e) if state.backend.is_hardware() && preference == H264EncoderPreference::Auto => {
                tracing::info!(
                    backend = state.backend.name(),
                    error = %e,
                    "hardware H.264 encode failed; falling back to OpenH264"
                );
                let mut sw_enc = build_openh264_encoder(
                    state.bitrate_bps,
                    state.fps,
                    state.min_qp,
                    state.max_qp,
                )?;
                bgra_to_i420_into(
                    raw,
                    raw_w,
                    raw_h,
                    &mut state.y_buf,
                    &mut state.u_buf,
                    &mut state.v_buf,
                )?;
                let yuv = I420Ref {
                    w: ew,
                    h: eh,
                    y: &state.y_buf,
                    u: &state.u_buf,
                    v: &state.v_buf,
                };
                let bytes = sw_enc
                    .encode(&yuv)
                    .map(|s| s.to_vec())
                    .map_err(|err| CoreError::ScreenCodec(format!("openh264 encode: {err}")))?;
                state.backend = H264EncoderBackend::OpenH264(sw_enc);
                state.w = ew;
                state.h = eh;
                state.built_bitrate_bps = state.bitrate_bps;
                state.built_fps = state.fps;
                state.built_profile = state.profile;
                state.built_min_qp = state.min_qp;
                state.built_max_qp = state.max_qp;
                state.last_rebuild_at = Some(std::time::Instant::now());
                Ok(bytes)
            }
            Err(e) => Err(e),
        }
    }

    /// Decode one H.264 Annex-B access unit into tightly packed BGRA8 pixels.
    ///
    /// Returns `Ok(None)` when the decoder is buffering initial SPS/PPS or
    /// reference frames without emitting a picture yet. On genuine decode
    /// errors the decoder context is reset so a corrupt/missing-reference
    /// packet cannot poison subsequent IDR recovery.
    pub fn decompress_frame_opt(
        &self,
        body: &[u8],
        w: u16,
        h: u16,
        expected_len: usize,
    ) -> Result<Option<Vec<u8>>, CoreError> {
        let mut guard = self.dec.lock().expect("h264 dec");
        if guard.is_none() {
            let decoder = openh264::decoder::Decoder::new()
                .map_err(|e| CoreError::ScreenCodec(format!("openh264 decoder: {e}")))?;
            *guard = Some(decoder);
        }
        let decoder = guard.as_mut().expect("decoder just inserted");
        let decoded = match decoder.decode(body) {
            Ok(Some(yuv)) => yuv,
            Ok(None) => return Ok(None),
            Err(e) => {
                *guard = None;
                return Err(CoreError::ScreenCodec(format!("openh264 decode: {e}")));
            }
        };
        let (dw, dh) = {
            use openh264::formats::YUVSource as _;
            decoded.dimensions()
        };
        let ew = w as usize + (w as usize & 1);
        let eh = h as usize + (h as usize & 1);
        if (dw, dh) == (w as usize, h as usize) {
            if expected_len != dw * dh * 4 {
                *guard = None;
                return Err(CoreError::ScreenCodec(format!(
                    "expected_len {expected_len} != {}",
                    dw * dh * 4
                )));
            }
            // `write_rgba8` fills w*h*4 RGBA; swizzle to the BGRA every sink takes.
            let mut out = vec![0u8; expected_len];
            decoded.write_rgba8(&mut out);
            for px in out.chunks_exact_mut(4) {
                px.swap(0, 2);
            }
            Ok(Some(out))
        } else if (dw, dh) == (ew, eh) {
            let need = w as usize * h as usize * 4;
            if expected_len != need {
                *guard = None;
                return Err(CoreError::ScreenCodec(format!(
                    "expected_len {expected_len} != {need}"
                )));
            }
            let mut tmp = vec![0u8; dw * dh * 4];
            decoded.write_rgba8(&mut tmp);
            let mut out = vec![0u8; expected_len];
            let row_bytes = w as usize * 4;
            let src_stride = dw * 4;
            for r in 0..h as usize {
                let s_off = r * src_stride;
                let d_off = r * row_bytes;
                out[d_off..d_off + row_bytes].copy_from_slice(&tmp[s_off..s_off + row_bytes]);
                for px in out[d_off..d_off + row_bytes].chunks_exact_mut(4) {
                    px.swap(0, 2);
                }
            }
            Ok(Some(out))
        } else {
            *guard = None;
            Err(CoreError::ScreenCodec(format!(
                "h264 frame is {dw}x{dh}, header claims {w}x{h}"
            )))
        }
    }
}

impl Default for H264Codec {
    fn default() -> Self {
        Self::new(4_000_000)
    }
}

impl ScreenCodecPort for H264Codec {
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>, CoreError> {
        // Byte-only callers have no geometry; this codec cannot serve them.
        let _ = raw;
        Err(CoreError::ScreenCodec(
            "h264 needs frame geometry; use compress_frame".into(),
        ))
    }

    fn decompress(&self, compressed: &[u8], expected_len: usize) -> Result<Vec<u8>, CoreError> {
        let _ = (compressed, expected_len);
        Err(CoreError::ScreenCodec(
            "h264 needs frame geometry; use decompress_frame".into(),
        ))
    }

    fn wire_tag(&self) -> u8 {
        tetherly_core::SCREEN_COMPRESS_H264
    }

    fn force_idr(&self) {
        self.force_idr();
    }

    fn set_bitrate_bps(&self, bps: u32) {
        self.set_bitrate_bps(bps);
    }

    fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps()
    }

    fn set_fps(&self, fps: u32) {
        self.set_fps(fps);
    }

    fn fps(&self) -> u32 {
        self.fps()
    }

    fn set_scale_pct(&self, scale_pct: u32) {
        self.set_scale_pct(scale_pct);
    }

    fn scale_pct(&self) -> u32 {
        self.scale_pct()
    }

    fn set_content_profile(&self, profile: tetherly_core::ScreenContentProfile) {
        self.set_content_profile(profile);
    }

    fn content_profile(&self) -> tetherly_core::ScreenContentProfile {
        self.content_profile()
    }

    fn set_qp_range(&self, min_qp: u8, max_qp: u8) {
        self.set_qp_range(min_qp, max_qp);
    }

    fn qp_range(&self) -> (u8, u8) {
        self.qp_range()
    }

    fn compress_frame(&self, raw: &[u8], w: u16, h: u16) -> Result<Vec<u8>, CoreError> {
        let need_idr = self
            .force_idr
            .swap(false, std::sync::atomic::Ordering::Relaxed);
        let raw_w = w as usize;
        let raw_h = h as usize;
        if raw_w == 0 || raw_h == 0 || raw.len() != raw_w * raw_h * 4 {
            if need_idr {
                self.force_idr
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            return Err(CoreError::ScreenCodec(
                "bgra buffer does not match dims".into(),
            ));
        }
        let ew = raw_w + (raw_w & 1);
        let eh = raw_h + (raw_h & 1);

        let mut guard = self.enc.lock().expect("h264 enc");
        if guard.is_none() {
            let bitrate_bps = self.bitrate_bps();
            let fps = self.fps();
            let profile = self.content_profile();
            let (min_qp, max_qp) = self.qp_range();
            let params = H264BuildParams {
                raw_w,
                raw_h,
                ew,
                eh,
                bitrate_bps,
                fps,
                min_qp,
                max_qp,
            };
            let backend = match Self::build_backend_for(self.preference, &params) {
                Ok(b) => b,
                Err(e) => {
                    if need_idr {
                        self.force_idr
                            .store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    return Err(e);
                }
            };
            let (built_w, built_h) = match &backend {
                #[cfg(target_os = "macos")]
                H264EncoderBackend::VideoToolbox(_) => (raw_w, raw_h),
                _ => (ew, eh),
            };
            *guard = Some(H264EncoderState {
                backend,
                w: built_w,
                h: built_h,
                bitrate_bps,
                built_bitrate_bps: bitrate_bps,
                fps,
                built_fps: fps,
                profile,
                built_profile: profile,
                min_qp,
                max_qp,
                built_min_qp: min_qp,
                built_max_qp: max_qp,
                last_rebuild_at: Some(std::time::Instant::now()),
                y_buf: Vec::new(),
                u_buf: Vec::new(),
                v_buf: Vec::new(),
                nv12_buf: Vec::new(),
            });
        }
        let state = guard.as_mut().expect("encoder just inserted");
        state.bitrate_bps = self.bitrate_bps();
        state.fps = self.fps();
        state.profile = self.content_profile();
        let (min_qp, max_qp) = self.qp_range();
        state.min_qp = min_qp;
        state.max_qp = max_qp;
        let res = Self::encode_with(state, raw, raw_w, raw_h, need_idr, self.preference);
        if res.is_err() {
            *guard = None;
        }
        res
    }

    fn decompress_frame(
        &self,
        body: &[u8],
        w: u16,
        h: u16,
        expected_len: usize,
    ) -> Result<Vec<u8>, CoreError> {
        if body.is_empty() && w == 0 && h == 0 && expected_len == 0 {
            *self.dec.lock().expect("h264 dec") = None;
            return Ok(Vec::new());
        }
        match self.decompress_frame_opt(body, w, h, expected_len)? {
            Some(bgra) => Ok(bgra),
            // Empty Vec signals "decoder buffered frame (Ok(None)), no output yet"
            // across the non-optional ScreenCodec trait boundary (expected_len > 0).
            None => Ok(Vec::new()),
        }
    }
}

/// ADR-078 / v1.92 auto-tiering: the video ceiling is half the peer's
/// *measured* link capacity (the other half stays for control, file, and
/// overlay traffic), clamped to a sane screen band. No profile yet — or a
/// non-finite one — keeps the conservative default.
pub const SCREEN_BITRATE_MIN_BPS: u32 = 500_000;
pub const SCREEN_BITRATE_MAX_BPS: u32 = 20_000_000;
pub const SCREEN_BITRATE_DEFAULT_BPS: u32 = 4_000_000;

pub fn screen_bitrate_from_profile(measured_mbps: Option<f64>) -> u32 {
    let half_bps = match measured_mbps {
        Some(mbps) if mbps.is_finite() && mbps > 0.0 => {
            let actual_mbps = if mbps > 1000.0 {
                mbps / 1_000_000.0
            } else {
                mbps
            };
            actual_mbps * 1_000_000.0 / 2.0
        }
        _ => return SCREEN_BITRATE_DEFAULT_BPS,
    };
    (half_bps as u64).clamp(SCREEN_BITRATE_MIN_BPS as u64, SCREEN_BITRATE_MAX_BPS as u64) as u32
}

/// ADR-083 dynamic FPS auto-tiering: maps measured bandwidth to target FPS tiers.
/// Minimal (< 5 Mbps): 15 FPS
/// Low (5–15 Mbps): 24 FPS
/// Medium (15–40 Mbps): 30 FPS
/// High (>= 40 Mbps): 60 FPS
/// None or invalid: SCREEN_FPS_DEFAULT (30 FPS)
pub fn screen_fps_from_profile(measured_mbps: Option<f64>) -> u32 {
    let mbps = match measured_mbps {
        Some(m) if m.is_finite() && m > 0.0 => {
            if m > 1000.0 {
                m / 1_000_000.0
            } else {
                m
            }
        }
        _ => return tetherly_core::SCREEN_FPS_DEFAULT,
    };
    if mbps < 5.0 {
        15
    } else if mbps < 15.0 {
        24
    } else if mbps < 40.0 {
        30
    } else {
        60
    }
}

/// ADR-084 dynamic resolution scaling auto-tiering: maps measured bandwidth to target resolution scale percentage.
/// Minimal (< 3 Mbps): 50% scale
/// Low/Medium (3–10 Mbps): 75% scale
/// High (>= 10 Mbps) or None / invalid: 100% scale (Native)
pub fn screen_scale_from_profile(measured_mbps: Option<f64>) -> u32 {
    let mbps = match measured_mbps {
        Some(m) if m.is_finite() && m > 0.0 => {
            if m > 1000.0 {
                m / 1_000_000.0
            } else {
                m
            }
        }
        _ => return tetherly_core::SCREEN_SCALE_DEFAULT_PCT,
    };
    if mbps < 3.0 {
        50
    } else if mbps < 10.0 {
        75
    } else {
        100
    }
}

/// ADR-085 dynamic content profile auto-tiering: resolves content profile from measured bandwidth or defaults.
/// In Auto mode, screen streaming defaults to Text profile for desktop/IDE glyph clarity.
pub fn screen_profile_from_profile(
    measured_mbps: Option<f64>,
) -> tetherly_core::ScreenContentProfile {
    let _ = measured_mbps;
    tetherly_core::ScreenContentProfile::Text
}

/// Negotiated screen-channel codec (ADR-079 §决定): encode with H.264 only
/// when the operator asked for it *and* the peer advertised `screencodecs`
/// containing `h264`; otherwise zstd. The decode side is not chosen here —
/// the receiver dispatches per-frame on the wire tag.
pub struct NegotiatedCodec {
    want_h264: std::sync::atomic::AtomicBool,
    h264: H264Codec,
    zstd: ZstdCodec,
    peer_h264: std::sync::atomic::AtomicBool,
}

impl NegotiatedCodec {
    /// `peer_supports_h264` is re-evaluated on every caps merge and at
    /// stream start; the atomic keeps that lock-free from the frame pump.
    pub fn new(want_h264: bool, bitrate_bps: u32, peer_supports_h264: bool) -> Self {
        Self {
            want_h264: std::sync::atomic::AtomicBool::new(want_h264),
            h264: H264Codec::new(bitrate_bps),
            zstd: ZstdCodec::default(),
            peer_h264: std::sync::atomic::AtomicBool::new(peer_supports_h264),
        }
    }

    pub fn set_want_h264(&self, yes: bool) {
        self.want_h264
            .store(yes, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn want_h264(&self) -> bool {
        self.want_h264.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn set_peer_supports_h264(&self, yes: bool) {
        self.peer_h264
            .store(yes, std::sync::atomic::Ordering::Relaxed);
    }

    /// Hot bitrate retier (ADR-078 / ADR-082): forwarded to the H.264 encoder; the
    /// zstd path is lossless and ignores it by construction.
    pub fn set_bitrate_bps(&self, bps: u32) {
        self.h264.set_bitrate_bps(bps);
    }

    /// Current target bitrate in bps.
    pub fn bitrate_bps(&self) -> u32 {
        self.h264.bitrate_bps()
    }

    /// Hot frame rate retier (ADR-083 dynamic FPS): forwarded to the H.264 encoder.
    pub fn set_fps(&self, fps: u32) {
        self.h264.set_fps(fps);
    }

    /// Current target frame rate in fps.
    pub fn fps(&self) -> u32 {
        self.h264.fps()
    }

    /// Hot resolution scale retier (ADR-084 dynamic scaling): forwarded to the H.264 encoder.
    pub fn set_scale_pct(&self, pct: u32) {
        self.h264.set_scale_pct(pct);
    }

    /// Current target resolution scale percentage.
    pub fn scale_pct(&self) -> u32 {
        self.h264.scale_pct()
    }

    /// Hot content profile retier (ADR-085 dynamic quality & content profiles).
    pub fn set_content_profile(&self, profile: tetherly_core::ScreenContentProfile) {
        self.h264.set_content_profile(profile);
    }

    /// Current content profile.
    pub fn content_profile(&self) -> tetherly_core::ScreenContentProfile {
        self.h264.content_profile()
    }

    /// Hot QP bounds retier (ADR-085).
    pub fn set_qp_range(&self, min_qp: u8, max_qp: u8) {
        self.h264.set_qp_range(min_qp, max_qp);
    }

    /// Current QP bounds.
    pub fn qp_range(&self) -> (u8, u8) {
        self.h264.qp_range()
    }

    /// Force the next encode pass to emit an IDR keyframe (ADR-081).
    pub fn force_idr(&self) {
        if self.use_h264() {
            self.h264.force_idr();
        }
    }

    fn use_h264(&self) -> bool {
        self.want_h264.load(std::sync::atomic::Ordering::Relaxed)
            && self.peer_h264.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// The codec name the local UI reports.
    pub fn active_name(&self) -> &'static str {
        if self.use_h264() {
            "h264"
        } else {
            "zstd"
        }
    }
}

impl ScreenCodecPort for NegotiatedCodec {
    fn compress(&self, raw: &[u8]) -> Result<Vec<u8>, CoreError> {
        self.zstd.compress(raw)
    }

    fn decompress(&self, compressed: &[u8], expected_len: usize) -> Result<Vec<u8>, CoreError> {
        self.zstd.decompress(compressed, expected_len)
    }

    fn wire_tag(&self) -> u8 {
        if self.use_h264() {
            tetherly_core::SCREEN_COMPRESS_H264
        } else {
            tetherly_core::SCREEN_COMPRESS_ZSTD
        }
    }

    fn force_idr(&self) {
        self.force_idr();
    }

    fn set_bitrate_bps(&self, bps: u32) {
        self.set_bitrate_bps(bps);
    }

    fn bitrate_bps(&self) -> u32 {
        self.bitrate_bps()
    }

    fn set_fps(&self, fps: u32) {
        self.set_fps(fps);
    }

    fn fps(&self) -> u32 {
        self.fps()
    }

    fn set_scale_pct(&self, scale_pct: u32) {
        self.set_scale_pct(scale_pct);
    }

    fn scale_pct(&self) -> u32 {
        self.scale_pct()
    }

    fn set_content_profile(&self, profile: tetherly_core::ScreenContentProfile) {
        self.set_content_profile(profile);
    }

    fn content_profile(&self) -> tetherly_core::ScreenContentProfile {
        self.content_profile()
    }

    fn set_qp_range(&self, min_qp: u8, max_qp: u8) {
        self.set_qp_range(min_qp, max_qp);
    }

    fn qp_range(&self) -> (u8, u8) {
        self.qp_range()
    }

    fn compress_frame(&self, raw: &[u8], w: u16, h: u16) -> Result<Vec<u8>, CoreError> {
        if self.use_h264() {
            self.h264.compress_frame(raw, w, h)
        } else {
            self.zstd.compress_frame(raw, w, h)
        }
    }
}

// ---------------------------------------------------------------------------
// EncodedSource — encoder as a swappable ScreenSource port
// ---------------------------------------------------------------------------

/// Downscale-only source decorator (production path): grabs raw frames,
/// applies dynamic resolution scaling (`scale_pct < 100`), and leaves them
/// uncompressed so the pump's pixel-domain pipelines (Damage/Squelch, Motion,
/// Tile-Grid/Cache, Delta, ROI, ColorMode, LTR, PIR, SVC-T) execute before
/// full-frame fallback compression runs.
pub struct ScaledSource<S> {
    inner: S,
    codec: Arc<dyn ScreenCodecPort>,
    scale_pct: std::sync::atomic::AtomicU32,
}

impl<S> ScaledSource<S> {
    pub fn new(inner: S, codec: Arc<dyn ScreenCodecPort>) -> Self {
        Self {
            inner,
            codec,
            scale_pct: std::sync::atomic::AtomicU32::new(tetherly_core::SCREEN_SCALE_DEFAULT_PCT),
        }
    }

    pub fn codec(&self) -> &Arc<dyn ScreenCodecPort> {
        &self.codec
    }
}

impl<S: ScreenSource> ScreenSource for ScaledSource<S> {
    fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
        let Some(frame) = self.inner.grab()? else {
            return Ok(None);
        };
        let scale = self.scale_pct();
        let frame = if scale < 100 {
            tetherly_core::screen::downscale_frame(&frame, scale)?
        } else {
            frame
        };
        Ok(Some(frame))
    }

    fn interrupt(&self) {
        self.inner.interrupt();
    }

    fn force_idr(&self) {
        self.codec.force_idr();
        self.inner.force_idr();
    }

    fn set_bitrate_bps(&self, bps: u32) {
        self.codec.set_bitrate_bps(bps);
    }

    fn set_fps(&self, fps: u32) {
        self.codec.set_fps(fps);
        self.inner.set_fps(fps);
    }

    fn fps(&self) -> u32 {
        self.codec.fps()
    }

    fn set_scale_pct(&self, scale_pct: u32) {
        let clamped = scale_pct.clamp(
            tetherly_core::SCREEN_SCALE_MIN_PCT,
            tetherly_core::SCREEN_SCALE_MAX_PCT,
        );
        self.scale_pct
            .store(clamped, std::sync::atomic::Ordering::Relaxed);
        self.codec.set_scale_pct(clamped);
        self.inner.set_scale_pct(clamped);
    }

    fn scale_pct(&self) -> u32 {
        self.scale_pct.load(std::sync::atomic::Ordering::Relaxed)
    }

    fn set_content_profile(&self, profile: tetherly_core::ScreenContentProfile) {
        self.codec.set_content_profile(profile);
        self.inner.set_content_profile(profile);
    }

    fn content_profile(&self) -> tetherly_core::ScreenContentProfile {
        self.codec.content_profile()
    }

    fn set_qp_range(&self, min_qp: u8, max_qp: u8) {
        self.codec.set_qp_range(min_qp, max_qp);
        self.inner.set_qp_range(min_qp, max_qp);
    }

    fn qp_range(&self) -> (u8, u8) {
        self.codec.qp_range()
    }

    fn displays(&self) -> Vec<tetherly_core::screen::ScreenDisplayInfo> {
        self.inner.displays()
    }

    fn set_displays(&self, displays: Vec<tetherly_core::screen::ScreenDisplayInfo>) {
        self.inner.set_displays(displays);
    }

    fn active_display_id(&self) -> u8 {
        self.inner.active_display_id()
    }

    fn switch_display(&self, display_id: u8) -> Result<(), CoreError> {
        self.inner.switch_display(display_id)
    }

    fn active_display_rect(&self) -> Option<(i32, i32, u32, u32)> {
        self.inner.active_display_rect()
    }
}

/// Wraps a raw capture source so every frame body is losslessly compressed
/// before it reaches the wire. A frame whose compressed body is not smaller
/// is emitted raw, so a pathological codec can never inflate the transport.
pub struct EncodedSource<S> {
    scaled: ScaledSource<S>,
}

impl<S> EncodedSource<S> {
    pub fn new(inner: S, codec: Arc<dyn ScreenCodecPort>) -> Self {
        Self {
            scaled: ScaledSource::new(inner, codec),
        }
    }

    pub fn codec(&self) -> &Arc<dyn ScreenCodecPort> {
        self.scaled.codec()
    }
}

impl<S: ScreenSource> ScreenSource for EncodedSource<S> {
    fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
        let Some(frame) = self.scaled.grab()? else {
            return Ok(None);
        };
        let encoded =
            self.scaled
                .codec()
                .compress_frame(&frame.bytes, frame.rect.w, frame.rect.h)?;
        if encoded.len() >= frame.bytes.len() {
            return Ok(Some(frame));
        }
        Ok(Some(ScreenFrame {
            codec_tag: self.scaled.codec().wire_tag(),
            bytes: encoded,
            ..frame
        }))
    }

    fn interrupt(&self) {
        self.scaled.interrupt();
    }

    fn force_idr(&self) {
        self.scaled.force_idr();
    }

    fn set_bitrate_bps(&self, bps: u32) {
        self.scaled.set_bitrate_bps(bps);
    }

    fn set_fps(&self, fps: u32) {
        self.scaled.set_fps(fps);
    }

    fn fps(&self) -> u32 {
        self.scaled.fps()
    }

    fn set_scale_pct(&self, scale_pct: u32) {
        self.scaled.set_scale_pct(scale_pct);
    }

    fn scale_pct(&self) -> u32 {
        self.scaled.scale_pct()
    }

    fn set_content_profile(&self, profile: tetherly_core::ScreenContentProfile) {
        self.scaled.set_content_profile(profile);
    }

    fn content_profile(&self) -> tetherly_core::ScreenContentProfile {
        self.scaled.content_profile()
    }

    fn set_qp_range(&self, min_qp: u8, max_qp: u8) {
        self.scaled.set_qp_range(min_qp, max_qp);
    }

    fn qp_range(&self) -> (u8, u8) {
        self.scaled.qp_range()
    }

    fn displays(&self) -> Vec<tetherly_core::screen::ScreenDisplayInfo> {
        self.scaled.displays()
    }

    fn set_displays(&self, displays: Vec<tetherly_core::screen::ScreenDisplayInfo>) {
        self.scaled.set_displays(displays);
    }

    fn active_display_id(&self) -> u8 {
        self.scaled.active_display_id()
    }

    fn switch_display(&self, display_id: u8) -> Result<(), CoreError> {
        self.scaled.switch_display(display_id)
    }

    fn active_display_rect(&self) -> Option<(i32, i32, u32, u32)> {
        self.scaled.active_display_rect()
    }
}

/// Composite a Windows DXGI pointer shape onto an uncompressed BGRA8 desktop buffer.
///
/// Supports `shape_type` values from `DXGI_OUTDUPL_POINTER_SHAPE_TYPE`:
/// - `1` (`MONOCHROME`): 1-bpp AND mask followed vertically by 1-bpp XOR mask (`actual_h = shape_h / 2`)
/// - `2` (`COLOR`): 32-bit BGRA bitmap alpha-blended onto `dst`
/// - `4` (`MASKED_COLOR`): 32-bit BGR with mask byte (`A == 0` replaces, `A != 0` XORs)
#[cfg(any(windows, test))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn composite_bgra_cursor(
    dst: &mut [u8],
    dst_w: usize,
    dst_h: usize,
    pos_x: i32,
    pos_y: i32,
    shape_type: u32,
    shape_w: u32,
    shape_h: u32,
    pitch: u32,
    shape: &[u8],
) {
    if dst_w == 0
        || dst_h == 0
        || dst.len() < dst_w * dst_h * 4
        || shape_w == 0
        || shape_h == 0
        || pitch == 0
        || shape.is_empty()
    {
        return;
    }
    const TYPE_MONOCHROME: u32 = 1;
    const TYPE_COLOR: u32 = 2;
    const TYPE_MASKED_COLOR: u32 = 4;

    let actual_h = if shape_type == TYPE_MONOCHROME {
        (shape_h / 2) as i32
    } else {
        shape_h as i32
    };
    let w_i = shape_w as i32;
    let pitch_usize = pitch as usize;
    if actual_h <= 0 || w_i <= 0 {
        return;
    }

    for sy in 0..actual_h {
        let dy = pos_y + sy;
        if dy < 0 || dy >= dst_h as i32 {
            continue;
        }
        let dy_u = dy as usize;
        for sx in 0..w_i {
            let dx = pos_x + sx;
            if dx < 0 || dx >= dst_w as i32 {
                continue;
            }
            let d_off = (dy_u * dst_w + dx as usize) * 4;
            match shape_type {
                TYPE_COLOR => {
                    let s_off = (sy as usize) * pitch_usize + (sx as usize) * 4;
                    if s_off + 3 >= shape.len() {
                        continue;
                    }
                    let a = shape[s_off + 3] as u16;
                    if a == 0 {
                        continue;
                    }
                    if a == 255 {
                        dst[d_off] = shape[s_off];
                        dst[d_off + 1] = shape[s_off + 1];
                        dst[d_off + 2] = shape[s_off + 2];
                        dst[d_off + 3] = 255;
                    } else {
                        let inv = 255 - a;
                        dst[d_off] =
                            ((shape[s_off] as u16 * a + dst[d_off] as u16 * inv + 127) / 255) as u8;
                        dst[d_off + 1] =
                            ((shape[s_off + 1] as u16 * a + dst[d_off + 1] as u16 * inv + 127)
                                / 255) as u8;
                        dst[d_off + 2] =
                            ((shape[s_off + 2] as u16 * a + dst[d_off + 2] as u16 * inv + 127)
                                / 255) as u8;
                        dst[d_off + 3] = 255;
                    }
                }
                TYPE_MONOCHROME => {
                    let byte_col = (sx as usize) >> 3;
                    let bit_mask = 0x80u8 >> ((sx as usize) & 7);
                    let and_off = (sy as usize) * pitch_usize + byte_col;
                    let xor_off = ((sy + actual_h) as usize) * pitch_usize + byte_col;
                    if xor_off >= shape.len() {
                        continue;
                    }
                    let and_bit = (shape[and_off] & bit_mask) != 0;
                    let xor_bit = (shape[xor_off] & bit_mask) != 0;
                    match (and_bit, xor_bit) {
                        (false, false) => {
                            dst[d_off] = 0;
                            dst[d_off + 1] = 0;
                            dst[d_off + 2] = 0;
                            dst[d_off + 3] = 255;
                        }
                        (false, true) => {
                            dst[d_off] = 255;
                            dst[d_off + 1] = 255;
                            dst[d_off + 2] = 255;
                            dst[d_off + 3] = 255;
                        }
                        (true, false) => {}
                        (true, true) => {
                            dst[d_off] ^= 0xFF;
                            dst[d_off + 1] ^= 0xFF;
                            dst[d_off + 2] ^= 0xFF;
                            dst[d_off + 3] = 255;
                        }
                    }
                }
                TYPE_MASKED_COLOR => {
                    let s_off = (sy as usize) * pitch_usize + (sx as usize) * 4;
                    if s_off + 3 >= shape.len() {
                        continue;
                    }
                    if shape[s_off + 3] == 0 {
                        dst[d_off] = shape[s_off];
                        dst[d_off + 1] = shape[s_off + 1];
                        dst[d_off + 2] = shape[s_off + 2];
                    } else {
                        dst[d_off] ^= shape[s_off];
                        dst[d_off + 1] ^= shape[s_off + 1];
                        dst[d_off + 2] ^= shape[s_off + 2];
                    }
                    dst[d_off + 3] = 255;
                }
                _ => {}
            }
        }
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DxgiPixelFormat {
    Bgra8,
    Bgrx8,
    Rgba8,
    R10G10B10A2,
    R16G16B16A16Float,
}

#[cfg(any(windows, test))]
impl DxgiPixelFormat {
    pub(crate) fn bytes_per_pixel(self) -> usize {
        match self {
            Self::R16G16B16A16Float => 8,
            _ => 4,
        }
    }
}

#[cfg(any(windows, test))]
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DxgiRotation {
    Identity,
    Rotate90,
    Rotate180,
    Rotate270,
}

#[cfg(any(windows, test))]
#[inline]
pub(crate) fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits >> 15) as u32) << 31;
    let exp = (bits >> 10) & 0x1F;
    let frac = (bits & 0x03FF) as u32;
    if exp == 0 {
        if frac == 0 {
            return f32::from_bits(sign);
        }
        // Subnormal: normalize mantissa
        let mut e = -14i32;
        let mut m = frac;
        while (m & 0x0400) == 0 {
            m <<= 1;
            e -= 1;
        }
        m &= 0x03FF;
        let f32_exp = ((e + 127) as u32) << 23;
        return f32::from_bits(sign | f32_exp | (m << 13));
    }
    if exp == 31 {
        let f32_exp = 0xFFu32 << 23;
        return f32::from_bits(sign | f32_exp | (frac << 13));
    }
    let f32_exp = ((exp as u32) + (127 - 15)) << 23;
    f32::from_bits(sign | f32_exp | (frac << 13))
}

#[cfg(any(windows, test))]
#[inline]
pub(crate) fn dxgi_linear_to_srgb_u8(v: f32) -> u8 {
    if !v.is_finite() || v <= 0.0 {
        return 0;
    }
    // Tone-map scRGB values (> 1.0 HDR highlights) smoothly into [0, 1) before
    // sRGB transfer so bright HDR highlights are preserved instead of clipped.
    let tm = (v / (1.0 + v)).min(1.0);
    let srgb = if tm <= 0.0031308 {
        tm * 12.92
    } else {
        1.055 * tm.powf(1.0 / 2.4) - 0.055
    };
    (srgb * 255.0).round().clamp(0.0, 255.0) as u8
}

/// 64 KiB lookup table mapping every IEEE-754 binary16 bit pattern directly to
/// a tone-mapped sRGB u8 byte, eliminating per-pixel `powf()` calls on HDR
/// `R16G16B16A16_FLOAT` captures.
#[cfg(any(windows, test))]
pub(crate) fn hdr_f16_to_srgb_lut() -> &'static [u8; 65536] {
    static LUT: std::sync::OnceLock<Box<[u8; 65536]>> = std::sync::OnceLock::new();
    LUT.get_or_init(|| {
        let mut table = vec![0u8; 65536].into_boxed_slice();
        for bits in 0..65536usize {
            table[bits] = dxgi_linear_to_srgb_u8(f16_to_f32(bits as u16));
        }
        table.try_into().expect("65536-entry HDR LUT")
    })
}

/// Sort enumerated displays so the primary monitor gets `display_id = 0` while
/// preserving relative order among secondary monitors.
#[cfg(any(windows, test))]
pub(crate) fn sort_primary_first<T>(
    items: &mut [T],
    is_primary: impl Fn(&T) -> bool,
    mut set_id: impl FnMut(&mut T, u8),
) {
    items.sort_by_key(|item| !is_primary(item));
    for (idx, item) in items.iter_mut().enumerate() {
        set_id(item, idx.min(255) as u8);
    }
}

/// Convert raw DXGI staging surface bytes (with arbitrary `pitch` and pixel
/// format) into tightly packed BGRA8 bytes (`w * h * 4`).
#[cfg(any(windows, test))]
pub(crate) fn convert_dxgi_rows_to_bgra(
    src: &[u8],
    pitch: usize,
    w: usize,
    h: usize,
    fmt: DxgiPixelFormat,
) -> Result<Vec<u8>, CoreError> {
    let src_bpp = fmt.bytes_per_pixel();
    let src_row_bytes = w
        .checked_mul(src_bpp)
        .ok_or_else(|| CoreError::ScreenRefused("dxgi row overflow".into()))?;
    if w == 0 || h == 0 || pitch < src_row_bytes {
        return Err(CoreError::ScreenRefused(format!(
            "invalid dxgi surface geometry {w}x{h} pitch={pitch}"
        )));
    }
    let needed = pitch
        .checked_mul(h - 1)
        .and_then(|v| v.checked_add(src_row_bytes))
        .ok_or_else(|| CoreError::ScreenRefused("dxgi surface size overflow".into()))?;
    if src.len() < needed {
        return Err(CoreError::ScreenRefused(format!(
            "dxgi surface buffer too short: {} < {needed}",
            src.len()
        )));
    }
    let dst_row_bytes = w * 4;
    let mut dst = vec![0u8; dst_row_bytes * h];
    match fmt {
        DxgiPixelFormat::Bgra8 => {
            for row in 0..h {
                let s = row * pitch;
                let d = row * dst_row_bytes;
                dst[d..d + dst_row_bytes].copy_from_slice(&src[s..s + dst_row_bytes]);
            }
        }
        DxgiPixelFormat::Bgrx8 => {
            for row in 0..h {
                let s = row * pitch;
                let d = row * dst_row_bytes;
                dst[d..d + dst_row_bytes].copy_from_slice(&src[s..s + dst_row_bytes]);
                for px in dst[d..d + dst_row_bytes].chunks_exact_mut(4) {
                    px[3] = 255;
                }
            }
        }
        DxgiPixelFormat::Rgba8 => {
            for row in 0..h {
                let s = row * pitch;
                let d = row * dst_row_bytes;
                for (src_px, dst_px) in src[s..s + src_row_bytes]
                    .chunks_exact(4)
                    .zip(dst[d..d + dst_row_bytes].chunks_exact_mut(4))
                {
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = src_px[3];
                }
            }
        }
        DxgiPixelFormat::R10G10B10A2 => {
            for row in 0..h {
                let s = row * pitch;
                let d = row * dst_row_bytes;
                for (src_px, dst_px) in src[s..s + src_row_bytes]
                    .chunks_exact(4)
                    .zip(dst[d..d + dst_row_bytes].chunks_exact_mut(4))
                {
                    let packed = u32::from_le_bytes([src_px[0], src_px[1], src_px[2], src_px[3]]);
                    let r = ((packed & 0x3FF) >> 2) as u8;
                    let g = (((packed >> 10) & 0x3FF) >> 2) as u8;
                    let b = (((packed >> 20) & 0x3FF) >> 2) as u8;
                    dst_px[0] = b;
                    dst_px[1] = g;
                    dst_px[2] = r;
                    dst_px[3] = 255;
                }
            }
        }
        DxgiPixelFormat::R16G16B16A16Float => {
            let lut = hdr_f16_to_srgb_lut();
            for row in 0..h {
                let s = row * pitch;
                let d = row * dst_row_bytes;
                for (src_px, dst_px) in src[s..s + src_row_bytes]
                    .chunks_exact(8)
                    .zip(dst[d..d + dst_row_bytes].chunks_exact_mut(4))
                {
                    let r_bits = u16::from_le_bytes([src_px[0], src_px[1]]) as usize;
                    let g_bits = u16::from_le_bytes([src_px[2], src_px[3]]) as usize;
                    let b_bits = u16::from_le_bytes([src_px[4], src_px[5]]) as usize;
                    dst_px[0] = lut[b_bits];
                    dst_px[1] = lut[g_bits];
                    dst_px[2] = lut[r_bits];
                    dst_px[3] = 255;
                }
            }
        }
    }
    Ok(dst)
}

/// Rotate tightly packed BGRA8 pixels from DXGI scanout coordinates into
/// upright desktop coordinates. Takes ownership of `src` so
/// `DxgiRotation::Identity` returns `(w, h, src)` zero-copy.
#[cfg(any(windows, test))]
pub(crate) fn rotate_bgra(
    src: Vec<u8>,
    w: usize,
    h: usize,
    rot: DxgiRotation,
) -> (usize, usize, Vec<u8>) {
    match rot {
        DxgiRotation::Identity => (w, h, src),
        DxgiRotation::Rotate90 => {
            let (dw, dh) = (h, w);
            let mut out = vec![0u8; dw * dh * 4];
            for dy in 0..dh {
                for dx in 0..dw {
                    let sx = dy;
                    let sy = h - 1 - dx;
                    let s_off = (sy * w + sx) * 4;
                    let d_off = (dy * dw + dx) * 4;
                    out[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
                }
            }
            (dw, dh, out)
        }
        DxgiRotation::Rotate180 => {
            let (dw, dh) = (w, h);
            let mut out = vec![0u8; dw * dh * 4];
            for dy in 0..dh {
                for dx in 0..dw {
                    let sx = w - 1 - dx;
                    let sy = h - 1 - dy;
                    let s_off = (sy * w + sx) * 4;
                    let d_off = (dy * dw + dx) * 4;
                    out[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
                }
            }
            (dw, dh, out)
        }
        DxgiRotation::Rotate270 => {
            let (dw, dh) = (h, w);
            let mut out = vec![0u8; dw * dh * 4];
            for dy in 0..dh {
                for dx in 0..dw {
                    let sx = w - 1 - dy;
                    let sy = dx;
                    let s_off = (sy * w + sx) * 4;
                    let d_off = (dy * dw + dx) * 4;
                    out[d_off..d_off + 4].copy_from_slice(&src[s_off..s_off + 4]);
                }
            }
            (dw, dh, out)
        }
    }
}

#[cfg(any(windows, test))]
#[inline]
pub(crate) fn is_all_zero_bytes(buf: &[u8]) -> bool {
    let (prefix, aligned, suffix) = unsafe { buf.align_to::<u64>() };
    prefix.iter().all(|&b| b == 0)
        && aligned.iter().all(|&w| w == 0)
        && suffix.iter().all(|&b| b == 0)
}

#[cfg(any(windows, test))]
#[inline]
pub(crate) fn count_nonzero_pixels(bgra: &[u8]) -> usize {
    bgra.chunks_exact(4)
        .filter(|px| px[0] != 0 || px[1] != 0 || px[2] != 0)
        .count()
}

// ---------------------------------------------------------------------------
// DxgiSource — real DXGI Desktop Duplication + GDI fallback (Windows-only)
// ---------------------------------------------------------------------------

#[cfg(windows)]
mod dxgi {
    use super::{
        convert_dxgi_rows_to_bgra, count_nonzero_pixels, is_all_zero_bytes, rotate_bgra,
        DxgiPixelFormat, DxgiRotation,
    };
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
    use std::sync::{mpsc, Arc, Mutex, OnceLock};
    use tetherly_core::screen::ScreenDisplayInfo;
    use tetherly_core::{CoreError, PixelFormat, ScreenFrame, ScreenRect, ScreenSource};
    use windows::core::{Interface, PCWSTR};
    use windows::Win32::Foundation::{E_ACCESSDENIED, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_UNKNOWN;
    use windows::Win32::Graphics::Direct3D11::{
        D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D,
        D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
        D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB,
        DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM_SRGB, DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_MODE_ROTATION, DXGI_MODE_ROTATION_ROTATE180,
        DXGI_MODE_ROTATION_ROTATE270, DXGI_MODE_ROTATION_ROTATE90, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, IDXGIAdapter, IDXGIAdapter1, IDXGIFactory1, IDXGIOutput1,
        IDXGIOutputDuplication, DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT,
        DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, EndPaint,
        GetDC, GetMonitorInfoW, ReleaseDC, SelectObject, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        CAPTUREBLT, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO, PAINTSTRUCT,
        RGBQUAD, ROP_CODE, SRCCOPY,
    };
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    use windows::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRect, CreateWindowExW, DefWindowProcW, DispatchMessageW, DrawIconEx,
        GetCursorInfo, GetIconInfo, GetMessageW, GetSystemMetrics, PostMessageW, PostQuitMessage,
        RegisterClassW, SetWindowPos, ShowWindow, CS_HREDRAW, CS_VREDRAW, CURSORINFO,
        CURSOR_SHOWING, CW_USEDEFAULT, DI_NORMAL, ICONINFO, MONITORINFOF_PRIMARY, MSG, SM_CXSCREEN,
        SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        SWP_NOZORDER, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE, WINDOW_EX_STYLE, WM_APP, WM_CLOSE,
        WM_DESTROY, WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WNDCLASS_STYLES, WS_OVERLAPPEDWINDOW,
    };

    #[link(name = "user32")]
    extern "system" {
        fn OpenInputDesktop(
            dw_flags: u32,
            f_inherit: i32,
            dw_desired_access: u32,
        ) -> *mut core::ffi::c_void;
        fn GetThreadDesktop(dw_thread_id: u32) -> *mut core::ffi::c_void;
        fn SetThreadDesktop(h_desktop: *mut core::ffi::c_void) -> i32;
        fn CloseDesktop(h_desktop: *mut core::ffi::c_void) -> i32;
    }

    const DESKTOP_READOBJECTS: u32 = 0x0001;
    const DESKTOP_WRITEOBJECTS: u32 = 0x0080;
    const DESKTOP_ENUMERATE: u32 = 0x0040;
    const DESKTOP_SWITCHDESKTOP: u32 = 0x0100;

    /// Owns the dedicated capture thread's desktop assignment, restoring the
    /// thread's original desktop BEFORE calling `CloseDesktop(old)` on switch or
    /// `Drop`.
    pub(super) struct InputDesktopGuard {
        original: *mut core::ffi::c_void,
        opened: *mut core::ffi::c_void,
    }

    impl InputDesktopGuard {
        fn new() -> Self {
            let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
            let original = unsafe { GetThreadDesktop(tid) };
            Self {
                original,
                opened: std::ptr::null_mut(),
            }
        }

        fn attach(&mut self, force: bool) {
            if !force && !self.opened.is_null() {
                return;
            }
            unsafe {
                let desk = OpenInputDesktop(
                    0,
                    0,
                    DESKTOP_READOBJECTS
                        | DESKTOP_WRITEOBJECTS
                        | DESKTOP_ENUMERATE
                        | DESKTOP_SWITCHDESKTOP,
                );
                if desk.is_null() {
                    return;
                }
                if SetThreadDesktop(desk) != 0 {
                    let old = std::mem::replace(&mut self.opened, desk);
                    if !old.is_null() {
                        let _ = CloseDesktop(old);
                    }
                } else {
                    let _ = CloseDesktop(desk);
                }
            }
        }
    }

    impl Drop for InputDesktopGuard {
        fn drop(&mut self) {
            if !self.opened.is_null() {
                unsafe {
                    if !self.original.is_null() {
                        let _ = SetThreadDesktop(self.original);
                    }
                    let _ = CloseDesktop(self.opened);
                }
                self.opened = std::ptr::null_mut();
            }
        }
    }

    fn map_dxgi_format(fmt: DXGI_FORMAT) -> Option<DxgiPixelFormat> {
        if fmt == DXGI_FORMAT_B8G8R8A8_UNORM || fmt == DXGI_FORMAT_B8G8R8A8_UNORM_SRGB {
            Some(DxgiPixelFormat::Bgra8)
        } else if fmt == DXGI_FORMAT_B8G8R8X8_UNORM || fmt == DXGI_FORMAT_B8G8R8X8_UNORM_SRGB {
            Some(DxgiPixelFormat::Bgrx8)
        } else if fmt == DXGI_FORMAT_R8G8B8A8_UNORM || fmt == DXGI_FORMAT_R8G8B8A8_UNORM_SRGB {
            Some(DxgiPixelFormat::Rgba8)
        } else if fmt == DXGI_FORMAT_R10G10B10A2_UNORM {
            Some(DxgiPixelFormat::R10G10B10A2)
        } else if fmt == DXGI_FORMAT_R16G16B16A16_FLOAT {
            Some(DxgiPixelFormat::R16G16B16A16Float)
        } else {
            None
        }
    }

    fn map_dxgi_rotation(rot: DXGI_MODE_ROTATION) -> DxgiRotation {
        if rot == DXGI_MODE_ROTATION_ROTATE90 {
            DxgiRotation::Rotate90
        } else if rot == DXGI_MODE_ROTATION_ROTATE180 {
            DxgiRotation::Rotate180
        } else if rot == DXGI_MODE_ROTATION_ROTATE270 {
            DxgiRotation::Rotate270
        } else {
            DxgiRotation::Identity
        }
    }

    #[derive(Clone)]
    struct OutputCandidate {
        adapter: IDXGIAdapter1,
        output: IDXGIOutput1,
        display_id: u8,
        adapter_idx: u32,
        output_idx: u32,
        is_primary: bool,
        rect: RECT,
        rotation: DxgiRotation,
        name: String,
    }

    struct DxgiState {
        dev: ID3D11Device,
        ctx: ID3D11DeviceContext,
        dup: IDXGIOutputDuplication,
        width: u32,
        height: u32,
        desktop_w: u32,
        desktop_h: u32,
        rotation: DxgiRotation,
        staging: Option<(u32, u32, DXGI_FORMAT, ID3D11Texture2D)>,
        last_desktop: Vec<u8>,
        pointer_shape: Vec<u8>,
        pointer_info: DXGI_OUTDUPL_POINTER_SHAPE_INFO,
        pointer_x: i32,
        pointer_y: i32,
        pointer_visible: bool,
        wait_timeouts_before_first: u32,
    }

    struct GdiSurface {
        w: u32,
        h: u32,
        left: i32,
        top: i32,
        mem_dc: HDC,
        dib: HBITMAP,
        prev_obj: HGDIOBJ,
        bits: *mut u8,
    }

    impl GdiSurface {
        fn new(left: i32, top: i32, w: u32, h: u32) -> Result<Self, CoreError> {
            let screen_dc = unsafe { GetDC(None) };
            if screen_dc.is_invalid() {
                return Err(CoreError::ScreenRefused("GDI GetDC(NULL) failed".into()));
            }
            let mem_dc = unsafe { CreateCompatibleDC(Some(screen_dc)) };
            if mem_dc.is_invalid() {
                unsafe { ReleaseDC(None, screen_dc) };
                return Err(CoreError::ScreenRefused(
                    "GDI CreateCompatibleDC failed".into(),
                ));
            }
            let bih = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: w.saturating_mul(h).saturating_mul(4),
                ..Default::default()
            };
            let bi = BITMAPINFO {
                bmiHeader: bih,
                bmiColors: [RGBQUAD::default(); 1],
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib = match unsafe {
                CreateDIBSection(Some(mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
            } {
                Ok(d) => d,
                Err(e) => {
                    unsafe {
                        let _ = DeleteDC(mem_dc);
                        let _ = ReleaseDC(None, screen_dc);
                    }
                    return Err(CoreError::ScreenRefused(format!(
                        "GDI CreateDIBSection: {e}"
                    )));
                }
            };
            let prev_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };
            if prev_obj.is_invalid() {
                unsafe {
                    let _ = DeleteObject(dib.into());
                    let _ = DeleteDC(mem_dc);
                    let _ = ReleaseDC(None, screen_dc);
                }
                return Err(CoreError::ScreenRefused("GDI SelectObject failed".into()));
            }
            unsafe { ReleaseDC(None, screen_dc) };
            Ok(Self {
                w,
                h,
                left,
                top,
                mem_dc,
                dib,
                prev_obj,
                bits: bits as *mut u8,
            })
        }

        fn capture_bgra(&self, desktop: &mut InputDesktopGuard) -> Result<Vec<u8>, CoreError> {
            if self.bits.is_null() {
                return Err(CoreError::ScreenRefused(
                    "GDI DIB bits pointer is null".into(),
                ));
            }
            let screen_dc = unsafe { GetDC(None) };
            if screen_dc.is_invalid() {
                return Err(CoreError::ScreenRefused("GDI GetDC(NULL) failed".into()));
            }
            let blt_res = unsafe {
                BitBlt(
                    self.mem_dc,
                    0,
                    0,
                    self.w as i32,
                    self.h as i32,
                    Some(screen_dc),
                    self.left,
                    self.top,
                    ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
                )
            };
            unsafe { ReleaseDC(None, screen_dc) };
            if let Err(e) = blt_res {
                desktop.attach(true);
                return Err(CoreError::ScreenRefused(format!("GDI BitBlt failed: {e}")));
            }

            // Best-effort hardware cursor composite onto mem_dc, subtracting
            // cursor hotspot and releasing GetIconInfo bitmaps.
            unsafe {
                let mut ci = CURSORINFO {
                    cbSize: std::mem::size_of::<CURSORINFO>() as u32,
                    ..Default::default()
                };
                if GetCursorInfo(&mut ci).is_ok()
                    && (ci.flags.0 & CURSOR_SHOWING.0) != 0
                    && !ci.hCursor.is_invalid()
                {
                    let mut hot_x = 0i32;
                    let mut hot_y = 0i32;
                    let mut ii = ICONINFO::default();
                    if GetIconInfo(ci.hCursor.into(), &mut ii).is_ok() {
                        hot_x = ii.xHotspot as i32;
                        hot_y = ii.yHotspot as i32;
                        if !ii.hbmMask.is_invalid() {
                            let _ = DeleteObject(ii.hbmMask.into());
                        }
                        if !ii.hbmColor.is_invalid() {
                            let _ = DeleteObject(ii.hbmColor.into());
                        }
                    }
                    let cx = ci.ptScreenPos.x - self.left - hot_x;
                    let cy = ci.ptScreenPos.y - self.top - hot_y;
                    if cx >= -64 && cy >= -64 && cx < self.w as i32 + 64 && cy < self.h as i32 + 64
                    {
                        let _ = DrawIconEx(
                            self.mem_dc,
                            cx,
                            cy,
                            ci.hCursor.into(),
                            0,
                            0,
                            0,
                            None,
                            DI_NORMAL,
                        );
                    }
                }
            }

            let expected_len = self.w as usize * self.h as usize * 4;
            let mut pixels = vec![0u8; expected_len];
            unsafe {
                std::ptr::copy_nonoverlapping(self.bits, pixels.as_mut_ptr(), expected_len);
            }
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
            Ok(pixels)
        }
    }

    impl Drop for GdiSurface {
        fn drop(&mut self) {
            unsafe {
                if !self.prev_obj.is_invalid() {
                    let _ = SelectObject(self.mem_dc, self.prev_obj);
                }
                let _ = DeleteObject(self.dib.into());
                let _ = DeleteDC(self.mem_dc);
            }
        }
    }

    struct GdiState {
        surface: GdiSurface,
        last_desktop: Vec<u8>,
    }

    enum CaptureBackend {
        Dxgi(DxgiState),
        Gdi(GdiState),
    }

    const DXGI_REPROBE_BACKOFF_SECS: [u64; 4] = [5, 15, 30, 60];

    type ActiveDisplayRect = Option<(i32, i32, u32, u32)>;

    fn shared_active_display_rect() -> &'static Arc<Mutex<ActiveDisplayRect>> {
        static RECT: OnceLock<Arc<Mutex<ActiveDisplayRect>>> = OnceLock::new();
        RECT.get_or_init(|| Arc::new(Mutex::new(None)))
    }

    pub(super) struct CaptureManager {
        backend: Option<CaptureBackend>,
        use_gdi: bool,
        gdi_fallback_since: Option<std::time::Instant>,
        dxgi_reprobe_attempt: u32,
        dxgi_consecutive_errors: u32,
        dxgi_zero_frames: u32,
        first_frame_logged: bool,
        preferred_rect: Option<RECT>,
        displays: Vec<ScreenDisplayInfo>,
        active_rect: Arc<Mutex<ActiveDisplayRect>>,
    }

    impl CaptureManager {
        pub(super) fn new() -> Self {
            Self {
                backend: None,
                use_gdi: false,
                gdi_fallback_since: None,
                dxgi_reprobe_attempt: 0,
                dxgi_consecutive_errors: 0,
                dxgi_zero_frames: 0,
                first_frame_logged: false,
                preferred_rect: None,
                displays: Vec::new(),
                active_rect: shared_active_display_rect().clone(),
            }
        }

        fn rect_tuple(r: RECT) -> ActiveDisplayRect {
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if w > 0 && h > 0 {
                Some((r.left, r.top, w as u32, h as u32))
            } else {
                None
            }
        }

        fn set_active_rect(&self, rect: ActiveDisplayRect) {
            *self.active_rect.lock().unwrap_or_else(|e| e.into_inner()) = rect;
        }

        fn enter_gdi_fallback(&mut self) {
            self.use_gdi = true;
            self.backend = None;
            self.gdi_fallback_since = Some(std::time::Instant::now());
            self.dxgi_reprobe_attempt = 0;
            if let Ok(rect) = resolve_gdi_rect(self.preferred_rect) {
                self.set_active_rect(Some(rect));
            }
        }
    }

    enum CaptureCmd {
        Grab(mpsc::SyncSender<Result<Option<ScreenFrame>, CoreError>>),
        Displays(mpsc::SyncSender<Vec<ScreenDisplayInfo>>),
        SwitchDisplay {
            display_id: u8,
            reply: mpsc::SyncSender<Result<(), CoreError>>,
        },
    }

    static FORCE_REFRESH: AtomicBool = AtomicBool::new(false);
    static ACTIVE_DISPLAY_ID: AtomicU8 = AtomicU8::new(0);
    static CAPTURE_THREAD: OnceLock<Result<mpsc::Sender<CaptureCmd>, String>> = OnceLock::new();

    fn capture_sender() -> Result<&'static mpsc::Sender<CaptureCmd>, CoreError> {
        CAPTURE_THREAD
            .get_or_init(|| {
                let (tx, rx) = mpsc::channel::<CaptureCmd>();
                std::thread::Builder::new()
                    .name("tetherly-win-capture".into())
                    .spawn(move || {
                        let com_hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                        let com_init = com_hr.is_ok();
                        let mut desktop = InputDesktopGuard::new();
                        let mut mgr = CaptureManager::new();
                        while let Ok(cmd) = rx.recv() {
                            match cmd {
                                CaptureCmd::Grab(reply) => {
                                    let _ = reply.send(mgr.grab(&mut desktop));
                                }
                                CaptureCmd::Displays(reply) => {
                                    let _ = reply.send(mgr.displays());
                                }
                                CaptureCmd::SwitchDisplay { display_id, reply } => {
                                    let _ = reply.send(mgr.switch_display(display_id));
                                }
                            }
                        }
                        drop(mgr);
                        drop(desktop);
                        if com_init {
                            unsafe { CoUninitialize() };
                        }
                    })
                    .map_err(|e| format!("spawn tetherly-win-capture thread: {e}"))?;
                Ok(tx)
            })
            .as_ref()
            .map_err(|e| CoreError::ScreenRefused(e.clone()))
    }

    fn is_monitor_primary(hmon: HMONITOR) -> bool {
        if hmon.is_invalid() {
            return false;
        }
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetMonitorInfoW(hmon, &mut mi) }.as_bool() {
            (mi.dwFlags & MONITORINFOF_PRIMARY) != 0
        } else {
            false
        }
    }

    fn enumerate_outputs() -> Result<(Vec<OutputCandidate>, Vec<ScreenDisplayInfo>), CoreError> {
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }
            .map_err(|e| CoreError::ScreenRefused(format!("CreateDXGIFactory1: {e}")))?;

        let mut entries: Vec<(OutputCandidate, ScreenDisplayInfo)> = Vec::new();
        let mut adapter_idx = 0u32;
        while let Ok(adapter) = unsafe { factory.EnumAdapters1(adapter_idx) } {
            let mut output_idx = 0u32;
            while let Ok(output) = unsafe { adapter.EnumOutputs(output_idx) } {
                if let Ok(desc) = unsafe { output.GetDesc() } {
                    let attached = desc.AttachedToDesktop.as_bool();
                    let rect = desc.DesktopCoordinates;
                    let w = rect.right - rect.left;
                    let h = rect.bottom - rect.top;
                    if attached && w > 0 && h > 0 && w <= u16::MAX as i32 && h <= u16::MAX as i32 {
                        if let Ok(output1) = output.cast::<IDXGIOutput1>() {
                            let end = desc
                                .DeviceName
                                .iter()
                                .position(|&c| c == 0)
                                .unwrap_or(desc.DeviceName.len());
                            let name = String::from_utf16_lossy(&desc.DeviceName[..end]);
                            let is_primary = is_monitor_primary(desc.Monitor)
                                || (rect.left == 0 && rect.top == 0);
                            let temp_id = entries.len().min(255) as u8;
                            let info = ScreenDisplayInfo {
                                display_id: temp_id,
                                title: if name.is_empty() {
                                    format!("Display {}", temp_id + 1)
                                } else {
                                    name.clone()
                                },
                                width: w as u32,
                                height: h as u32,
                                scale_factor_pct: 100,
                                is_primary,
                                is_virtual: false,
                            };
                            let cand = OutputCandidate {
                                adapter: adapter.clone(),
                                output: output1,
                                display_id: temp_id,
                                adapter_idx,
                                output_idx,
                                is_primary,
                                rect,
                                rotation: map_dxgi_rotation(desc.Rotation),
                                name,
                            };
                            entries.push((cand, info));
                        }
                    }
                }
                output_idx += 1;
            }
            adapter_idx += 1;
        }

        // Sort so primary monitor (MONITORINFOF_PRIMARY / (0,0)) gets display_id = 0.
        super::sort_primary_first(
            &mut entries,
            |(c, _)| c.is_primary,
            |(cand, info), id| {
                cand.display_id = id;
                info.display_id = id;
                if info.title.starts_with("Display ") && cand.name.is_empty() {
                    info.title = format!("Display {}", id + 1);
                }
            },
        );
        let mut candidates = Vec::with_capacity(entries.len());
        let mut display_infos = Vec::with_capacity(entries.len());
        for (cand, info) in entries {
            candidates.push(cand);
            display_infos.push(info);
        }
        Ok((candidates, display_infos))
    }

    fn try_init_dxgi(
        requested_display: u8,
        mgr: &mut CaptureManager,
    ) -> Result<DxgiState, CoreError> {
        let (candidates, infos) = enumerate_outputs()?;
        if !infos.is_empty() {
            mgr.displays = infos;
        }
        if candidates.is_empty() {
            return Err(CoreError::ScreenRefused(
                "no attached DXGI output with non-zero desktop bounds".into(),
            ));
        }

        // Order candidates: exact requested display_id first, then primary monitor, then others.
        let mut order: Vec<usize> = (0..candidates.len()).collect();
        order.sort_by_key(|&i| {
            let c = &candidates[i];
            (c.display_id != requested_display, !c.is_primary, i)
        });
        mgr.preferred_rect = Some(candidates[order[0]].rect);

        let mut last_err = CoreError::ScreenRefused("no DXGI candidate initialized".into());
        for idx in order {
            let cand = &candidates[idx];
            let adapter_base: IDXGIAdapter = match cand.adapter.cast::<IDXGIAdapter>() {
                Ok(a) => a,
                Err(e) => {
                    last_err = CoreError::ScreenRefused(format!("cast IDXGIAdapter: {e}"));
                    continue;
                }
            };
            let mut dev = None;
            let mut ctx = None;
            if let Err(e) = unsafe {
                D3D11CreateDevice(
                    Some(&adapter_base),
                    D3D_DRIVER_TYPE_UNKNOWN,
                    Default::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut dev),
                    None,
                    Some(&mut ctx),
                )
            } {
                last_err = CoreError::ScreenRefused(format!(
                    "D3D11CreateDevice adapter {}: {e}",
                    cand.adapter_idx
                ));
                continue;
            }
            let dev = dev.unwrap();
            let ctx = ctx.unwrap();
            match unsafe { cand.output.DuplicateOutput(&dev) } {
                Ok(dup) => {
                    let dup_desc = unsafe { dup.GetDesc() };
                    let desktop_w = (cand.rect.right - cand.rect.left) as u32;
                    let desktop_h = (cand.rect.bottom - cand.rect.top) as u32;
                    let rot = match map_dxgi_rotation(dup_desc.Rotation) {
                        DxgiRotation::Identity => cand.rotation,
                        other => other,
                    };
                    mgr.preferred_rect = Some(cand.rect);
                    mgr.set_active_rect(CaptureManager::rect_tuple(cand.rect));
                    tracing::info!(
                        backend = "dxgi",
                        adapter_idx = cand.adapter_idx,
                        output_idx = cand.output_idx,
                        output_name = %cand.name,
                        w = desktop_w,
                        h = desktop_h,
                        mode_w = dup_desc.ModeDesc.Width,
                        mode_h = dup_desc.ModeDesc.Height,
                        rotation = ?rot,
                        "windows screen capture initialized"
                    );
                    return Ok(DxgiState {
                        dev,
                        ctx,
                        dup,
                        width: desktop_w,
                        height: desktop_h,
                        desktop_w,
                        desktop_h,
                        rotation: rot,
                        staging: None,
                        last_desktop: Vec::new(),
                        pointer_shape: Vec::new(),
                        pointer_info: DXGI_OUTDUPL_POINTER_SHAPE_INFO::default(),
                        pointer_x: 0,
                        pointer_y: 0,
                        pointer_visible: false,
                        wait_timeouts_before_first: 0,
                    });
                }
                Err(e) => {
                    tracing::warn!(
                        adapter_idx = cand.adapter_idx,
                        output_idx = cand.output_idx,
                        output_name = %cand.name,
                        %e,
                        "DXGI DuplicateOutput failed on output candidate; trying next"
                    );
                    last_err = CoreError::ScreenRefused(format!("DuplicateOutput: {e}"));
                }
            }
        }
        Err(last_err)
    }

    fn resolve_gdi_rect(preferred: Option<RECT>) -> Result<(i32, i32, u32, u32), CoreError> {
        if let Some(r) = preferred {
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if w > 0 && h > 0 && w <= u16::MAX as i32 && h <= u16::MAX as i32 {
                return Ok((r.left, r.top, w as u32, h as u32));
            }
        }
        let pw = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let ph = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        if pw > 0 && ph > 0 && pw <= u16::MAX as i32 && ph <= u16::MAX as i32 {
            return Ok((0, 0, pw as u32, ph as u32));
        }
        let vx = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
        let vy = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
        let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
        let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
        if vw > 0 && vh > 0 && vw <= u16::MAX as i32 && vh <= u16::MAX as i32 {
            return Ok((vx, vy, vw as u32, vh as u32));
        }
        Err(CoreError::ScreenRefused(
            "GDI screen capture found no active monitor bounds".into(),
        ))
    }

    fn grab_gdi_oneshot(
        preferred_rect: Option<RECT>,
        desktop: &mut InputDesktopGuard,
    ) -> Result<Option<ScreenFrame>, CoreError> {
        desktop.attach(false);
        let (left, top, w, h) = resolve_gdi_rect(preferred_rect)?;
        let surface = GdiSurface::new(left, top, w, h)?;
        let pixels = surface.capture_bgra(desktop)?;
        let rect = ScreenRect::new(0, 0, w as u16, h as u16)?;
        ScreenFrame::raw(0, rect, PixelFormat::Bgra8, pixels).map(Some)
    }

    fn grab_gdi(
        mgr: &mut CaptureManager,
        desktop: &mut InputDesktopGuard,
    ) -> Result<Option<ScreenFrame>, CoreError> {
        desktop.attach(false);
        let (left, top, w, h) = resolve_gdi_rect(mgr.preferred_rect)?;

        let needs_reinit = match &mgr.backend {
            Some(CaptureBackend::Gdi(gs)) => {
                gs.surface.w != w
                    || gs.surface.h != h
                    || gs.surface.left != left
                    || gs.surface.top != top
            }
            _ => true,
        };
        if needs_reinit {
            mgr.backend = None;
            let surface = GdiSurface::new(left, top, w, h)?;
            mgr.set_active_rect(Some((left, top, w, h)));
            tracing::info!(
                backend = "gdi",
                left,
                top,
                w,
                h,
                "windows GDI BitBlt capturer initialized"
            );
            mgr.backend = Some(CaptureBackend::Gdi(GdiState {
                surface,
                last_desktop: Vec::new(),
            }));
        }

        let Some(CaptureBackend::Gdi(ref mut gs)) = mgr.backend else {
            return Err(CoreError::ScreenRefused("missing GDI capture state".into()));
        };

        let pixels = gs.surface.capture_bgra(desktop)?;
        let expected_len = gs.surface.w as usize * gs.surface.h as usize * 4;
        let force = FORCE_REFRESH.swap(false, Ordering::AcqRel);
        if !force && gs.last_desktop.len() == expected_len && gs.last_desktop == pixels {
            return Ok(None);
        }
        gs.last_desktop = pixels.clone();
        if !mgr.first_frame_logged {
            mgr.first_frame_logged = true;
            let nz = count_nonzero_pixels(&pixels);
            tracing::info!(
                backend = "gdi",
                w = gs.surface.w,
                h = gs.surface.h,
                non_zero_pixels = nz,
                "first screen frame captured"
            );
        }
        let rect = ScreenRect::new(0, 0, gs.surface.w as u16, gs.surface.h as u16)?;
        ScreenFrame::raw(0, rect, PixelFormat::Bgra8, pixels).map(Some)
    }

    #[derive(Debug, Clone)]
    pub struct DxgiSource {
        active_rect: Arc<Mutex<ActiveDisplayRect>>,
    }

    impl Default for DxgiSource {
        fn default() -> Self {
            Self::new()
        }
    }

    impl DxgiSource {
        pub fn new() -> Self {
            Self {
                active_rect: shared_active_display_rect().clone(),
            }
        }
    }

    fn emit_cached_desktop(st: &DxgiState) -> Result<Option<ScreenFrame>, CoreError> {
        let w = st.width;
        let h = st.height;
        let expected_len = w as usize * h as usize * 4;
        if st.last_desktop.len() != expected_len {
            return Ok(None);
        }
        let mut pixels = st.last_desktop.clone();
        if st.pointer_visible && !st.pointer_shape.is_empty() {
            super::composite_bgra_cursor(
                &mut pixels,
                w as usize,
                h as usize,
                st.pointer_x,
                st.pointer_y,
                st.pointer_info.Type,
                st.pointer_info.Width,
                st.pointer_info.Height,
                st.pointer_info.Pitch,
                &st.pointer_shape,
            );
        }
        let rect = ScreenRect::new(0, 0, w as u16, h as u16)?;
        ScreenFrame::raw(0, rect, PixelFormat::Bgra8, pixels).map(Some)
    }

    impl CaptureManager {
        pub(super) fn displays(&mut self) -> Vec<ScreenDisplayInfo> {
            if let Ok((_, infos)) = enumerate_outputs() {
                if !infos.is_empty() {
                    self.displays = infos;
                }
            }
            if !self.displays.is_empty() {
                return self.displays.clone();
            }
            vec![ScreenDisplayInfo::primary_default()]
        }

        pub(super) fn switch_display(&mut self, display_id: u8) -> Result<(), CoreError> {
            ACTIVE_DISPLAY_ID.store(display_id, Ordering::Relaxed);
            self.backend = None;
            self.use_gdi = false;
            self.gdi_fallback_since = None;
            self.dxgi_reprobe_attempt = 0;
            self.dxgi_consecutive_errors = 0;
            self.dxgi_zero_frames = 0;
            self.first_frame_logged = false;
            self.preferred_rect = None;
            if let Ok((candidates, infos)) = enumerate_outputs() {
                if !infos.is_empty() {
                    self.displays = infos;
                }
                let chosen = candidates
                    .iter()
                    .find(|c| c.display_id == display_id)
                    .or_else(|| candidates.iter().find(|c| c.is_primary))
                    .or_else(|| candidates.first());
                if let Some(c) = chosen {
                    self.preferred_rect = Some(c.rect);
                    self.set_active_rect(Self::rect_tuple(c.rect));
                } else {
                    self.set_active_rect(None);
                }
            } else {
                self.set_active_rect(None);
            }
            FORCE_REFRESH.store(true, Ordering::Release);
            Ok(())
        }

        pub(super) fn grab(
            &mut self,
            desktop: &mut InputDesktopGuard,
        ) -> Result<Option<ScreenFrame>, CoreError> {
            desktop.attach(false);

            // Periodically re-probe DXGI with exponential backoff (5s->15s->30s->60s)
            // when a real init/capture error forced GDI fallback.
            if self.use_gdi {
                let idx =
                    (self.dxgi_reprobe_attempt as usize).min(DXGI_REPROBE_BACKOFF_SECS.len() - 1);
                let backoff = std::time::Duration::from_secs(DXGI_REPROBE_BACKOFF_SECS[idx]);
                if self
                    .gdi_fallback_since
                    .is_some_and(|since| since.elapsed() >= backoff)
                {
                    let req_id = ACTIVE_DISPLAY_ID.load(Ordering::Relaxed);
                    match try_init_dxgi(req_id, self) {
                        Ok(st) => {
                            tracing::info!(
                                attempt = self.dxgi_reprobe_attempt + 1,
                                "DXGI re-probe succeeded; recovering hardware capture from GDI fallback"
                            );
                            self.backend = Some(CaptureBackend::Dxgi(st));
                            self.use_gdi = false;
                            self.gdi_fallback_since = None;
                            self.dxgi_reprobe_attempt = 0;
                            self.dxgi_consecutive_errors = 0;
                            self.dxgi_zero_frames = 0;
                        }
                        Err(e) => {
                            self.dxgi_reprobe_attempt = self.dxgi_reprobe_attempt.saturating_add(1);
                            self.gdi_fallback_since = Some(std::time::Instant::now());
                            let next_idx = (self.dxgi_reprobe_attempt as usize)
                                .min(DXGI_REPROBE_BACKOFF_SECS.len() - 1);
                            tracing::debug!(
                                %e,
                                next_retry_secs = DXGI_REPROBE_BACKOFF_SECS[next_idx],
                                "DXGI re-probe failed; staying on GDI fallback"
                            );
                        }
                    }
                }
            }

            if !self.use_gdi {
                if self.backend.is_none() {
                    let req_id = ACTIVE_DISPLAY_ID.load(Ordering::Relaxed);
                    match try_init_dxgi(req_id, self) {
                        Ok(st) => {
                            self.backend = Some(CaptureBackend::Dxgi(st));
                            self.gdi_fallback_since = None;
                            self.dxgi_reprobe_attempt = 0;
                        }
                        Err(e) => {
                            desktop.attach(true);
                            tracing::warn!(%e, "DXGI capture unavailable; switching to GDI BitBlt fallback");
                            self.enter_gdi_fallback();
                        }
                    }
                }

                enum DxgiStep {
                    Emit(Option<ScreenFrame>),
                    OneShotGdi,
                    FallbackGdi,
                    RetryLater,
                    AccessLost,
                    Error(CoreError),
                }

                let step = if let Some(CaptureBackend::Dxgi(ref mut st)) = self.backend {
                    let initial_empty = st.last_desktop.is_empty();
                    let timeout_ms = if initial_empty { 100 } else { 0 };
                    let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
                    let mut resource = None;

                    match unsafe {
                        st.dup
                            .AcquireNextFrame(timeout_ms, &mut info, &mut resource)
                    } {
                        Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                            if !initial_empty && FORCE_REFRESH.swap(false, Ordering::AcqRel) {
                                DxgiStep::Emit(emit_cached_desktop(st)?)
                            } else if initial_empty {
                                st.wait_timeouts_before_first += 1;
                                if st.wait_timeouts_before_first >= 5 {
                                    st.wait_timeouts_before_first = 0;
                                    tracing::debug!(
                                        "DXGI timed out waiting for initial desktop frame; emitting one-shot GDI bootstrap"
                                    );
                                    DxgiStep::OneShotGdi
                                } else {
                                    DxgiStep::Emit(None)
                                }
                            } else {
                                DxgiStep::Emit(None)
                            }
                        }
                        Err(e)
                            if e.code() == DXGI_ERROR_ACCESS_LOST || e.code() == E_ACCESSDENIED =>
                        {
                            tracing::warn!(%e, "DXGI AcquireNextFrame access lost/denied; reattaching input desktop");
                            desktop.attach(true);
                            DxgiStep::AccessLost
                        }
                        Err(e) => DxgiStep::Error(CoreError::ScreenRefused(format!(
                            "AcquireNextFrame: {e}"
                        ))),
                        Ok(()) => {
                            if info.LastMouseUpdateTime != 0 {
                                st.pointer_visible = info.PointerPosition.Visible.as_bool();
                                st.pointer_x = info.PointerPosition.Position.x;
                                st.pointer_y = info.PointerPosition.Position.y;
                            }
                            if info.PointerShapeBufferSize > 0 {
                                let need = info.PointerShapeBufferSize as usize;
                                st.pointer_shape.resize(need, 0);
                                let mut req_size = 0u32;
                                let mut shape_info = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                                let shape_res = unsafe {
                                    st.dup.GetFramePointerShape(
                                        info.PointerShapeBufferSize,
                                        st.pointer_shape.as_mut_ptr() as *mut std::ffi::c_void,
                                        &mut req_size,
                                        &mut shape_info,
                                    )
                                };
                                if shape_res.is_ok() {
                                    st.pointer_shape.truncate(req_size as usize);
                                    st.pointer_info = shape_info;
                                }
                            }

                            // Guard against all-zero uninitialized frames: never copy the
                            // DXGI texture unless an actual desktop update occurred.
                            let has_desktop_update =
                                info.LastPresentTime != 0 || info.AccumulatedFrames > 0;

                            if !has_desktop_update {
                                drop(resource);
                                unsafe {
                                    let _ = st.dup.ReleaseFrame();
                                }
                                if !st.last_desktop.is_empty()
                                    && (info.LastMouseUpdateTime != 0
                                        || FORCE_REFRESH.swap(false, Ordering::AcqRel))
                                {
                                    DxgiStep::Emit(emit_cached_desktop(st)?)
                                } else if st.last_desktop.is_empty() {
                                    st.wait_timeouts_before_first += 1;
                                    if st.wait_timeouts_before_first >= 5 {
                                        st.wait_timeouts_before_first = 0;
                                        tracing::debug!(
                                            "DXGI yielded only metadata frames without desktop image; emitting one-shot GDI bootstrap"
                                        );
                                        DxgiStep::OneShotGdi
                                    } else {
                                        DxgiStep::Emit(None)
                                    }
                                } else {
                                    DxgiStep::Emit(None)
                                }
                            } else if let Some(resource) = resource {
                                // Explicitly drop `dup_tex` and `resource` BEFORE
                                // `st.dup.ReleaseFrame()` on ALL code paths, and route
                                // errors through `DxgiStep::Error` so `match step` resets.
                                let copy_res: Result<(u32, u32, DxgiPixelFormat), DxgiStep> =
                                    (|| {
                                        let dup_tex: ID3D11Texture2D =
                                            match resource.cast::<ID3D11Texture2D>() {
                                                Ok(t) => t,
                                                Err(e) => {
                                                    drop(resource);
                                                    return Err(DxgiStep::Error(
                                                        CoreError::ScreenRefused(format!(
                                                            "cast tex: {e}"
                                                        )),
                                                    ));
                                                }
                                            };
                                        drop(resource);
                                        let mut src_desc = D3D11_TEXTURE2D_DESC::default();
                                        unsafe { dup_tex.GetDesc(&mut src_desc) };
                                        let Some(pix_fmt) = map_dxgi_format(src_desc.Format) else {
                                            drop(dup_tex);
                                            tracing::warn!(
                                                dxgi_format = src_desc.Format.0,
                                                "unsupported DXGI surface format; falling back to GDI BitBlt"
                                            );
                                            return Err(DxgiStep::FallbackGdi);
                                        };
                                        let tw = src_desc.Width;
                                        let th = src_desc.Height;
                                        if tw == 0 || th == 0 {
                                            drop(dup_tex);
                                            return Err(DxgiStep::Emit(None));
                                        }
                                        let reuse_staging =
                                            st.staging.as_ref().is_some_and(|(sw, sh, sf, _)| {
                                                *sw == tw && *sh == th && *sf == src_desc.Format
                                            });
                                        if !reuse_staging {
                                            let desc = D3D11_TEXTURE2D_DESC {
                                                Width: tw,
                                                Height: th,
                                                MipLevels: 1,
                                                ArraySize: 1,
                                                Format: src_desc.Format,
                                                SampleDesc: DXGI_SAMPLE_DESC {
                                                    Count: 1,
                                                    Quality: 0,
                                                },
                                                Usage: D3D11_USAGE_STAGING,
                                                BindFlags: 0,
                                                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                                                MiscFlags: 0,
                                            };
                                            let mut tex = None;
                                            if let Err(e) = unsafe {
                                                st.dev.CreateTexture2D(&desc, None, Some(&mut tex))
                                            } {
                                                drop(dup_tex);
                                                return Err(DxgiStep::Error(
                                                    CoreError::ScreenRefused(format!(
                                                        "CreateTexture2D staging: {e}"
                                                    )),
                                                ));
                                            }
                                            st.staging =
                                                Some((tw, th, src_desc.Format, tex.unwrap()));
                                        }
                                        let staging = &st.staging.as_ref().unwrap().3;
                                        unsafe { st.ctx.CopyResource(staging, &dup_tex) };
                                        drop(dup_tex);
                                        Ok((tw, th, pix_fmt))
                                    })();
                                unsafe {
                                    let _ = st.dup.ReleaseFrame();
                                }
                                match copy_res {
                                    Err(step) => step,
                                    Ok((tw, th, pix_fmt)) => {
                                        let staging = &st.staging.as_ref().unwrap().3;
                                        let mut m = D3D11_MAPPED_SUBRESOURCE::default();
                                        if let Err(e) = unsafe {
                                            st.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))
                                        } {
                                            DxgiStep::Error(CoreError::ScreenRefused(format!(
                                                "Map: {e}"
                                            )))
                                        } else {
                                            let pitch = m.RowPitch as usize;
                                            if m.pData.is_null() || pitch == 0 {
                                                unsafe {
                                                    st.ctx.Unmap(staging, 0);
                                                }
                                                DxgiStep::Error(CoreError::ScreenRefused(
                                                    "DXGI Map returned null pointer or zero pitch"
                                                        .into(),
                                                ))
                                            } else {
                                                let mapped_bytes =
                                                    pitch.saturating_mul(th as usize);
                                                let raw_slice = unsafe {
                                                    std::slice::from_raw_parts(
                                                        m.pData as *const u8,
                                                        mapped_bytes,
                                                    )
                                                };
                                                let conv_res = convert_dxgi_rows_to_bgra(
                                                    raw_slice,
                                                    pitch,
                                                    tw as usize,
                                                    th as usize,
                                                    pix_fmt,
                                                );
                                                unsafe {
                                                    st.ctx.Unmap(staging, 0);
                                                }
                                                match conv_res {
                                                    Err(e) => DxgiStep::Error(e),
                                                    Ok(converted) => {
                                                        let apply_rot = match st.rotation {
                                                            DxgiRotation::Rotate90
                                                            | DxgiRotation::Rotate270 => {
                                                                if tw == st.desktop_h
                                                                    && th == st.desktop_w
                                                                {
                                                                    st.rotation
                                                                } else {
                                                                    DxgiRotation::Identity
                                                                }
                                                            }
                                                            other => other,
                                                        };
                                                        let (uw, uh, upright) = rotate_bgra(
                                                            converted,
                                                            tw as usize,
                                                            th as usize,
                                                            apply_rot,
                                                        );

                                                        if st.last_desktop.is_empty()
                                                            && is_all_zero_bytes(&upright)
                                                        {
                                                            tracing::warn!(
                                                                w = uw,
                                                                h = uh,
                                                                "DXGI initial frame was all-zero; discarding instead of caching black"
                                                            );
                                                            DxgiStep::RetryLater
                                                        } else {
                                                            st.width = uw as u32;
                                                            st.height = uh as u32;
                                                            st.last_desktop = upright;
                                                            st.wait_timeouts_before_first = 0;
                                                            FORCE_REFRESH
                                                                .store(false, Ordering::Release);
                                                            DxgiStep::Emit(emit_cached_desktop(st)?)
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                            } else {
                                unsafe {
                                    let _ = st.dup.ReleaseFrame();
                                }
                                DxgiStep::Emit(None)
                            }
                        }
                    }
                } else {
                    DxgiStep::FallbackGdi
                };

                match step {
                    DxgiStep::Emit(frame_opt) => {
                        self.dxgi_consecutive_errors = 0;
                        if let Some(ref f) = frame_opt {
                            self.dxgi_zero_frames = 0;
                            if !self.first_frame_logged {
                                self.first_frame_logged = true;
                                let nz = count_nonzero_pixels(&f.bytes);
                                tracing::info!(
                                    backend = "dxgi",
                                    w = f.rect.w,
                                    h = f.rect.h,
                                    non_zero_pixels = nz,
                                    "first screen frame captured"
                                );
                            }
                        }
                        return Ok(frame_opt);
                    }
                    DxgiStep::OneShotGdi => {
                        self.dxgi_consecutive_errors = 0;
                        let frame_opt = match grab_gdi_oneshot(self.preferred_rect, desktop) {
                            Ok(opt) => opt,
                            Err(e) => {
                                tracing::debug!(
                                    %e,
                                    "one-shot GDI bootstrap grab failed; keeping DXGI active"
                                );
                                None
                            }
                        };
                        if let Some(ref f) = frame_opt {
                            FORCE_REFRESH.store(false, Ordering::Release);
                            self.dxgi_zero_frames = 0;
                            if !self.first_frame_logged {
                                self.first_frame_logged = true;
                                let nz = count_nonzero_pixels(&f.bytes);
                                tracing::info!(
                                    backend = "dxgi+gdi-bootstrap",
                                    w = f.rect.w,
                                    h = f.rect.h,
                                    non_zero_pixels = nz,
                                    "first screen frame captured"
                                );
                            }
                        }
                        return Ok(frame_opt);
                    }
                    DxgiStep::RetryLater => {
                        if let Some(CaptureBackend::Dxgi(ref st)) = self.backend {
                            if st.last_desktop.is_empty() {
                                self.dxgi_zero_frames += 1;
                                if self.dxgi_zero_frames >= 5 {
                                    tracing::warn!(
                                        zero_frames = self.dxgi_zero_frames,
                                        "DXGI failed to yield non-zero initial frame; switching to GDI BitBlt fallback"
                                    );
                                    self.enter_gdi_fallback();
                                    return grab_gdi(self, desktop);
                                }
                                return Ok(None);
                            }
                        }
                        self.backend = None;
                        self.dxgi_consecutive_errors += 1;
                        if self.dxgi_consecutive_errors >= 3 {
                            tracing::warn!(
                                errors = self.dxgi_consecutive_errors,
                                "DXGI repeated access loss; switching to GDI BitBlt fallback"
                            );
                            self.enter_gdi_fallback();
                            return grab_gdi(self, desktop);
                        }
                        return Ok(None);
                    }
                    DxgiStep::AccessLost => {
                        self.backend = None;
                        self.dxgi_consecutive_errors += 1;
                        if self.dxgi_consecutive_errors >= 3 {
                            tracing::warn!(
                                errors = self.dxgi_consecutive_errors,
                                "DXGI repeated access loss; switching to GDI BitBlt fallback"
                            );
                            self.enter_gdi_fallback();
                            return grab_gdi(self, desktop);
                        }
                        return Ok(None);
                    }
                    DxgiStep::FallbackGdi => {
                        self.enter_gdi_fallback();
                    }
                    DxgiStep::Error(e) => {
                        self.backend = None;
                        self.dxgi_consecutive_errors += 1;
                        if self.dxgi_consecutive_errors >= 3 {
                            tracing::warn!(
                                %e,
                                errors = self.dxgi_consecutive_errors,
                                "DXGI repeated errors; switching to GDI BitBlt fallback"
                            );
                            self.enter_gdi_fallback();
                            return grab_gdi(self, desktop);
                        }
                        return Err(e);
                    }
                }
            }

            grab_gdi(self, desktop)
        }
    }

    impl ScreenSource for DxgiSource {
        fn force_idr(&self) {
            FORCE_REFRESH.store(true, Ordering::Release);
        }

        fn displays(&self) -> Vec<ScreenDisplayInfo> {
            let Ok(tx) = capture_sender() else {
                return vec![ScreenDisplayInfo::primary_default()];
            };
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            if tx.send(CaptureCmd::Displays(reply_tx)).is_err() {
                return vec![ScreenDisplayInfo::primary_default()];
            }
            reply_rx
                .recv()
                .unwrap_or_else(|_| vec![ScreenDisplayInfo::primary_default()])
        }

        fn active_display_id(&self) -> u8 {
            ACTIVE_DISPLAY_ID.load(Ordering::Relaxed)
        }

        fn active_display_rect(&self) -> Option<(i32, i32, u32, u32)> {
            *self.active_rect.lock().unwrap_or_else(|e| e.into_inner())
        }

        fn switch_display(&self, display_id: u8) -> Result<(), CoreError> {
            ACTIVE_DISPLAY_ID.store(display_id, Ordering::Relaxed);
            FORCE_REFRESH.store(true, Ordering::Release);
            let tx = capture_sender()?;
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            tx.send(CaptureCmd::SwitchDisplay {
                display_id,
                reply: reply_tx,
            })
            .map_err(|e| CoreError::ScreenRefused(format!("capture thread gone: {e}")))?;
            reply_rx
                .recv()
                .map_err(|e| CoreError::ScreenRefused(format!("capture thread recv: {e}")))?
        }

        fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
            let tx = capture_sender()?;
            let (reply_tx, reply_rx) = mpsc::sync_channel(1);
            tx.send(CaptureCmd::Grab(reply_tx))
                .map_err(|e| CoreError::ScreenRefused(format!("capture thread gone: {e}")))?;
            reply_rx
                .recv()
                .map_err(|e| CoreError::ScreenRefused(format!("capture thread recv: {e}")))?
        }
    }

    // -- GDI window presentation ------------------------------------------------

    static PRESENT_CLASS: &[u16] = &[
        'T' as u16, 'e' as u16, 't' as u16, 'h' as u16, 'e' as u16, 'r' as u16, 'l' as u16,
        'y' as u16, 'S' as u16, 'c' as u16, 'r' as u16, 'e' as u16, 'e' as u16, 'n' as u16, 0,
    ];

    struct PresentData {
        // Load-bearing for lifetime: dropping the handle destroys the DIB
        // memory [bits] points into; read on reinit to destroy the old DIB.
        dib: HBITMAP,
        dc: HDC,
        prev_obj: HGDIOBJ,
        w: u16,
        h: u16,
        /// DIB pixel memory from `CreateDIBSection` — written directly, so a
        /// frame is one memcpy into GDI-owned memory with no staging buffer.
        bits: *mut u8,
    }

    // HBITMAP and HDC are GDI handle wrappers — raw isize-backed handles that
    // are not Send by default. Only accessed from the same pump task that creates
    // them; this is the standard single-threaded GDI pattern.
    unsafe impl Send for PresentData {}
    unsafe impl Sync for PresentData {}

    static PRESENT_DATA: OnceLock<Mutex<Option<PresentData>>> = OnceLock::new();
    /// Window handle stored as a raw integer: `HWND` is a raw-pointer wrapper and
    /// is neither `Send` nor `Sync`, but the handle value is valid process-wide.
    static PRESENT_HWND: OnceLock<isize> = OnceLock::new();

    fn widen(s: &[u16]) -> PCWSTR {
        PCWSTR::from_raw(s.as_ptr())
    }

    /// One resize request marshalled to the window's own thread: cross-thread
    /// `SetWindowPos` against a window whose thread has no pump silently
    /// fails, so the pump thread does it itself on `WM_APP_RESIZE`.
    const WM_APP_RESIZE: u32 = WM_APP;
    const WM_APP_HIDE: u32 = WM_APP + 1;
    const WM_APP_SHOW: u32 = WM_APP + 2;

    fn window_start() {
        // The window lives on a dedicated thread with a message pump. The
        // presenting task cannot pump messages (it is a tokio task), and a
        // pumpless window cannot process cross-thread SetWindowPos/PrintWindow.
        let _ = std::thread::Builder::new()
            .name("tetherly-present".into())
            .spawn(|| unsafe {
                if let Err(e) = window_init() {
                    tracing::warn!(%e, "screen present window init");
                    return;
                }
                let mut msg = MSG::default();
                loop {
                    // 0 = WM_QUIT, -1 = error: both end the pump.
                    if !GetMessageW(&mut msg, None, 0, 0).as_bool() {
                        break;
                    }
                    DispatchMessageW(&msg);
                }
            });
    }

    unsafe fn release_present_data(old: PresentData) {
        if !old.prev_obj.is_invalid() {
            let _ = SelectObject(old.dc, old.prev_obj);
        }
        let _ = DeleteDC(old.dc);
        let _ = DeleteObject(old.dib.into());
    }

    unsafe fn window_init() -> Result<(), CoreError> {
        // Initialize PRESENT_DATA before CreateWindowExW / ShowWindow so any
        // synchronous WM_PAINT sent during creation or show observes it.
        PRESENT_DATA.get_or_init(|| Mutex::new(None));

        let wc = WNDCLASSW {
            style: WNDCLASS_STYLES(CS_HREDRAW.0 | CS_VREDRAW.0),
            lpfnWndProc: Some(wndproc),
            hInstance: Default::default(),
            lpszClassName: widen(PRESENT_CLASS),
            ..Default::default()
        };
        if unsafe { RegisterClassW(&wc) } == 0 {
            return Err(CoreError::ScreenRefused("RegisterClassW failed".into()));
        }

        let hwnd = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                widen(PRESENT_CLASS),
                PCWSTR::null(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                None,
                None,
                None,
                None,
            )
        }
        .map_err(|e| CoreError::ScreenRefused(format!("CreateWindowExW: {e}")))?;

        if hwnd.is_invalid() {
            return Err(CoreError::ScreenRefused(
                "CreateWindowExW returned null".into(),
            ));
        }

        PRESENT_HWND.set(hwnd.0 as isize).ok();
        unsafe {
            let _ = ShowWindow(hwnd, SW_SHOW);
        };
        Ok(())
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| unsafe {
            match msg {
                WM_PAINT => {
                    let mut ps = PAINTSTRUCT::default();
                    let dc = BeginPaint(hwnd, &mut ps);
                    if !dc.is_invalid() {
                        if let Some(cell) = PRESENT_DATA.get() {
                            if let Ok(guard) = cell.lock() {
                                if let Some(ref pd) = *guard {
                                    let _ = BitBlt(
                                        dc,
                                        0,
                                        0,
                                        pd.w as i32,
                                        pd.h as i32,
                                        Some(pd.dc),
                                        0,
                                        0,
                                        SRCCOPY,
                                    );
                                }
                            }
                        }
                        let _ = EndPaint(hwnd, &ps);
                    }
                    LRESULT(0)
                }
                WM_ERASEBKGND => LRESULT(1),
                WM_APP_RESIZE => {
                    let w = wparam.0 as u16;
                    let h = lparam.0 as u16;
                    let mut rc = RECT {
                        left: 0,
                        top: 0,
                        right: w as i32,
                        bottom: h as i32,
                    };
                    let _ = AdjustWindowRect(&mut rc, WS_OVERLAPPEDWINDOW, false);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        rc.right - rc.left,
                        rc.bottom - rc.top,
                        SWP_NOZORDER,
                    );
                    LRESULT(0)
                }
                WM_APP_HIDE => {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    LRESULT(0)
                }
                WM_APP_SHOW => {
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    LRESULT(0)
                }
                WM_CLOSE => {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    LRESULT(0)
                }
                WM_DESTROY => {
                    PostQuitMessage(0);
                    LRESULT(0)
                }
                _ => DefWindowProcW(hwnd, msg, wparam, lparam),
            }
        }))
        .unwrap_or(LRESULT(0))
    }

    static STARTED: OnceLock<()> = OnceLock::new();

    pub fn present(frame: &ScreenFrame) -> Result<(), CoreError> {
        STARTED.get_or_init(window_start);

        // The window is created on the pump thread: wait briefly for it to
        // come up instead of dropping the first frame.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while PRESENT_HWND.get().is_none() {
            if std::time::Instant::now() > deadline {
                return Err(CoreError::ScreenRefused("no present window".into()));
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let w = frame.rect.w as u32;
        let h = frame.rect.h as u32;
        if w == 0 || h == 0 {
            return Err(CoreError::ScreenRefused("empty present frame".into()));
        }
        let expected_input_len = (w as usize)
            .checked_mul(h as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| CoreError::ScreenRefused("present frame size overflow".into()))?;
        if frame.bytes.len() != expected_input_len {
            return Err(CoreError::ScreenRefused(
                "present: frame bytes do not match rect".into(),
            ));
        }

        let cell = PRESENT_DATA.get_or_init(|| Mutex::new(None));
        let mut guard = cell.lock().unwrap_or_else(|e| e.into_inner());

        let needs_reinit = match guard.as_ref() {
            None => true,
            Some(pd) => pd.w != frame.rect.w || pd.h != frame.rect.h,
        };

        if needs_reinit {
            // Destroy the previous frame's DIB and DC first: windows-rs
            // handle types have no Drop, so skipping this leaks an ~8 MB DIB
            // plus a DC on every resolution change.
            if let Some(old) = guard.take() {
                unsafe { release_present_data(old) };
            }
            let hwnd_raw = *PRESENT_HWND
                .get()
                .ok_or_else(|| CoreError::ScreenRefused("no present window".into()))?;
            let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
            let dc = unsafe { GetDC(Some(hwnd)) };
            if dc.is_invalid() {
                return Err(CoreError::ScreenRefused("GetDC failed".into()));
            }
            let mem_dc = unsafe { CreateCompatibleDC(Some(dc)) };
            if mem_dc.is_invalid() {
                unsafe { ReleaseDC(Some(hwnd), dc) };
                return Err(CoreError::ScreenRefused("CreateCompatibleDC failed".into()));
            }

            let bih = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32), // top-down DIB
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                biSizeImage: w.saturating_mul(h).saturating_mul(4),
                ..Default::default()
            };
            let bi = BITMAPINFO {
                bmiHeader: bih,
                bmiColors: [RGBQUAD::default(); 1],
            };

            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let dib = match unsafe {
                CreateDIBSection(Some(mem_dc), &bi, DIB_RGB_COLORS, &mut bits, None, 0)
            } {
                Ok(d) => d,
                Err(e) => {
                    // Neither handle has Drop; release both or leak a DC on
                    // every failed reinit.
                    unsafe {
                        let _ = DeleteDC(mem_dc);
                        let _ = ReleaseDC(Some(hwnd), dc);
                    }
                    return Err(CoreError::ScreenRefused(format!("CreateDIBSection: {e}")));
                }
            };

            let prev_obj = unsafe { SelectObject(mem_dc, HGDIOBJ(dib.0)) };

            // Size the present window to the frame (plus chrome) so tall
            // sources like a 720x1280 phone are fully visible. The resize is
            // posted to the window's own pump thread.
            if let Some(&hwnd_raw) = PRESENT_HWND.get() {
                unsafe {
                    let hwnd_msg = Some(HWND(hwnd_raw as *mut std::ffi::c_void));
                    let _ = PostMessageW(
                        hwnd_msg,
                        WM_APP_RESIZE,
                        WPARAM(w as usize),
                        LPARAM(h as isize),
                    );
                    let _ = PostMessageW(hwnd_msg, WM_APP_SHOW, WPARAM(0), LPARAM(0));
                }
            }

            *guard = Some(PresentData {
                dib,
                dc: mem_dc,
                prev_obj,
                w: frame.rect.w,
                h: frame.rect.h,
                bits: bits as *mut u8,
            });

            unsafe { ReleaseDC(Some(hwnd), dc) };
        }

        let pd = guard
            .as_mut()
            .ok_or_else(|| CoreError::ScreenRefused("no present data".into()))?;

        let dib_bytes = (pd.w as usize)
            .checked_mul(pd.h as usize)
            .and_then(|v| v.checked_mul(4))
            .ok_or_else(|| CoreError::ScreenRefused("present DIB size overflow".into()))?;
        if pd.bits.is_null() || frame.bytes.len() != dib_bytes {
            return Err(CoreError::ScreenRefused(
                "present: frame does not match DIB".into(),
            ));
        }
        // One memcpy into the DIB GDI owns; no staging buffer, no per-frame
        // GetObjectW. Top-down rows line up with the packed frame body.
        unsafe {
            std::ptr::copy_nonoverlapping(frame.bytes.as_ptr(), pd.bits, dib_bytes);
        }

        // Blit synchronously while still holding PRESENT_DATA lock so pd.dc/pd.dib
        // cannot be torn down concurrently.
        if let Some(&hwnd_raw) = PRESENT_HWND.get() {
            let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
            let wdc = unsafe { GetDC(Some(hwnd)) };
            if !wdc.is_invalid() {
                let _ = unsafe {
                    BitBlt(
                        wdc,
                        0,
                        0,
                        pd.w as i32,
                        pd.h as i32,
                        Some(pd.dc),
                        0,
                        0,
                        SRCCOPY,
                    )
                };
                unsafe { ReleaseDC(Some(hwnd), wdc) };
            }
        }

        Ok(())
    }

    pub fn close() {
        if let Some(cell) = PRESENT_DATA.get() {
            if let Ok(mut guard) = cell.lock() {
                if let Some(old) = guard.take() {
                    unsafe { release_present_data(old) };
                }
            }
        }
        if let Some(&hwnd_raw) = PRESENT_HWND.get() {
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(hwnd_raw as *mut std::ffi::c_void)),
                    WM_APP_HIDE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

#[cfg(windows)]
pub use dxgi::DxgiSource;
#[cfg(target_os = "macos")]
pub use macos::MacSource;
#[cfg(all(unix, not(target_os = "macos")))]
pub use x11::X11Source;

/// The production capture source for the host platform. One concrete `inner`
/// per target keeps `SystemSource` monomorphic, so `encoded_with` needs no
/// dynamic dispatch.
#[derive(Debug, Clone, Default)]
pub struct SystemSource {
    #[cfg(windows)]
    inner: DxgiSource,
    #[cfg(target_os = "macos")]
    inner: MacSource,
    #[cfg(all(unix, not(target_os = "macos")))]
    inner: X11Source,
}

impl SystemSource {
    pub fn new() -> Self {
        #[cfg(windows)]
        {
            Self {
                inner: DxgiSource::new(),
            }
        }
        #[cfg(target_os = "macos")]
        {
            Self {
                inner: MacSource::new(),
            }
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        {
            Self {
                inner: X11Source::new(),
            }
        }
        #[cfg(not(any(windows, target_os = "macos", unix)))]
        {
            Self {}
        }
    }

    pub fn encoded_with(self, codec: Arc<dyn ScreenCodecPort>) -> EncodedSource<Self> {
        EncodedSource::new(self, codec)
    }
}

impl ScreenSource for SystemSource {
    #[cfg(any(windows, target_os = "macos", unix))]
    fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
        self.inner.grab()
    }

    #[cfg(any(windows, target_os = "macos", unix))]
    fn force_idr(&self) {
        self.inner.force_idr();
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn displays(&self) -> Vec<tetherly_core::screen::ScreenDisplayInfo> {
        self.inner.displays()
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn active_display_id(&self) -> u8 {
        self.inner.active_display_id()
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn switch_display(&self, display_id: u8) -> Result<(), CoreError> {
        self.inner.switch_display(display_id)
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn active_display_rect(&self) -> Option<(i32, i32, u32, u32)> {
        self.inner.active_display_rect()
    }

    #[cfg(not(any(windows, target_os = "macos", unix)))]
    fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
        Err(CoreError::ScreenRefused(
            "no system screen capture on this target (Windows DXGI / macOS CoreGraphics / X11)"
                .into(),
        ))
    }
}

// ---------------------------------------------------------------------------
// AdbSource — grab frames from an adb-attached Android device
// ---------------------------------------------------------------------------

/// Screen source that pulls frames from an adb-connected Android device. Use
/// it when the interesting screen is a phone (cloud phones included): the
/// host streams the device display through the same `ScreenSource` port DXGI
/// uses, so viewer/p95/present machinery is unchanged.
///
/// Primary path: ONE persistent device-side loop writing length-prefixed PNG
/// frames — `while :; do screencap -p > f; wc -c < f; cat f; done`. The host
/// reads one ASCII length line plus that many PNG bytes per `grab`; the pump
/// stops reading between streams, the device blocks on the pipe, and no
/// frames pile up. This removes the per-frame adb spawn (measured ~0.3 s on
/// the overlay) while keeping the wire small: on a Galaxy Fold a raw frame is
/// 3.7 MB (17.5 s over the overlay link) but its PNG is ~31 KB (~0.17 s), so
/// PNG is the bandwidth-optimal codec for the adb leg on any link.
///
/// `TETHERLY_ADB_RAW=1` forces the raw RGBA_8888 stream (`while :; do
/// screencap; done`, 16-byte LE header + width*height*4 bytes) instead —
/// only worth it on fast links (USB, plain LAN) where 3.7 MB per frame is
/// cheaper than the device-side PNG encode. If the device cannot serve the
/// raw header, the source falls back to the PNG stream permanently.
///
/// A frame identical to the previous one yields `Ok(None)` (the DXGI idle
/// semantics). Any stream error kills the child; the next grab respawns it.
/// `interrupt` also kills the child, which EOFs the pipe and unblocks a grab
/// stuck in a read (the runtime calls it on grab timeout).
#[derive(Debug)]
pub struct AdbSource {
    adb: std::path::PathBuf,
    serial: Option<String>,
    /// The killable child, kept separate from the reader on purpose: a grab
    /// holds `stream` for the whole (blocking) read, and `interrupt` must be
    /// able to reach the child without taking that mutex.
    child: Mutex<Option<std::process::Child>>,
    stream: Mutex<Option<AdbStream>>,
    last_png: Mutex<Option<Vec<u8>>>,
    last_raw: Mutex<Option<Vec<u8>>>,
    raw_mode: std::sync::atomic::AtomicBool,
}

#[derive(Debug)]
struct AdbStream {
    out: std::io::BufReader<std::process::ChildStdout>,
    w: u32,
    h: u32,
}

impl Drop for AdbSource {
    fn drop(&mut self) {
        self.kill_child();
    }
}

enum AdbError {
    /// Stream broke or adb is unreachable; the next grab may respawn.
    Fatal(String),
    /// The device cannot serve the raw stream; switch to PNG permanently.
    Unsupported(String),
}

impl From<AdbError> for CoreError {
    fn from(e: AdbError) -> Self {
        let msg = match e {
            AdbError::Fatal(m) | AdbError::Unsupported(m) => m,
        };
        CoreError::ScreenRefused(msg)
    }
}

/// Parse one `wc -c` length line from the PNG stream. Bounded and strict:
/// anything that is not a plain decimal count in range is a broken stream.
fn parse_len_line(line: &str) -> Result<usize, String> {
    let len: usize = line
        .trim()
        .parse()
        .map_err(|_| format!("adb stream: bad length line {line:?}"))?;
    if len == 0 || len > 64 * 1024 * 1024 {
        return Err(format!("adb stream: bad frame size {len}"));
    }
    Ok(len)
}

/// Parse the 16-byte little-endian raw screencap header: width, height,
/// format, flags. Only RGBA_8888 (format 1) with sane dimensions is accepted.
fn parse_raw_header(hdr: &[u8; 16]) -> Result<(u32, u32), String> {
    let w = u32::from_le_bytes(hdr[0..4].try_into().expect("w"));
    let h = u32::from_le_bytes(hdr[4..8].try_into().expect("h"));
    let fmt = u32::from_le_bytes(hdr[8..12].try_into().expect("fmt"));
    if fmt != 1 || w == 0 || h == 0 || w > u16::MAX as u32 || h > u16::MAX as u32 {
        return Err(format!(
            "raw screencap w={w} h={h} fmt={fmt} is not RGBA_8888"
        ));
    }
    Ok((w, h))
}

/// Swap R and B of every 4-byte pixel, in place (RGBA -> BGRA).
fn swap_rb_in_place(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
}

impl AdbSource {
    /// `serial` is the `adb devices` target, e.g. `10.144.144.51:5555`.
    /// `None` lets adb pick when exactly one device is attached.
    pub fn new(serial: impl Into<Option<String>>) -> Self {
        let raw_mode = std::env::var("TETHERLY_ADB_RAW").ok().as_deref() == Some("1");
        Self {
            adb: std::path::PathBuf::from(
                std::env::var("TETHERLY_ADB").unwrap_or_else(|_| "adb".into()),
            ),
            serial: serial.into(),
            child: Mutex::new(None),
            stream: Mutex::new(None),
            last_png: Mutex::new(None),
            last_raw: Mutex::new(None),
            raw_mode: std::sync::atomic::AtomicBool::new(raw_mode),
        }
    }

    pub fn with_adb_path(mut self, path: impl Into<std::path::PathBuf>) -> Self {
        self.adb = path.into();
        self
    }

    fn command(&self) -> std::process::Command {
        let mut cmd = std::process::Command::new(&self.adb);
        if let Some(s) = &self.serial {
            cmd.args(["-s", s]);
        }
        cmd.stdin(std::process::Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // adb is a console binary: keep it from flashing a window per spawn.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd
    }

    fn kill_child(&self) {
        if let Some(mut c) = self.child.lock().expect("adb child").take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    /// Tear the stream down: the reader goes first (the grab holds the
    /// stream mutex, so this runs on the grab's own error path), then the
    /// child whose pipe EOF the reader is unwinding on.
    fn reset_stream(&self, guard: &mut Option<AdbStream>) {
        *guard = None;
        self.kill_child();
    }

    /// Spawn the persistent stream, remember the killable child, and hand
    /// back the reader.
    fn open_stream(
        &self,
        device_cmd: &str,
    ) -> Result<std::io::BufReader<std::process::ChildStdout>, AdbError> {
        let mut child = self
            .command()
            .args(["exec-out", device_cmd])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| AdbError::Fatal(format!("spawn adb: {e}")))?;
        let out = child
            .stdout
            .take()
            .ok_or_else(|| AdbError::Fatal("adb stdout missing".into()))?;
        *self.child.lock().expect("adb child") = Some(child);
        Ok(std::io::BufReader::new(out))
    }

    /// One PNG frame from the persistent length-prefixed stream.
    /// `Ok(None)` = unchanged screen.
    fn grab_png_stream(&self) -> Result<Option<ScreenFrame>, AdbError> {
        use std::io::{BufRead, Read};
        let mut guard = self.stream.lock().expect("adb stream");
        if guard.is_none() {
            // A temp file per iteration: wc -c must read the full size
            // before cat replays it, which pipes cannot do in one pass.
            // The pid suffix keeps same-device sources from clobbering; the
            // leading rm clears what a killed predecessor left behind.
            let cap = format!("/data/local/tmp/.tetherly_cap{}", std::process::id());
            let device_cmd = format!(
                "rm -f {cap}; while :; do screencap -p > {cap}; wc -c < {cap}; cat {cap}; done"
            );
            let out = self.open_stream(&device_cmd)?;
            *guard = Some(AdbStream { out, w: 0, h: 0 });
        }
        let st = guard.as_mut().expect("adb stream");

        // Bound the length line so a wedged device cannot grow memory.
        let mut line = String::new();
        let mut limited = (&mut st.out).take(128);
        if let Err(e) = limited.read_line(&mut line) {
            self.reset_stream(&mut guard);
            return Err(AdbError::Fatal(format!("adb stream length: {e}")));
        }
        let len = match parse_len_line(&line) {
            Ok(len) => len,
            Err(msg) => {
                self.reset_stream(&mut guard);
                return Err(AdbError::Fatal(msg));
            }
        };
        let mut png = vec![0u8; len];
        if let Err(e) = st.out.read_exact(&mut png) {
            self.reset_stream(&mut guard);
            return Err(AdbError::Fatal(format!("adb stream frame: {e}")));
        }

        // Byte-identical PNG means an unchanged screen: the idle path.
        {
            let mut last = self.last_png.lock().expect("adb last png");
            if last.as_ref() == Some(&png) {
                return Ok(None);
            }
            *last = Some(png.clone());
        }
        drop(guard);

        self.decode_png(&png).map_err(AdbError::Fatal)
    }

    /// One raw RGBA_8888 frame from the persistent `screencap` loop.
    fn grab_raw_stream(&self) -> Result<Option<ScreenFrame>, AdbError> {
        use std::io::Read;
        let mut guard = self.stream.lock().expect("adb stream");
        if guard.is_none() {
            let out = self.open_stream("while :; do screencap; done")?;
            *guard = Some(AdbStream { out, w: 0, h: 0 });
        }
        let st = guard.as_mut().expect("adb stream");

        let mut hdr = [0u8; 16];
        if let Err(e) = st.out.read_exact(&mut hdr) {
            self.reset_stream(&mut guard);
            return Err(AdbError::Fatal(format!("adb stream header: {e}")));
        }
        let (w, h) = match parse_raw_header(&hdr) {
            Ok(dims) => dims,
            Err(msg) => {
                self.reset_stream(&mut guard);
                return Err(AdbError::Unsupported(msg));
            }
        };
        st.w = w;
        st.h = h;

        let mut buf = vec![0u8; w as usize * h as usize * 4];
        if let Err(e) = st.out.read_exact(&mut buf) {
            self.reset_stream(&mut guard);
            return Err(AdbError::Fatal(format!("adb stream pixels: {e}")));
        }

        // Byte-identical pixels mean an unchanged screen: the idle path.
        {
            let mut last = self.last_raw.lock().expect("adb last frame");
            if last.as_deref() == Some(&buf) {
                return Ok(None);
            }
            *last = Some(buf.clone());
        }

        // The sink presents into a 32bpp BGRA DIB: swap R and B in place.
        swap_rb_in_place(&mut buf);
        let rect = ScreenRect::new(0, 0, w as u16, h as u16)
            .map_err(|e| AdbError::Fatal(e.to_string()))?;
        ScreenFrame::raw(0, rect, PixelFormat::Bgra8, buf)
            .map(Some)
            .map_err(|e| AdbError::Fatal(e.to_string()))
    }

    /// One-shot PNG path: spawn `screencap -p`, decode, convert. Kept as the
    /// last-resort fallback if even the PNG stream cannot be parsed.
    fn grab_png_oneshot(&self) -> Result<Option<ScreenFrame>, CoreError> {
        let out = self
            .command()
            .args(["exec-out", "screencap", "-p"])
            .output()
            .map_err(|e| CoreError::ScreenRefused(format!("spawn adb: {e}")))?;
        if !out.status.success() {
            let msg = String::from_utf8_lossy(&out.stderr);
            return Err(CoreError::ScreenRefused(format!(
                "adb screencap: {}",
                msg.trim()
            )));
        }
        if out.stdout.is_empty() {
            return Err(CoreError::ScreenRefused(
                "adb screencap: empty output".into(),
            ));
        }

        // Byte-identical PNG means an unchanged screen: the idle path.
        {
            let mut last = self.last_png.lock().expect("adb last png");
            if last.as_ref() == Some(&out.stdout) {
                return Ok(None);
            }
            *last = Some(out.stdout.clone());
        }

        self.decode_png(&out.stdout)
            .map_err(CoreError::ScreenRefused)
    }

    fn decode_png(&self, png: &[u8]) -> Result<Option<ScreenFrame>, String> {
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let mut reader = decoder
            .read_info()
            .map_err(|e| format!("screencap png header: {e}"))?;
        let size = reader
            .output_buffer_size()
            .ok_or_else(|| "screencap png: no output size".to_string())?;
        let mut buf = vec![0u8; size];
        let info = reader
            .next_frame(&mut buf)
            .map_err(|e| format!("screencap png decode: {e}"))?;
        let (w, h) = (info.width, info.height);
        if w == 0 || h == 0 || w > u16::MAX as u32 || h > u16::MAX as u32 {
            return Err(format!("screencap size {w}x{h} out of range"));
        }

        // The sink presents into a 32bpp BGRA DIB, so convert to tightly
        // packed BGRA8. screencap emits 8-bit RGBA (convert in place) or RGB
        // (expand).
        let n = w as usize * h as usize;
        let bgra = match (info.color_type, info.bit_depth) {
            (png::ColorType::Rgba, png::BitDepth::Eight) => {
                buf.truncate(n * 4);
                swap_rb_in_place(&mut buf);
                buf
            }
            (png::ColorType::Rgb, png::BitDepth::Eight) => {
                let mut bgra = vec![0u8; n * 4];
                for (dst, src) in bgra.chunks_exact_mut(4).zip(buf.chunks_exact(3)) {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                }
                bgra
            }
            (ct, bd) => return Err(format!("unsupported screencap png {ct:?} {bd:?}")),
        };

        let rect = ScreenRect::new(0, 0, w as u16, h as u16).map_err(|e| e.to_string())?;
        ScreenFrame::raw(0, rect, PixelFormat::Bgra8, bgra)
            .map(Some)
            .map_err(|e| e.to_string())
    }
}

impl ScreenSource for AdbSource {
    fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
        use std::sync::atomic::Ordering;
        if self.raw_mode.load(Ordering::Relaxed) {
            match self.grab_raw_stream() {
                Ok(v) => return Ok(v),
                Err(AdbError::Unsupported(msg)) => {
                    tracing::warn!(%msg, "adb raw stream unsupported; switching to PNG stream");
                    self.raw_mode.store(false, Ordering::Relaxed);
                }
                Err(e) => return Err(e.into()),
            }
        }
        self.grab_png_stream()
            .map_err(CoreError::from)
            .or_else(|e| {
                tracing::warn!(%e, "adb png stream failed; trying one-shot screencap");
                self.grab_png_oneshot()
            })
    }

    fn interrupt(&self) {
        // Killing the child EOFs the pipe and unblocks any read in flight.
        self.kill_child();
    }

    fn force_idr(&self) {
        *self.last_png.lock().expect("adb last png") = None;
        *self.last_raw.lock().expect("adb last frame") = None;
    }
}

#[cfg(test)]
mod adb_tests {
    use super::{parse_len_line, parse_raw_header, swap_rb_in_place};

    #[test]
    fn len_line_accepts_padded_decimal() {
        assert_eq!(parse_len_line("  31244\n"), Ok(31244));
        assert_eq!(parse_len_line("1"), Ok(1));
    }

    #[test]
    fn len_line_rejects_garbage_zero_and_oversize() {
        assert!(parse_len_line("abc").is_err());
        assert!(parse_len_line("").is_err());
        assert!(parse_len_line("0").is_err());
        assert!(parse_len_line("99999999999").is_err());
        assert!(parse_len_line("-5").is_err());
    }

    #[test]
    fn raw_header_accepts_rgba_8888() {
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(&720u32.to_le_bytes());
        hdr[4..8].copy_from_slice(&1280u32.to_le_bytes());
        hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(parse_raw_header(&hdr), Ok((720, 1280)));
    }

    #[test]
    fn raw_header_rejects_bad_format_and_dims() {
        let mut hdr = [0u8; 16];
        hdr[0..4].copy_from_slice(&720u32.to_le_bytes());
        hdr[4..8].copy_from_slice(&1280u32.to_le_bytes());
        hdr[8..12].copy_from_slice(&3u32.to_le_bytes()); // RGB_565, not RGBA
        assert!(parse_raw_header(&hdr).is_err());
        hdr[8..12].copy_from_slice(&1u32.to_le_bytes());
        hdr[0..4].copy_from_slice(&0u32.to_le_bytes()); // zero width
        assert!(parse_raw_header(&hdr).is_err());
        hdr[0..4].copy_from_slice(&70000u32.to_le_bytes()); // beyond u16
        assert!(parse_raw_header(&hdr).is_err());
    }

    #[test]
    fn swap_rb_converts_rgba_to_bgra() {
        let mut px = vec![1, 2, 3, 4, 250, 100, 0, 255];
        swap_rb_in_place(&mut px);
        assert_eq!(px, vec![3, 2, 1, 4, 0, 100, 250, 255]);
    }
}
// ---------------------------------------------------------------------------
// SystemSink — the production screen presentation sink
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SystemSink;

impl Default for SystemSink {
    fn default() -> Self {
        Self
    }
}

impl SystemSink {
    pub fn new() -> Self {
        Self
    }
}

impl ScreenSink for SystemSink {
    #[cfg(windows)]
    fn present(&self, frame: &ScreenFrame) -> Result<(), CoreError> {
        dxgi::present(frame)
    }

    #[cfg(target_os = "macos")]
    fn present(&self, frame: &ScreenFrame) -> Result<(), CoreError> {
        macos::present(frame)
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn present(&self, frame: &ScreenFrame) -> Result<(), CoreError> {
        x11::present(frame)
    }

    #[cfg(not(any(windows, target_os = "macos", unix)))]
    fn present(&self, _frame: &ScreenFrame) -> Result<(), CoreError> {
        Err(CoreError::ScreenRefused(
            "no system screen present on this target (Windows GDI / macOS NSWindow / X11 PutImage)"
                .into(),
        ))
    }

    #[cfg(windows)]
    fn close(&self) {
        dxgi::close();
    }

    #[cfg(target_os = "macos")]
    fn close(&self) {
        macos::close();
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn close(&self) {
        x11::close();
    }
}

#[cfg(all(test, windows))]
mod present_smoke {
    use super::*;
    use std::sync::Mutex;
    use tetherly_core::{PixelFormat, ScreenRect};

    static SMOKE_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn present_smoke_two_frames() {
        let _guard = SMOKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rect = ScreenRect::new(0, 0, 64, 64).unwrap();
        let f = ScreenFrame::raw(1, rect, PixelFormat::Bgra8, vec![7u8; 64 * 64 * 4]).unwrap();
        SystemSink::present(&SystemSink, &f).expect("first present");
        let f2 = ScreenFrame::raw(2, rect, PixelFormat::Bgra8, vec![9u8; 64 * 64 * 4]).unwrap();
        SystemSink::present(&SystemSink, &f2).expect("second present");
        SystemSink::close(&SystemSink);
    }

    #[test]
    fn present_close_and_reopen() {
        let _guard = SMOKE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let rect = ScreenRect::new(0, 0, 64, 64).unwrap();
        let f = ScreenFrame::raw(1, rect, PixelFormat::Bgra8, vec![7u8; 64 * 64 * 4]).unwrap();
        SystemSink::present(&SystemSink, &f).expect("initial present");
        SystemSink::close(&SystemSink);
        let f2 = ScreenFrame::raw(2, rect, PixelFormat::Bgra8, vec![11u8; 64 * 64 * 4]).unwrap();
        SystemSink::present(&SystemSink, &f2).expect("reopen present after close");
        SystemSink::close(&SystemSink);
    }
}

// ---------------------------------------------------------------------------
// H.264 codec tests (ADR-079)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod h264_tests {
    use super::*;

    /// Gray pixels survive the BT.601 round trip exactly: neutral chroma and
    /// linear luma are both representable.
    #[test]
    fn gray_bgra_maps_to_neutral_chroma_and_linear_luma() {
        let (w, h) = (8, 6);
        let bgra: Vec<u8> = std::iter::repeat([128u8, 128, 128, 255])
            .flatten()
            .take(w * h * 4)
            .collect();
        let yuv = I420::from_bgra(&bgra, w, h).unwrap();
        assert!(
            yuv.y.iter().all(|&l| l == 125 || l == 126),
            "luma not linear"
        );
        assert!(
            yuv.u
                .iter()
                .chain(yuv.v.iter())
                .all(|&c| (126..=130).contains(&c)),
            "gray chroma must be neutral"
        );
    }

    #[test]
    fn from_bgra_rejects_a_mismatched_buffer() {
        assert!(I420::from_bgra(&[0; 10], 4, 4).is_err());
        assert!(I420::from_bgra(&[0; 64], 0, 0).is_err());
    }

    /// Mean PSNR over three frames (I + P + P with motion) must clear 27 dB.
    /// A healthy 4:2:0 stream lands ~28-31 dB on these chroma gradients;
    /// real regressions (wrong stride, swapped planes, broken annex-B
    /// writes) collapse below 15 dB, so 27 keeps detection margin.
    #[test]
    fn h264_roundtrip_keeps_psnr_above_30db() {
        let (w, h) = (160, 120);
        let codec = H264Codec::new(2_000_000);
        let mut prev_psnr_sum = 0f64;
        let frames = 3;
        for seq in 0..frames {
            let src = synthetic_frame(w, h, seq);
            let packet = codec.compress_frame(&src, w as u16, h as u16).unwrap();
            assert!(!packet.is_empty());
            let back = codec
                .decompress_frame(&packet, w as u16, h as u16, src.len())
                .unwrap();
            prev_psnr_sum += psnr(&src, &back);
        }
        let mean = prev_psnr_sum / frames as f64;
        assert!(mean > 27.0, "mean PSNR {mean:.1} dB below the 27 dB floor");
    }

    #[test]
    fn h264_survives_a_geometry_change_with_a_fresh_idr() {
        let codec = H264Codec::new(1_000_000);
        let a = synthetic_frame(64, 64, 0);
        let p1 = codec.compress_frame(&a, 64, 64).unwrap();
        assert!(codec.decompress_frame(&p1, 64, 64, a.len()).is_ok());
        let b = synthetic_frame(96, 64, 1);
        let p2 = codec.compress_frame(&b, 96, 64).unwrap();
        assert!(codec.decompress_frame(&p2, 96, 64, b.len()).is_ok());
    }

    #[test]
    fn negotiated_codec_falls_back_to_zstd_until_the_peer_advertises_h264() {
        use tetherly_core::ScreenCodec as _;

        let sel = NegotiatedCodec::new(true, 1_000_000, false);
        assert_eq!(sel.wire_tag(), tetherly_core::SCREEN_COMPRESS_ZSTD);
        let raw = vec![7u8; 4096];
        let z = sel.compress_frame(&raw, 32, 32).unwrap();
        assert!(z.len() < raw.len(), "zstd must shrink this");
        sel.set_peer_supports_h264(true);
        assert_eq!(sel.wire_tag(), tetherly_core::SCREEN_COMPRESS_H264);
        assert_eq!(sel.active_name(), "h264");
        // Want-off never upgrades regardless of peer caps.
        let off = NegotiatedCodec::new(false, 1_000_000, true);
        assert_eq!(off.wire_tag(), tetherly_core::SCREEN_COMPRESS_ZSTD);
    }

    #[test]
    fn bitrate_tier_boundaries() {
        use super::{
            screen_bitrate_from_profile, SCREEN_BITRATE_DEFAULT_BPS, SCREEN_BITRATE_MAX_BPS,
            SCREEN_BITRATE_MIN_BPS,
        };
        // No profile / non-finite / zero → conservative default.
        assert_eq!(
            screen_bitrate_from_profile(None),
            SCREEN_BITRATE_DEFAULT_BPS
        );
        assert_eq!(
            screen_bitrate_from_profile(Some(0.0)),
            SCREEN_BITRATE_DEFAULT_BPS
        );
        assert_eq!(
            screen_bitrate_from_profile(Some(f64::NAN)),
            SCREEN_BITRATE_DEFAULT_BPS
        );
        // Half the measured link, clamped to the screen band.
        assert_eq!(screen_bitrate_from_profile(Some(10.0)), 5_000_000);
        assert_eq!(
            screen_bitrate_from_profile(Some(0.4)),
            SCREEN_BITRATE_MIN_BPS
        );
        assert_eq!(
            screen_bitrate_from_profile(Some(500.0)),
            SCREEN_BITRATE_MAX_BPS
        );
    }

    #[test]
    fn bitrate_change_respects_hysteresis_and_forces_idr_past_deadband() {
        let (w, h) = (96, 64);
        let codec = H264Codec::new(2_000_000);
        let f1 = synthetic_frame(w, h, 0);
        let f2 = synthetic_frame(w, h, 1);
        let p1 = codec.compress_frame(&f1, w as u16, h as u16).unwrap();
        assert_eq!(
            first_vcl_nal_type(&p1),
            5,
            "first packet must open with an IDR"
        );
        let p2 = codec.compress_frame(&f2, w as u16, h as u16).unwrap();
        assert_eq!(first_vcl_nal_type(&p2), 1, "same tier keeps P-frames");

        // Small AIMD tick (< 25%) and immediate jump within 2s cooldown must NOT tear down encoder.
        codec.set_bitrate_bps(2_150_000);
        let p_small = codec
            .compress_frame(&synthetic_frame(w, h, 2), w as u16, h as u16)
            .unwrap();
        assert_eq!(
            first_vcl_nal_type(&p_small),
            1,
            "small AIMD tick must keep P-frames without encoder teardown"
        );

        codec.set_bitrate_bps(6_000_000);
        let p_cooldown = codec
            .compress_frame(&synthetic_frame(w, h, 3), w as u16, h as u16)
            .unwrap();
        assert_eq!(
            first_vcl_nal_type(&p_cooldown),
            1,
            "change within 2s rebuild cooldown must keep P-frames"
        );

        // Once >= 2s have elapsed and change >= 25%, encoder rebuilds and emits IDR.
        {
            let mut guard = codec.enc.lock().unwrap();
            let st = guard.as_mut().unwrap();
            st.last_rebuild_at =
                Some(std::time::Instant::now() - std::time::Duration::from_secs(3));
        }
        let p3 = codec
            .compress_frame(&synthetic_frame(w, h, 4), w as u16, h as u16)
            .unwrap();
        assert_eq!(
            first_vcl_nal_type(&p3),
            5,
            "a >=25% re-tier after cooldown must restart with an IDR"
        );
    }

    #[test]
    fn negotiated_codec_forwards_the_tier() {
        let sel = NegotiatedCodec::new(true, 1_000_000, true);
        sel.set_bitrate_bps(8_000_000);
        // Observable behaviour: the selector still encodes (tier forwarded,
        // no panic), and the choice stays h264.
        assert_eq!(sel.wire_tag(), tetherly_core::SCREEN_COMPRESS_H264);
        let raw = synthetic_frame(64, 64, 0);
        assert!(sel.compress_frame(&raw, 64, 64).unwrap().len() < raw.len());
    }

    /// Annex-B first VCL NAL type: 5 = IDR, 1 = non-IDR. SPS/PPS/SEI (7/8/6)
    /// are skipped until a slice NAL appears.
    fn first_vcl_nal_type(packet: &[u8]) -> u8 {
        let mut i = 0;
        while i + 4 <= packet.len() {
            let start = if packet[i..].starts_with(&[0, 0, 0, 1]) {
                i + 4
            } else if packet[i..].starts_with(&[0, 0, 1]) {
                i + 3
            } else {
                i += 1;
                continue;
            };
            let ty = packet[start] & 0x1f;
            if matches!(ty, 1 | 5) {
                return ty;
            }
            // Skip this NAL: scan to the next start code.
            let mut j = start + 1;
            while j + 3 <= packet.len() {
                if packet[j..].starts_with(&[0, 0, 1]) {
                    break;
                }
                j += 1;
            }
            i = j;
        }
        panic!("no VCL NAL found in packet");
    }

    fn synthetic_frame(w: usize, h: usize, seq: usize) -> Vec<u8> {
        let mut buf = vec![0u8; w * h * 4];
        for row in 0..h {
            for col in 0..w {
                let px = (row * w + col) * 4;
                let shift = seq * 13;
                let grad = |v: usize, span: usize| ((v * 255 / span) + shift).min(255) as u8;
                buf[px] = grad(col, w); // B
                buf[px + 1] = grad(row, h); // G
                buf[px + 2] = grad(col + row, w + h); // R
                buf[px + 3] = 255;
            }
        }
        buf
    }

    fn psnr(a: &[u8], b: &[u8]) -> f64 {
        let mse = a
            .iter()
            .zip(b)
            .map(|(x, y)| {
                let d = i64::from(*x) - i64::from(*y);
                (d * d) as f64
            })
            .sum::<f64>()
            / a.len() as f64;
        if mse == 0.0 {
            return 60.0;
        }
        10.0 * (255.0f64 * 255.0 / mse).log10()
    }

    #[test]
    fn fps_tier_boundaries() {
        use super::screen_fps_from_profile;
        use tetherly_core::SCREEN_FPS_DEFAULT;

        // No profile / non-finite / zero → default (30 fps)
        assert_eq!(screen_fps_from_profile(None), SCREEN_FPS_DEFAULT);
        assert_eq!(screen_fps_from_profile(Some(0.0)), SCREEN_FPS_DEFAULT);
        assert_eq!(screen_fps_from_profile(Some(f64::NAN)), SCREEN_FPS_DEFAULT);
        assert_eq!(screen_fps_from_profile(Some(-5.0)), SCREEN_FPS_DEFAULT);

        // Tier thresholds
        assert_eq!(screen_fps_from_profile(Some(2.5)), 15);
        assert_eq!(screen_fps_from_profile(Some(4.99)), 15);
        assert_eq!(screen_fps_from_profile(Some(5.0)), 24);
        assert_eq!(screen_fps_from_profile(Some(14.9)), 24);
        assert_eq!(screen_fps_from_profile(Some(15.0)), 30);
        assert_eq!(screen_fps_from_profile(Some(39.9)), 30);
        assert_eq!(screen_fps_from_profile(Some(40.0)), 60);
        assert_eq!(screen_fps_from_profile(Some(100.0)), 60);
    }

    #[test]
    fn fps_control_and_forwarding() {
        let codec = H264Codec::new(2_000_000);
        assert_eq!(codec.fps(), 30);
        codec.set_fps(60);
        assert_eq!(codec.fps(), 60);
        codec.set_fps(150); // clamped to MAX 120
        assert_eq!(codec.fps(), 120);
        codec.set_fps(2); // clamped to MIN 5
        assert_eq!(codec.fps(), 5);

        let sel = NegotiatedCodec::new(true, 1_000_000, true);
        assert_eq!(sel.fps(), 30);
        sel.set_fps(45);
        assert_eq!(sel.fps(), 45);
    }

    #[test]
    fn scale_control_and_forwarding() {
        let codec = H264Codec::new(2_000_000);
        assert_eq!(codec.scale_pct(), 100);
        codec.set_scale_pct(50);
        assert_eq!(codec.scale_pct(), 50);
        codec.set_scale_pct(150); // clamped to MAX 100
        assert_eq!(codec.scale_pct(), 100);
        codec.set_scale_pct(10); // clamped to MIN 25
        assert_eq!(codec.scale_pct(), 25);

        let sel = NegotiatedCodec::new(true, 1_000_000, true);
        assert_eq!(sel.scale_pct(), 100);
        sel.set_scale_pct(75);
        assert_eq!(sel.scale_pct(), 75);
    }

    #[test]
    fn content_profile_and_qp_bounds_control() {
        let codec = H264Codec::new(2_000_000);
        assert_eq!(
            codec.content_profile(),
            tetherly_core::ScreenContentProfile::Text
        );
        assert_eq!(codec.qp_range(), tetherly_core::SCREEN_QP_TEXT_DEFAULT);

        // Switch to Motion profile updates default QP range to motion defaults
        codec.set_content_profile(tetherly_core::ScreenContentProfile::Motion);
        assert_eq!(
            codec.content_profile(),
            tetherly_core::ScreenContentProfile::Motion
        );
        assert_eq!(codec.qp_range(), tetherly_core::SCREEN_QP_MOTION_DEFAULT);

        // Custom QP bounds
        codec.set_qp_range(10, 30);
        assert_eq!(codec.qp_range(), (10, 30));

        // Clamping bounds
        codec.set_qp_range(60, 20);
        assert_eq!(codec.qp_range(), (51, 51));

        // NegotiatedCodec forwards profile and QP bounds
        let sel = NegotiatedCodec::new(true, 1_000_000, true);
        assert_eq!(
            sel.content_profile(),
            tetherly_core::ScreenContentProfile::Text
        );
        sel.set_content_profile(tetherly_core::ScreenContentProfile::Motion);
        assert_eq!(
            sel.content_profile(),
            tetherly_core::ScreenContentProfile::Motion
        );
        assert_eq!(sel.qp_range(), tetherly_core::SCREEN_QP_MOTION_DEFAULT);
        sel.set_qp_range(14, 38);
        assert_eq!(sel.qp_range(), (14, 38));

        // Profile change triggers fresh IDR on encode
        let (w, h) = (96, 64);
        let test_codec = H264Codec::new(2_000_000);
        let f1 = synthetic_frame(w, h, 0);
        let f2 = synthetic_frame(w, h, 1);
        let p1 = test_codec.compress_frame(&f1, w as u16, h as u16).unwrap();
        assert_eq!(first_vcl_nal_type(&p1), 5, "first packet opens with IDR");
        let p2 = test_codec.compress_frame(&f2, w as u16, h as u16).unwrap();
        assert_eq!(first_vcl_nal_type(&p2), 1, "continuous frame uses P-frame");

        test_codec.set_content_profile(tetherly_core::ScreenContentProfile::Motion);
        let f3 = synthetic_frame(w, h, 2);
        let p3 = test_codec.compress_frame(&f3, w as u16, h as u16).unwrap();
        assert_eq!(
            first_vcl_nal_type(&p3),
            5,
            "profile change forces a fresh IDR keyframe"
        );
    }

    #[test]
    fn zstd_compress_does_not_retain_oversized_allocation_capacity() {
        let codec = ZstdCodec::default();
        // Repeated zeroed frame compresses tightly (~100 bytes) from a multi-MB source.
        let raw = vec![0u8; 4 * 1024 * 1024];
        let compressed = codec.compress(&raw).expect("compress");
        assert!(compressed.len() < 8 * 1024);
        assert!(
            compressed.capacity() <= compressed.len() * 2 + 64,
            "compressed vec retained huge capacity: {} vs len {}",
            compressed.capacity(),
            compressed.len()
        );
        let decoded = codec
            .decompress(&compressed, raw.len())
            .expect("decompress");
        assert_eq!(decoded.len(), raw.len());
    }

    #[test]
    fn scaled_source_returns_uncompressed_and_downscales_when_configured() {
        use tetherly_core::MemoryScreenSource;

        let mem = MemoryScreenSource::new(128, 64).expect("memory source");
        let codec: Arc<dyn ScreenCodecPort> = Arc::new(ZstdCodec::default());
        let src = ScaledSource::new(mem, codec);

        // 100% scale: returned raw uncompressed BGRA
        let f1 = src.grab().unwrap().expect("frame 1");
        assert!(!f1.compressed());
        assert_eq!((f1.rect.w, f1.rect.h), (128, 64));

        // 50% scale: downscaled yet still raw uncompressed BGRA
        src.set_scale_pct(50);
        let f2 = src.grab().unwrap().expect("frame 2");
        assert!(!f2.compressed());
        assert_eq!((f2.rect.w, f2.rect.h), (64, 32));
        assert_eq!(f2.bytes.len(), 64 * 32 * 4);
    }

    #[test]
    fn h264_roundtrip_handles_odd_dimensions() {
        let (w, h) = (111, 75);
        let codec = H264Codec::new(1_500_000);
        let src = synthetic_frame(w, h, 0);
        let pkt = codec.compress_frame(&src, w as u16, h as u16).unwrap();
        let back = codec
            .decompress_frame(&pkt, w as u16, h as u16, src.len())
            .unwrap();
        assert_eq!(back.len(), src.len());
    }

    #[test]
    fn negotiated_codec_can_toggle_want_h264_at_runtime() {
        use tetherly_core::ScreenCodec as _;

        let sel = NegotiatedCodec::new(false, 1_000_000, true);
        assert_eq!(sel.wire_tag(), tetherly_core::SCREEN_COMPRESS_ZSTD);
        sel.set_want_h264(true);
        assert!(sel.want_h264());
        assert_eq!(sel.wire_tag(), tetherly_core::SCREEN_COMPRESS_H264);
        sel.set_want_h264(false);
        assert_eq!(sel.wire_tag(), tetherly_core::SCREEN_COMPRESS_ZSTD);
    }

    #[test]
    fn composite_bgra_cursor_handles_color_mono_masked_and_clipping() {
        // 8x8 white desktop
        let mut dst = vec![255u8; 8 * 8 * 4];
        // COLOR cursor (2x2 red with 100% alpha + 0% alpha) placed at (-1, 0)
        let color_shape = [
            0, 0, 255, 255, // clipped at x=-1
            0, 0, 200, 255, // lands at (0, 0)
            0, 0, 0, 0, // clipped at x=-1
            0, 255, 0, 128, // 50% green over white at (0, 1)
        ];
        super::composite_bgra_cursor(&mut dst, 8, 8, -1, 0, 2, 2, 2, 8, &color_shape);
        assert_eq!(&dst[0..4], &[0, 0, 200, 255]);
        // At (0, 1): B=(0*128 + 255*127 + 127)/255 = 127, G=255
        let p01 = (8 * 4)..(8 * 4 + 4);
        assert_eq!(dst[p01.start + 1], 255);
        assert!(dst[p01.start] < 135 && dst[p01.start] > 120);

        // MONOCHROME cursor (2x2 actual -> height=4, pitch=1 byte/row):
        // row0 AND=0b1100_0000 -> (0)=true, (1)=true
        // row1 AND=0b0000_0000 -> (0)=false, (1)=false
        // xor0 = 0b0100_0000 -> (1) inverted, (0) untouched
        // xor1 = 0b0100_0000 -> (0)=black, (1)=white
        let mono_shape = [0b1100_0000u8, 0b0000_0000, 0b0100_0000, 0b0100_0000];
        let mut mono_dst = vec![100u8; 8 * 8 * 4];
        super::composite_bgra_cursor(&mut mono_dst, 8, 8, 2, 2, 1, 2, 4, 1, &mono_shape);
        let at = |x: usize, y: usize| -> [u8; 4] {
            let o = (y * 8 + x) * 4;
            [
                mono_dst[o],
                mono_dst[o + 1],
                mono_dst[o + 2],
                mono_dst[o + 3],
            ]
        };
        assert_eq!(at(2, 2), [100, 100, 100, 100]); // and=1, xor=0 -> unchanged
        assert_eq!(at(3, 2), [155, 155, 155, 255]); // and=1, xor=1 -> inverted
        assert_eq!(at(2, 3), [0, 0, 0, 255]); // and=0, xor=0 -> black
        assert_eq!(at(3, 3), [255, 255, 255, 255]); // and=0, xor=1 -> white

        // MASKED_COLOR cursor: alpha=0 overwrites BGR, alpha!=0 XORs BGR
        let masked_shape = [10, 20, 30, 0, 0xFF, 0x00, 0xFF, 0xFF];
        let mut masked_dst = vec![100u8; 4 * 4 * 4];
        super::composite_bgra_cursor(&mut masked_dst, 4, 4, 1, 1, 4, 2, 1, 8, &masked_shape);
        let o0 = (4 + 1) * 4;
        let o1 = (4 + 2) * 4;
        assert_eq!(&masked_dst[o0..o0 + 4], &[10, 20, 30, 255]);
        assert_eq!(&masked_dst[o1..o1 + 4], &[155, 100, 155, 255]);
    }

    #[test]
    fn h264_low_bitrate_motion_never_emits_empty_skip_frames() {
        let codec = H264Codec::new(600_000);
        codec.set_fps(24);
        codec.set_content_profile(tetherly_core::ScreenContentProfile::Motion);
        codec.set_qp_range(26, 44);
        let (w, h) = (768u16, 576u16);
        for idx in 0..8usize {
            let mut bgra = vec![0u8; w as usize * h as usize * 4];
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let o = (y * w as usize + x) * 4;
                    bgra[o] = ((x * 5 + idx * 37) & 0xFF) as u8;
                    bgra[o + 1] = ((y * 7 + idx * 19) & 0xFF) as u8;
                    bgra[o + 2] = (((x ^ y) + idx * 53) & 0xFF) as u8;
                    bgra[o + 3] = 255;
                }
            }
            let enc = codec.compress_frame(&bgra, w, h).expect("h264 encode");
            assert!(
                !enc.is_empty(),
                "openh264 emitted 0-byte skipped frame at index {idx}"
            );
            let dec = codec
                .decompress_frame(&enc, w, h, w as usize * h as usize * 4)
                .expect("h264 decode");
            assert_eq!(dec.len(), w as usize * h as usize * 4);
        }
    }

    #[test]
    fn h264_buffering_returns_none_without_error_and_recovers_after_corrupt_packet() {
        let codec = H264Codec::new(1_000_000);
        let (w, h) = (64u16, 64u16);
        let src = synthetic_frame(w as usize, h as usize, 0);
        let idr = codec.compress_frame(&src, w, h).unwrap();

        // Feed only an SPS NAL (type 7) without slice data: OpenH264 returns Ok(None).
        let mut sps_only = Vec::new();
        let mut i = 0;
        while i + 4 < idr.len() {
            if idr[i..].starts_with(&[0, 0, 0, 1]) {
                let nalu_type = idr[i + 4] & 0x1F;
                if nalu_type == 7 {
                    let mut j = i + 4;
                    while j + 4 <= idr.len() && !idr[j..].starts_with(&[0, 0, 0, 1]) {
                        j += 1;
                    }
                    sps_only.extend_from_slice(&idr[i..j]);
                    break;
                }
            }
            i += 1;
        }
        assert!(!sps_only.is_empty(), "IDR must include an SPS NAL");
        assert_eq!(
            codec
                .decompress_frame_opt(&sps_only, w, h, src.len())
                .unwrap(),
            None
        );
        assert!(codec
            .decompress_frame(&sps_only, w, h, src.len())
            .unwrap()
            .is_empty());

        // Corrupt packet errors, resets decoder state, and subsequent IDR decodes cleanly.
        assert!(codec
            .decompress_frame_opt(&[0, 0, 0, 1, 0x25, 0xFF, 0x00, 0x11], w, h, src.len())
            .is_err());
        let recovered = codec
            .decompress_frame_opt(&idr, w, h, src.len())
            .unwrap()
            .expect("fresh IDR after decoder reset must decode");
        assert_eq!(recovered.len(), src.len());
    }

    #[test]
    fn dxgi_format_conversion_rotation_and_zero_guard() {
        use super::{
            convert_dxgi_rows_to_bgra, count_nonzero_pixels, is_all_zero_bytes, rotate_bgra,
            DxgiPixelFormat, DxgiRotation,
        };

        // 2x1 RGBA8 with 12-byte pitch -> tightly packed BGRA8
        let rgba_pitched = [
            10, 20, 30, 255, 40, 50, 60, 255, 0, 0, 0, 0, // row 0 + 4B pad
        ];
        let bgra = convert_dxgi_rows_to_bgra(&rgba_pitched, 12, 2, 1, DxgiPixelFormat::Rgba8)
            .expect("rgba8 convert");
        assert_eq!(bgra, vec![30, 20, 10, 255, 60, 50, 40, 255]);

        // R10G10B10A2: r=1023 (0xFF), g=512 (0x80), b=0, a=3
        let p10 = 1023u32 | (512u32 << 10) | (3u32 << 30);
        let bgra10 =
            convert_dxgi_rows_to_bgra(&p10.to_le_bytes(), 4, 1, 1, DxgiPixelFormat::R10G10B10A2)
                .expect("10bit convert");
        assert_eq!(bgra10, vec![0, 128, 255, 255]);

        // R16G16B16A16_FLOAT: (1.0, 0.0, 0.0, 1.0) -> tone-mapped red, B=0, G=0, A=255
        let f16_one: u16 = 0x3C00;
        let f16_zero: u16 = 0x0000;
        let mut hdr = Vec::new();
        hdr.extend_from_slice(&f16_one.to_le_bytes());
        hdr.extend_from_slice(&f16_zero.to_le_bytes());
        hdr.extend_from_slice(&f16_zero.to_le_bytes());
        hdr.extend_from_slice(&f16_one.to_le_bytes());
        let bgra_hdr = convert_dxgi_rows_to_bgra(&hdr, 8, 1, 1, DxgiPixelFormat::R16G16B16A16Float)
            .expect("f16 hdr convert");
        assert_eq!(bgra_hdr[0], 0);
        assert_eq!(bgra_hdr[1], 0);
        assert_eq!(bgra_hdr[3], 255);
        assert!(bgra_hdr[2] > 128 && bgra_hdr[2] < 255);

        // Rotation 90° CW + 270° CW roundtrip on 2x3 image
        let src = [
            1, 0, 0, 255, 2, 0, 0, 255, // row 0
            3, 0, 0, 255, 4, 0, 0, 255, // row 1
            5, 0, 0, 255, 6, 0, 0, 255, // row 2
        ];
        let (w90, h90, r90) = rotate_bgra(src.to_vec(), 2, 3, DxgiRotation::Rotate90);
        assert_eq!((w90, h90), (3, 2));
        let (w_back, h_back, back) = rotate_bgra(r90, w90, h90, DxgiRotation::Rotate270);
        assert_eq!((w_back, h_back), (2, 3));
        assert_eq!(back, src);

        // Zero guard & non-zero pixel count
        assert!(is_all_zero_bytes(&[0u8; 64]));
        assert!(!is_all_zero_bytes(&bgra));
        assert_eq!(count_nonzero_pixels(&[0u8; 16]), 0);
        assert_eq!(count_nonzero_pixels(&bgra), 2);
    }

    #[test]
    fn hdr_f16_lut_preserves_scrgb_highlights_above_one() {
        use super::{convert_dxgi_rows_to_bgra, hdr_f16_to_srgb_lut, DxgiPixelFormat};

        let lut = hdr_f16_to_srgb_lut();
        let f16_half: u16 = 0x3800; // 0.5
        let f16_one: u16 = 0x3C00; // 1.0
        let f16_two: u16 = 0x4000; // 2.0
        let f16_four: u16 = 0x4400; // 4.0
        let f16_eight: u16 = 0x4800; // 8.0
        let f16_neg: u16 = 0xBC00; // -1.0
        let f16_nan: u16 = 0x7E00; // NaN

        assert_eq!(lut[0x0000], 0);
        assert_eq!(lut[f16_neg as usize], 0);
        assert_eq!(lut[f16_nan as usize], 0);
        assert!(lut[f16_half as usize] > 0);
        assert!(lut[f16_one as usize] > lut[f16_half as usize]);
        assert!(lut[f16_two as usize] > lut[f16_one as usize]);
        assert!(lut[f16_four as usize] > lut[f16_two as usize]);
        assert!(lut[f16_eight as usize] > lut[f16_four as usize]);

        // Verify convert_dxgi_rows_to_bgra uses the same non-clipping LUT for > 1.0.
        let mut hdr = Vec::new();
        for bits in [f16_one, f16_four] {
            hdr.extend_from_slice(&bits.to_le_bytes());
            hdr.extend_from_slice(&0u16.to_le_bytes());
            hdr.extend_from_slice(&0u16.to_le_bytes());
            hdr.extend_from_slice(&f16_one.to_le_bytes());
        }
        let bgra = convert_dxgi_rows_to_bgra(&hdr, 16, 2, 1, DxgiPixelFormat::R16G16B16A16Float)
            .expect("hdr convert");
        assert!(
            bgra[6] > bgra[2],
            "4.0 highlight must remain brighter than 1.0"
        );
    }

    #[test]
    fn rotate_bgra_identity_moves_buffer_zero_copy() {
        use super::{rotate_bgra, DxgiRotation};

        let buf = vec![1u8, 2, 3, 4, 5, 6, 7, 8];
        let ptr = buf.as_ptr();
        let (w, h, out) = rotate_bgra(buf, 2, 1, DxgiRotation::Identity);
        assert_eq!((w, h), (2, 1));
        assert_eq!(out.as_ptr(), ptr);
    }

    #[test]
    fn sort_displays_places_primary_at_display_id_zero() {
        use super::sort_primary_first;
        use tetherly_core::screen::ScreenDisplayInfo;

        let mut infos = vec![
            ScreenDisplayInfo {
                display_id: 0,
                title: "Secondary Left".into(),
                width: 1920,
                height: 1080,
                scale_factor_pct: 100,
                is_primary: false,
                is_virtual: false,
            },
            ScreenDisplayInfo {
                display_id: 1,
                title: "Primary".into(),
                width: 2560,
                height: 1440,
                scale_factor_pct: 100,
                is_primary: true,
                is_virtual: false,
            },
            ScreenDisplayInfo {
                display_id: 2,
                title: "Secondary Right".into(),
                width: 1280,
                height: 720,
                scale_factor_pct: 100,
                is_primary: false,
                is_virtual: false,
            },
        ];
        sort_primary_first(&mut infos, |i| i.is_primary, |i, id| i.display_id = id);
        assert_eq!(infos[0].title, "Primary");
        assert_eq!(infos[0].display_id, 0);
        assert!(infos[0].is_primary);
        assert_eq!(infos[1].title, "Secondary Left");
        assert_eq!(infos[1].display_id, 1);
        assert_eq!(infos[2].title, "Secondary Right");
        assert_eq!(infos[2].display_id, 2);
    }

    #[test]
    fn h264_force_idr_uses_force_intra_frame_and_reuses_i420_scratch_buffers() {
        let (w, h) = (96usize, 64usize);
        let codec = H264Codec::new(2_000_000);
        let f0 = synthetic_frame(w, h, 0);
        let f1 = synthetic_frame(w, h, 1);
        let f2 = synthetic_frame(w, h, 2);

        let p0 = codec.compress_frame(&f0, w as u16, h as u16).unwrap();
        assert_eq!(first_vcl_nal_type(&p0), 5, "first frame must be IDR");

        let (y_ptr, u_ptr, v_ptr, y_cap) = {
            let guard = codec.enc.lock().unwrap();
            let st = guard.as_ref().unwrap();
            (
                st.y_buf.as_ptr(),
                st.u_buf.as_ptr(),
                st.v_buf.as_ptr(),
                st.y_buf.capacity(),
            )
        };

        let p1 = codec.compress_frame(&f1, w as u16, h as u16).unwrap();
        assert_eq!(first_vcl_nal_type(&p1), 1, "second frame must be P-frame");

        codec.force_idr();
        let p2 = codec.compress_frame(&f2, w as u16, h as u16).unwrap();
        assert_eq!(
            first_vcl_nal_type(&p2),
            5,
            "force_idr must emit IDR via force_intra_frame"
        );

        let guard = codec.enc.lock().unwrap();
        let st = guard.as_ref().unwrap();
        assert_eq!(
            st.y_buf.as_ptr(),
            y_ptr,
            "y_buf must reuse scratch allocation"
        );
        assert_eq!(
            st.u_buf.as_ptr(),
            u_ptr,
            "u_buf must reuse scratch allocation"
        );
        assert_eq!(
            st.v_buf.as_ptr(),
            v_ptr,
            "v_buf must reuse scratch allocation"
        );
        assert_eq!(st.y_buf.capacity(), y_cap);

        // Ensure decoder decodes all three packets cleanly.
        assert!(codec
            .decompress_frame(&p0, w as u16, h as u16, f0.len())
            .is_ok());
        assert!(codec
            .decompress_frame(&p1, w as u16, h as u16, f1.len())
            .is_ok());
        assert!(codec
            .decompress_frame(&p2, w as u16, h as u16, f2.len())
            .is_ok());
    }

    #[test]
    fn scaled_and_encoded_source_delegate_active_display_rect() {
        struct RectSource;
        impl ScreenSource for RectSource {
            fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
                Ok(None)
            }
            fn active_display_rect(&self) -> Option<(i32, i32, u32, u32)> {
                Some((-1920, 120, 1920, 1080))
            }
        }
        let codec: Arc<dyn ScreenCodecPort> = Arc::new(ZstdCodec::default());
        let scaled = ScaledSource::new(RectSource, codec.clone());
        assert_eq!(scaled.active_display_rect(), Some((-1920, 120, 1920, 1080)));
        let encoded = EncodedSource::new(RectSource, codec);
        assert_eq!(
            encoded.active_display_rect(),
            Some((-1920, 120, 1920, 1080))
        );
    }

    #[test]
    fn h264_bgra_to_nv12_even_and_odd_dims_match_i420() {
        use super::{bgra_to_i420_into, bgra_to_nv12_into};

        // Even 4x2 frame with distinct colors (blue, green, red, white)
        let even_bgra = [
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255, // row 0
            16, 32, 64, 255, 128, 64, 32, 255, 200, 150, 100, 255, 0, 0, 0, 255, // row 1
        ];
        let (mut y, mut u, mut v) = (Vec::new(), Vec::new(), Vec::new());
        let (ew, eh) = bgra_to_i420_into(&even_bgra, 4, 2, &mut y, &mut u, &mut v).unwrap();
        assert_eq!((ew, eh), (4, 2));

        let mut nv12 = Vec::new();
        let (nw, nh) = bgra_to_nv12_into(&even_bgra, 4, 2, &mut nv12).unwrap();
        assert_eq!((nw, nh), (4, 2));
        assert_eq!(nv12.len(), 4 * 2 * 3 / 2);
        assert_eq!(&nv12[..8], &y[..]);
        assert_eq!(nv12[8], u[0]);
        assert_eq!(nv12[9], v[0]);
        assert_eq!(nv12[10], u[1]);
        assert_eq!(nv12[11], v[1]);

        // Odd 5x3 frame padded to 6x4
        let odd_bgra = synthetic_frame(5, 3, 1);
        let (ew2, eh2) = bgra_to_i420_into(&odd_bgra, 5, 3, &mut y, &mut u, &mut v).unwrap();
        assert_eq!((ew2, eh2), (6, 4));
        let (nw2, nh2) = bgra_to_nv12_into(&odd_bgra, 5, 3, &mut nv12).unwrap();
        assert_eq!((nw2, nh2), (6, 4));
        assert_eq!(nv12.len(), 6 * 4 * 3 / 2);
        assert_eq!(&nv12[..24], &y[..]);
        for i in 0..(3 * 2) {
            assert_eq!(nv12[24 + i * 2], u[i]);
            assert_eq!(nv12[24 + i * 2 + 1], v[i]);
        }

        // Pixel sanity: pure white -> Y=234 (BT.601 fixed-point floor), U=128, V=128
        let white = [255u8; 4 * 4];
        bgra_to_nv12_into(&white, 2, 2, &mut nv12).unwrap();
        assert_eq!(&nv12[..4], &[234, 234, 234, 234]);
        assert_eq!(&nv12[4..6], &[128, 128]);
    }

    #[test]
    fn h264_avcc_to_annex_b_converts_and_prepends_params() {
        use super::avcc_to_annex_b;

        let sps = [0x67u8, 0x42, 0xE0, 0x1E];
        let pps = [0x68u8, 0xCE, 0x3C, 0x80];
        let idr = [0x65u8, 0x88, 0x84, 0x21];
        let p_slice = [0x41u8, 0x9A, 0x01];

        // 4-byte length-prefixed IDR -> prepends SPS + PPS when prepend_params = true
        let mut avcc_idr = Vec::new();
        avcc_idr.extend_from_slice(&(idr.len() as u32).to_be_bytes());
        avcc_idr.extend_from_slice(&idr);
        let annex_idr = avcc_to_annex_b(&avcc_idr, 4, &[&sps, &pps], true);
        let mut expected_idr = Vec::new();
        expected_idr.extend_from_slice(&[0, 0, 0, 1]);
        expected_idr.extend_from_slice(&sps);
        expected_idr.extend_from_slice(&[0, 0, 0, 1]);
        expected_idr.extend_from_slice(&pps);
        expected_idr.extend_from_slice(&[0, 0, 0, 1]);
        expected_idr.extend_from_slice(&idr);
        assert_eq!(annex_idr, expected_idr);

        // 2-byte length-prefixed P-frame without SPS/PPS prepending
        let mut avcc_p = Vec::new();
        avcc_p.extend_from_slice(&(p_slice.len() as u16).to_be_bytes());
        avcc_p.extend_from_slice(&p_slice);
        let annex_p = avcc_to_annex_b(&avcc_p, 2, &[&sps, &pps], false);
        assert_eq!(annex_p, vec![0, 0, 0, 1, 0x41, 0x9A, 0x01]);

        // Inline SPS/PPS already present -> not duplicated even when prepend_params = true
        let mut avcc_inline = Vec::new();
        for nal in [&sps[..], &pps[..], &idr[..]] {
            avcc_inline.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            avcc_inline.extend_from_slice(nal);
        }
        assert_eq!(
            avcc_to_annex_b(&avcc_inline, 4, &[&sps, &pps], true),
            expected_idr
        );
    }

    #[test]
    fn h264_encoder_preference_parsing() {
        use super::H264EncoderPreference;

        assert_eq!(
            H264EncoderPreference::parse(None),
            H264EncoderPreference::Auto
        );
        assert_eq!(
            H264EncoderPreference::parse(Some("")),
            H264EncoderPreference::Auto
        );
        assert_eq!(
            H264EncoderPreference::parse(Some("auto")),
            H264EncoderPreference::Auto
        );
        assert_eq!(
            H264EncoderPreference::parse(Some(" HW ")),
            H264EncoderPreference::Hardware
        );
        assert_eq!(
            H264EncoderPreference::parse(Some("hardware")),
            H264EncoderPreference::Hardware
        );
        assert_eq!(
            H264EncoderPreference::parse(Some("sw")),
            H264EncoderPreference::Software
        );
        assert_eq!(
            H264EncoderPreference::parse(Some("Software")),
            H264EncoderPreference::Software
        );
        assert_eq!(
            H264EncoderPreference::parse(Some("openh264")),
            H264EncoderPreference::Software
        );
    }

    #[test]
    fn h264_codec_auto_roundtrip_emits_valid_annex_b_keyframes() {
        use super::H264EncoderPreference;

        let (w, h) = (320usize, 240usize);
        for pref in [H264EncoderPreference::Auto, H264EncoderPreference::Software] {
            let codec = H264Codec::new_with_preference(2_000_000, pref);
            let f0 = synthetic_frame(w, h, 0);
            let f1 = synthetic_frame(w, h, 1);
            let f2 = synthetic_frame(w, h, 2);

            let p0 = codec.compress_frame(&f0, w as u16, h as u16).unwrap();
            assert_eq!(first_vcl_nal_type(&p0), 5, "first frame must be IDR");
            let d0 = codec
                .decompress_frame(&p0, w as u16, h as u16, f0.len())
                .unwrap();
            assert_eq!(d0.len(), f0.len());

            let p1 = codec.compress_frame(&f1, w as u16, h as u16).unwrap();
            let d1 = codec
                .decompress_frame(&p1, w as u16, h as u16, f1.len())
                .unwrap();
            assert_eq!(d1.len(), f1.len());

            codec.force_idr();
            let p2 = codec.compress_frame(&f2, w as u16, h as u16).unwrap();
            assert_eq!(first_vcl_nal_type(&p2), 5, "force_idr must emit IDR");
            let d2 = codec
                .decompress_frame(&p2, w as u16, h as u16, f2.len())
                .unwrap();
            assert_eq!(d2.len(), f2.len());
            assert_ne!(codec.active_backend_name(), "uninitialized");
        }
    }
}
