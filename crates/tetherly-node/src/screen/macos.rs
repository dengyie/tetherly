// SPDX-License-Identifier: Apache-2.0 OR MIT
//! macOS screen capture via CoreGraphics. Self-contained: it imports only
//! absolute paths so this file compiles for its own target on its own, the
//! same way `cred/macos.rs` does.
//!
//! Capture path: `CGDisplayCreateImage` grabs the main display, then the image
//! is drawn into an explicit BGRA8 `CGBitmapContext` so the bytes arrive in a
//! format the wire already knows (`PixelFormat::Bgra8`, tightly packed,
//! top-down). Normalising through a known context matters: a wide-gamut or
//! Retina display can hand back 16-bit or RGBA samples, and the decoder on the
//! far side must never have to guess.
//!
//! Presentation on macOS needs an AppKit `NSWindow` (a CoreGraphics bitmap
//! context has no way to reach the screen), which the spec defers to a later
//! iteration; `present` therefore returns an honest `ScreenRefused` naming the
//! missing piece instead of pretending.
//!
//! `CGDisplayCreateImage` is soft-deprecated in favour of ScreenCaptureKit. It
//! is kept because ScreenCaptureKit requires a signed app bundle plus a user
//! consent prompt and would widen the dependency surface to AppKit; the
//! deprecation warning is allowed at the one call site rather than silenced
//! crate-wide. Screen Recording permission is a hard runtime requirement of the
//! OS: with it denied, this returns `ScreenRefused`, not a blank frame.

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};

use objc2_core_foundation::{CFRetained, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{
    CGBitmapContextCreate, CGBitmapContextGetBytesPerRow, CGBitmapContextGetData, CGBlendMode,
    CGColorSpace, CGContext, CGDirectDisplayID, CGDisplayBounds, CGDisplayCopyDisplayMode,
    CGDisplayModeGetPixelHeight, CGDisplayModeGetPixelWidth, CGDisplayPixelsHigh,
    CGDisplayPixelsWide, CGImage, CGImageAlphaInfo, CGImageByteOrderInfo, CGMainDisplayID,
};
// Imported apart from the rest so the soft-deprecation warning is allowed at
// this one line instead of being silenced across the whole module.
#[allow(deprecated)]
use objc2_core_graphics::CGDisplayCreateImage;
use tetherly_core::{
    CoreError, PixelFormat, ScreenDisplayInfo, ScreenFrame, ScreenRect, ScreenSource,
};

#[link(name = "CoreGraphics", kind = "framework")]
extern "C-unwind" {
    fn CGGetActiveDisplayList(
        max_displays: u32,
        active_displays: *mut CGDirectDisplayID,
        display_count: *mut u32,
    ) -> i32;
}

static ACTIVE_CG_DISPLAY_ID: AtomicU32 = AtomicU32::new(0);
static ACTIVE_DISPLAY_ID: AtomicU8 = AtomicU8::new(0);

fn cg_bounds_rect(bounds: CGRect, fallback_w: u32, fallback_h: u32) -> (i32, i32, u32, u32) {
    let left = bounds.origin.x.round() as i32;
    let top = bounds.origin.y.round() as i32;
    let pt_w = bounds.size.width.round().max(0.0) as u32;
    let pt_h = bounds.size.height.round().max(0.0) as u32;
    let w = if pt_w > 0 { pt_w } else { fallback_w };
    let h = if pt_h > 0 { pt_h } else { fallback_h };
    (left, top, w, h)
}

type DisplayRect = (i32, i32, u32, u32);
type EnumeratedCgDisplay = (CGDirectDisplayID, ScreenDisplayInfo, DisplayRect);

fn enumerate_cg_displays() -> Vec<EnumeratedCgDisplay> {
    let mut count: u32 = 0;
    let mut ids: Vec<CGDirectDisplayID> = Vec::new();
    let err = unsafe { CGGetActiveDisplayList(0, std::ptr::null_mut(), &mut count) };
    if err == 0 && count > 0 {
        ids.resize(count as usize, 0);
        let mut actual: u32 = 0;
        let err2 = unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut actual) };
        if err2 == 0 && actual > 0 {
            ids.truncate(actual as usize);
        } else {
            ids.clear();
        }
    }
    let main_id = CGMainDisplayID();
    if ids.is_empty() {
        ids.push(main_id);
    }
    ids.sort_by_key(|&id| id != main_id);

    ids.into_iter()
        .enumerate()
        .map(|(idx, cg_id)| {
            let display_id = idx.min(255) as u8;
            let is_primary = cg_id == main_id;
            let bounds = CGDisplayBounds(cg_id);
            let (px_w, px_h) = if let Some(mode) = CGDisplayCopyDisplayMode(cg_id) {
                let mw = CGDisplayModeGetPixelWidth(Some(&mode));
                let mh = CGDisplayModeGetPixelHeight(Some(&mode));
                if mw > 0 && mh > 0 {
                    (mw, mh)
                } else {
                    (CGDisplayPixelsWide(cg_id), CGDisplayPixelsHigh(cg_id))
                }
            } else {
                (CGDisplayPixelsWide(cg_id), CGDisplayPixelsHigh(cg_id))
            };
            let pt_w = bounds.size.width.round().max(0.0) as u32;
            let pt_h = bounds.size.height.round().max(0.0) as u32;
            let width = if px_w > 0 {
                px_w.min(u32::MAX as usize) as u32
            } else {
                pt_w.max(1)
            };
            let height = if px_h > 0 {
                px_h.min(u32::MAX as usize) as u32
            } else {
                pt_h.max(1)
            };
            let scale_factor_pct = if pt_w > 0 && px_w > 0 {
                ((px_w as f64 / pt_w as f64) * 100.0)
                    .round()
                    .clamp(50.0, 400.0) as u32
            } else {
                100
            };
            let title = if is_primary {
                format!("Display {} (Primary)", display_id + 1)
            } else {
                format!("Display {}", display_id + 1)
            };
            let info = ScreenDisplayInfo::new(
                display_id,
                title,
                width,
                height,
                scale_factor_pct,
                is_primary,
                false,
            );
            let rect = cg_bounds_rect(bounds, width, height);
            (cg_id, info, rect)
        })
        .collect()
}

fn active_cg_display() -> CGDirectDisplayID {
    let stored = ACTIVE_CG_DISPLAY_ID.load(Ordering::Acquire);
    if stored != 0 {
        return stored;
    }
    CGMainDisplayID()
}

/// Bytes per pixel for every v1 screen format.
const BPP: usize = 4;

/// Bitmap flags for a packed BGRA8 buffer.
///
/// `CGBitmapInfo` packs the alpha kind and the byte order into one u32, and
/// this value is load-bearing: it decides which byte of each pixel is red and
/// which is blue, so a typo here ships colour-swapped frames that only a real
/// display would reveal.
///
/// The byte order is pinned to `Order32Little` rather than `Order32Host` on
/// purpose. `ByteOrder32Little` + `AlphaPremultipliedFirst` describes the
/// *memory* layout as B,G,R,A no matter what the CPU does, which is exactly
/// what `PixelFormat::Bgra8` means on the wire; `Order32Host` would describe a
/// host-dependent layout instead, and the two would silently disagree on a
/// big-endian machine. The named `CGBitmapInfo::ByteOrder32Little` constant is
/// avoided only because the binding crate marks it deprecated.
const BGRA8: u32 = CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0;

/// Row stride to ask CoreGraphics for: `w * 4` rounded up to 16 bytes.
///
/// CoreGraphics prefers an aligned row and is free to pad or to reject a less
/// convenient stride, so the request is aligned and the padding is dropped when
/// the pixels are copied out. Asking for exactly `w * 4` would leave e.g. a
/// 1365-pixel-wide display (5460 bytes per row) at the mercy of the framework.
fn stride_for(w: usize) -> usize {
    (w * BPP).div_ceil(16) * 16
}

/// Copy `h` rows of `w * 4` bytes out of a `stride`-wide buffer, dropping the
/// padding. The buffer length is validated first so a short buffer is refused
/// rather than read out of bounds.
fn pack_rows(data: &[u8], stride: usize, w: usize, h: usize) -> Result<Vec<u8>, CoreError> {
    let row = w * BPP;
    let needed = stride
        .checked_mul(h)
        .ok_or_else(|| CoreError::ScreenRefused("macOS frame stride overflows".into()))?;
    if stride < row || data.len() < needed {
        return Err(CoreError::ScreenRefused(format!(
            "macOS bitmap buffer is {} bytes, need {needed} for stride {stride}",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(row * h);
    for y in 0..h {
        let start = y * stride;
        out.extend_from_slice(&data[start..start + row]);
    }
    Ok(out)
}

/// Capture the main display as one packed BGRA8 frame.
///
/// `Ok(None)` means the display reported no pixels (no session, or the screen
/// is locked), which the runtime treats as "no new frame" exactly the way
/// DXGI's `WAIT_TIMEOUT` is treated.
pub fn grab() -> Result<Option<ScreenFrame>, CoreError> {
    let mut display: CGDirectDisplayID = active_cg_display();
    let mut w = CGDisplayPixelsWide(display);
    let mut h = CGDisplayPixelsHigh(display);
    if w == 0 || h == 0 {
        let stored = ACTIVE_CG_DISPLAY_ID.load(Ordering::Acquire);
        if stored != 0 {
            let displays = enumerate_cg_displays();
            if !displays.iter().any(|(cg_id, _, _)| *cg_id == stored) {
                ACTIVE_CG_DISPLAY_ID.store(0, Ordering::Release);
                ACTIVE_DISPLAY_ID.store(0, Ordering::Release);
                display = CGMainDisplayID();
                w = CGDisplayPixelsWide(display);
                h = CGDisplayPixelsHigh(display);
            }
        }
        if w == 0 || h == 0 {
            return Ok(None);
        }
    }
    // The wire carries the rect as u16; anything wider cannot be expressed and
    // must be refused rather than silently truncated.
    if w > u16::MAX as usize || h > u16::MAX as usize {
        return Err(CoreError::ScreenRefused(format!(
            "main display {w}x{h} exceeds the u16 frame rect"
        )));
    }

    // Soft-deprecated in favour of ScreenCaptureKit; see the module note. It
    // returns `None` rather than a null pointer when Screen Recording
    // permission has not been granted, which is the usual first-run failure.
    #[allow(deprecated)]
    let image: CFRetained<CGImage> = match CGDisplayCreateImage(display) {
        Some(img) => img,
        None => {
            let stored = ACTIVE_CG_DISPLAY_ID.load(Ordering::Acquire);
            if stored != 0 {
                let displays = enumerate_cg_displays();
                if !displays.iter().any(|(cg_id, _, _)| *cg_id == stored) {
                    ACTIVE_CG_DISPLAY_ID.store(0, Ordering::Release);
                    ACTIVE_DISPLAY_ID.store(0, Ordering::Release);
                    display = CGMainDisplayID();
                    w = CGDisplayPixelsWide(display);
                    h = CGDisplayPixelsHigh(display);
                    if w == 0 || h == 0 {
                        return Ok(None);
                    }
                    if w > u16::MAX as usize || h > u16::MAX as usize {
                        return Err(CoreError::ScreenRefused(format!(
                            "main display {w}x{h} exceeds the u16 frame rect"
                        )));
                    }
                    #[allow(deprecated)]
                    CGDisplayCreateImage(display).ok_or_else(|| {
                        CoreError::ScreenRefused(
                            "CGDisplayCreateImage returned null (Screen Recording permission denied?)".into(),
                        )
                    })?
                } else {
                    return Err(CoreError::ScreenRefused(
                        "CGDisplayCreateImage returned null (Screen Recording permission denied?)"
                            .into(),
                    ));
                }
            } else {
                return Err(CoreError::ScreenRefused(
                    "CGDisplayCreateImage returned null (Screen Recording permission denied?)"
                        .into(),
                ));
            }
        }
    };
    let stride = stride_for(w);
    let image: &CGImage = &image;

    let color_space = CGColorSpace::new_device_rgb()
        .ok_or_else(|| CoreError::ScreenRefused("CGColorSpaceCreateDeviceRGB failed".into()))?;
    let color_space: &CGColorSpace = &color_space;

    // A null `data` makes the context allocate and own the backing store, so
    // there is no aliasing to reason about: the only pointer read below is the
    // one the context hands back, and it stays valid until the context drops at
    // the end of this function. The context is created per grab and never
    // stored in a `static` because `CGContext` is not `Send`/`Sync`.
    let ctx = unsafe {
        CGBitmapContextCreate(
            std::ptr::null_mut(),
            w,
            h,
            8,
            stride,
            Some(color_space),
            BGRA8,
        )
    }
    .ok_or_else(|| {
        CoreError::ScreenRefused(format!(
            "CGBitmapContextCreate returned null for {w}x{h} stride {stride}"
        ))
    })?;

    // The framework decides the real stride; use what it reports, not what we
    // asked for, and let `pack_rows` unpad it.
    let actual = CGBitmapContextGetBytesPerRow(Some(&ctx));

    // Copy, not blend: the context starts zeroed and the screenshot is wanted
    // verbatim, alpha included, without the ambient blend state tinting it.
    CGContext::set_blend_mode(Some(&ctx), CGBlendMode::Copy);
    CGContext::draw_image(
        Some(&ctx),
        CGRect::new(CGPoint::ZERO, CGSize::new(w as CGFloat, h as CGFloat)),
        Some(image),
    );

    let len = actual
        .checked_mul(h)
        .ok_or_else(|| CoreError::ScreenRefused("macOS bitmap size overflows".into()))?;
    let base = CGBitmapContextGetData(Some(&ctx));
    if base.is_null() {
        return Err(CoreError::ScreenRefused(
            "CGBitmapContextGetData returned null".into(),
        ));
    }
    // Safety: `base` is the live backing store of `ctx` and is exactly
    // `actual * h` bytes (that is the allocation CoreGraphics made for this
    // stride and height). The image was drawn over the full rect so every byte
    // is initialised, nothing mutates the buffer while it is read, and
    // `pack_rows` re-checks the length before slicing. `base` stays valid
    // until `ctx` drops, at the end of this function.
    let all = unsafe { std::slice::from_raw_parts(base as *const u8, len) };
    let bytes = pack_rows(all, actual, w, h)?;

    let rect = ScreenRect::new(0, 0, w as u16, h as u16)?;
    ScreenFrame::raw(0, rect, PixelFormat::Bgra8, bytes).map(Some)
}

/// macOS screen source. Stateless: CoreGraphics capture needs no persistent
/// handle, so `grab` can run concurrently without coordination.
#[derive(Debug, Clone, Default)]
pub struct MacSource;

impl MacSource {
    pub fn new() -> Self {
        Self
    }
}

impl ScreenSource for MacSource {
    fn grab(&self) -> Result<Option<ScreenFrame>, CoreError> {
        grab()
    }

    fn displays(&self) -> Vec<ScreenDisplayInfo> {
        let list: Vec<ScreenDisplayInfo> = enumerate_cg_displays()
            .into_iter()
            .map(|(_, info, _)| info)
            .collect();
        if list.is_empty() {
            vec![ScreenDisplayInfo::primary_default()]
        } else {
            list
        }
    }

    fn active_display_id(&self) -> u8 {
        ACTIVE_DISPLAY_ID.load(Ordering::Acquire)
    }

    fn switch_display(&self, id: u8) -> Result<(), CoreError> {
        let displays = enumerate_cg_displays();
        let Some((cg_id, _, _)) = displays
            .into_iter()
            .find(|(_, info, _)| info.display_id == id)
        else {
            return Err(CoreError::ScreenRefused(format!(
                "macOS display {id} not found"
            )));
        };
        ACTIVE_CG_DISPLAY_ID.store(cg_id, Ordering::Release);
        ACTIVE_DISPLAY_ID.store(id, Ordering::Release);
        Ok(())
    }

    fn active_display_rect(&self) -> Option<(i32, i32, u32, u32)> {
        let cg_id = active_cg_display();
        let bounds = CGDisplayBounds(cg_id);
        let px_w = CGDisplayPixelsWide(cg_id).min(u32::MAX as usize) as u32;
        let px_h = CGDisplayPixelsHigh(cg_id).min(u32::MAX as usize) as u32;
        let rect = cg_bounds_rect(bounds, px_w, px_h);
        if rect.2 > 0 && rect.3 > 0 {
            Some(rect)
        } else {
            None
        }
    }
}

/// The daemon side of the viewer subprocess (§9.7 呈现, v1.91). AppKit
/// windows must live on a main thread running NSApplication — impossible
/// inside the daemon's tokio frame pump — so `present` spawns
/// `tetherly-viewer` (installed next to this binary) and pipes decoded BGRA
/// frames to its stdin via a bounded latest-frame queue + background writer
/// thread so a blocked/slow pipe never stalls Tokio workers. Wire format per
/// frame, big-endian: `u32 w | u32 h | u32 body_len | BGRA`.
const VIEWER_QUEUE_CAP: usize = 2;

#[derive(Default)]
struct ViewerQueue {
    frames: std::collections::VecDeque<Vec<u8>>,
    closed: bool,
}

impl ViewerQueue {
    fn push_dropping_stale(&mut self, msg: Vec<u8>) {
        if self.closed {
            return;
        }
        while self.frames.len() >= VIEWER_QUEUE_CAP {
            self.frames.pop_front();
        }
        self.frames.push_back(msg);
    }
}

struct ViewerChild {
    shared: std::sync::Arc<(std::sync::Mutex<ViewerQueue>, std::sync::Condvar)>,
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

static VIEWER: std::sync::Mutex<Option<ViewerChild>> = std::sync::Mutex::new(None);

fn viewer_exe() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("tetherly-viewer")))
        .unwrap_or_else(|| std::path::PathBuf::from("tetherly-viewer"))
}

fn spawn_viewer_writer(
    mut child: std::process::Child,
    shared: std::sync::Arc<(std::sync::Mutex<ViewerQueue>, std::sync::Condvar)>,
    dead: std::sync::Arc<std::sync::atomic::AtomicBool>,
) {
    use std::io::Write as _;
    use std::sync::atomic::Ordering;

    std::thread::Builder::new()
        .name("tetherly-viewer-writer".into())
        .spawn(move || {
            let mut stdin = child.stdin.take();
            if stdin.is_none() {
                dead.store(true, Ordering::Release);
            } else {
                let (lock, cvar) = &*shared;
                loop {
                    let msg = {
                        let mut q = lock.lock().expect("viewer queue");
                        while q.frames.is_empty() && !q.closed {
                            q = cvar.wait(q).expect("viewer queue");
                        }
                        if q.closed {
                            break;
                        }
                        q.frames.pop_front()
                    };
                    if let Some(bytes) = msg {
                        if let Some(ref mut pipe) = stdin {
                            if pipe.write_all(&bytes).is_err() {
                                dead.store(true, Ordering::Release);
                                break;
                            }
                        }
                    }
                }
            }
            // Drop stdin so `tetherly-viewer` observes EOF and tears down cleanly.
            drop(stdin);
            for _ in 0..25 {
                match child.try_wait() {
                    Ok(Some(_)) | Err(_) => return,
                    Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        })
        .ok();
}

/// Present a decoded frame in the viewer window. Refuses honestly (the old
/// behaviour) whenever the viewer cannot be spawned or written to: a
/// headless session must never fake success.
pub fn present(frame: &ScreenFrame) -> Result<(), CoreError> {
    use std::sync::atomic::Ordering;

    if frame.format != PixelFormat::Bgra8 {
        return Err(CoreError::ScreenRefused(format!(
            "viewer presents tightly packed BGRA8 only, got {:?}",
            frame.format
        )));
    }
    if frame.bytes.len() != frame.rect.w as usize * frame.rect.h as usize * 4 {
        return Err(CoreError::ScreenRefused(
            "viewer frame body does not match its rect".into(),
        ));
    }
    let mut msg = Vec::with_capacity(12 + frame.bytes.len());
    msg.extend_from_slice(&(frame.rect.w as u32).to_be_bytes());
    msg.extend_from_slice(&(frame.rect.h as u32).to_be_bytes());
    msg.extend_from_slice(&(frame.bytes.len() as u32).to_be_bytes());
    msg.extend_from_slice(&frame.bytes);

    let mut guard = VIEWER.lock().expect("viewer");
    if let Some(existing) = guard.as_ref() {
        if existing.dead.load(Ordering::Acquire) {
            if let Some(old) = guard.take() {
                let (lock, cvar) = &*old.shared;
                let mut q = lock.lock().expect("viewer queue");
                q.closed = true;
                q.frames.clear();
                cvar.notify_all();
            }
            return Err(CoreError::ScreenRefused(
                "tetherly-viewer went away; it will restart on the next frame".into(),
            ));
        }
    }
    if guard.is_none() {
        let child = std::process::Command::new(viewer_exe())
            .arg("--title")
            .arg("Tetherly")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .map_err(|e| {
                CoreError::ScreenRefused(format!(
                    "spawning tetherly-viewer failed ({e}); macOS present needs the AppKit viewer subprocess"
                ))
            })?;
        let shared = std::sync::Arc::new((
            std::sync::Mutex::new(ViewerQueue::default()),
            std::sync::Condvar::new(),
        ));
        let dead = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        spawn_viewer_writer(child, shared.clone(), dead.clone());
        *guard = Some(ViewerChild { shared, dead });
    }
    let viewer = guard.as_ref().expect("just inserted");
    let (lock, cvar) = &*viewer.shared;
    {
        let mut q = lock.lock().expect("viewer queue");
        q.push_dropping_stale(msg);
    }
    cvar.notify_one();
    Ok(())
}

/// Close the AppKit viewer subprocess (`tetherly-viewer`), if running, by
/// signalling the writer thread to close stdin and reap the child without
/// blocking the caller.
pub fn close() {
    let viewer = {
        let mut guard = VIEWER.lock().expect("viewer");
        guard.take()
    };
    let Some(viewer) = viewer else {
        return;
    };
    let (lock, cvar) = &*viewer.shared;
    {
        let mut q = lock.lock().expect("viewer queue");
        q.closed = true;
        q.frames.clear();
    }
    cvar.notify_all();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgra8_is_premultiplied_first_with_little_endian_32bit_words() {
        assert_eq!(CGImageAlphaInfo::PremultipliedFirst.0, 2);
        assert_eq!(CGImageByteOrderInfo::Order32Little.0, 2 << 12);
        assert_eq!(BGRA8, 2 | (2 << 12), "BGRA8 must name B,G,R,A in memory");
    }

    #[test]
    fn stride_for_rounds_up_to_sixteen_bytes() {
        assert_eq!(stride_for(1), 16);
        assert_eq!(stride_for(4), 16);
        assert_eq!(stride_for(5), 32);
        assert_eq!(stride_for(1920), 1920 * 4);
        // 1365 * 4 = 5460, which is not a multiple of 16.
        assert_eq!(stride_for(1365), 1365 * 4 + 12);
    }

    #[test]
    fn pack_rows_drops_row_padding() {
        // Two 1-pixel rows padded out to a 16-byte stride.
        let mut src = vec![0u8; 32];
        src[0..4].copy_from_slice(&[1, 2, 3, 4]);
        src[16..20].copy_from_slice(&[5, 6, 7, 8]);
        assert_eq!(
            pack_rows(&src, 16, 1, 2).unwrap(),
            vec![1, 2, 3, 4, 5, 6, 7, 8]
        );
    }

    #[test]
    fn pack_rows_accepts_a_stride_equal_to_a_row() {
        assert_eq!(pack_rows(&[1, 2, 3, 4], 4, 1, 1).unwrap(), vec![1, 2, 3, 4]);
    }

    #[test]
    fn pack_rows_rejects_a_stride_smaller_than_a_row() {
        assert!(pack_rows(&[0u8; 16], 4, 2, 1).is_err());
    }

    #[test]
    fn pack_rows_rejects_a_truncated_buffer() {
        assert!(pack_rows(&[0u8; 8], 16, 1, 2).is_err());
    }

    /// v1.91: present now drives the `tetherly-viewer` subprocess; a valid
    /// BGRA frame must NOT be refused in principle (it would spawn the
    /// viewer, which CI and unit tests must not do — that path is verified
    /// by compilation and Manual-required on a real GUI session). The
    /// testable contract is the guard rails: wrong pixel format and a body
    /// that disagrees with the rect refuse honestly, without spawning.
    #[test]
    fn present_refuses_non_bgra_and_mismatched_bodies() {
        let rect = ScreenRect::new(0, 0, 4, 4).unwrap();
        let rgba = ScreenFrame::raw(1, rect, PixelFormat::Rgba8, vec![0u8; 4 * 4 * 4]).unwrap();
        match present(&rgba) {
            Err(CoreError::ScreenRefused(msg)) => {
                assert!(msg.contains("BGRA8"), "{msg}");
            }
            other => panic!("Rgba8 must refuse, got {other:?}"),
        }
        // raw() refuses a mismatched body at construction, so the short-body
        // frame is built literally to reach the presenter's own guard.
        let short = ScreenFrame {
            seq: 2,
            rect,
            format: PixelFormat::Bgra8,
            codec_tag: 0,
            stride: 0,
            bytes: vec![0u8; 8],
        };
        match present(&short) {
            Err(CoreError::ScreenRefused(msg)) => {
                assert!(msg.contains("rect"), "{msg}");
            }
            other => panic!("short body must refuse, got {other:?}"),
        }
    }

    #[test]
    fn viewer_queue_drops_oldest_stale_frame_when_full() {
        let mut q = ViewerQueue::default();
        q.push_dropping_stale(vec![1]);
        q.push_dropping_stale(vec![2]);
        q.push_dropping_stale(vec![3]);
        assert_eq!(q.frames.len(), VIEWER_QUEUE_CAP);
        assert_eq!(q.frames.front().unwrap(), &vec![2]);
        assert_eq!(q.frames.back().unwrap(), &vec![3]);
    }
}
