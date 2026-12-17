// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Bidirectional screen audio: Windows WASAPI loopback + render player,
//! macOS CoreAudio Process Tap (macOS 14.2+) + AudioToolbox AudioQueue player,
//! and pure-Rust sample rate / channel conversion helpers.

#[cfg(any(windows, target_os = "macos"))]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
#[cfg(any(windows, target_os = "macos"))]
use std::sync::Arc;
use tetherly_core::ScreenAudioFrame;
#[cfg(any(windows, target_os = "macos"))]
use tetherly_core::AUDIO_CODEC_PCM_S16LE;

/// Environment variable that enables opt-in CoreAudio callback telemetry (`1`, `true`, `yes`).
pub const AUDIO_TELEMETRY_ENV: &str = "TETHERLY_AUDIO_TELEMETRY";

/// Parse an opt-in telemetry flag string (`"1"`, `"true"`, `"yes"`, case-insensitive, trimmed).
pub fn parse_telemetry_flag(val: Option<&str>) -> bool {
    let Some(raw) = val else {
        return false;
    };
    let trimmed = raw.trim();
    trimmed == "1" || trimmed.eq_ignore_ascii_case("true") || trimmed.eq_ignore_ascii_case("yes")
}

/// Point-in-time snapshot of real-time audio callback measurements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AudioCallbackSnapshot {
    pub elapsed_ms: u64,
    pub callbacks: u64,
    pub interval_samples: u64,
    pub min_interval_us: u64,
    pub max_interval_us: u64,
    pub avg_interval_us: u64,
    pub max_duration_us: u64,
    pub avg_duration_us: u64,
    pub alloc_events: u64,
    pub pending_pcm_peak_bytes: u64,
    pub channel_full_drops: u64,
    pub underrun_callbacks: u64,
    pub underrun_silence_bytes: u64,
    pub overflow_drop_bytes: u64,
}

/// Lock-free, zero-allocation atomic telemetry collector for audio callbacks.
#[derive(Debug)]
pub struct AudioCallbackTelemetry {
    enabled: bool,
    callbacks: AtomicU64,
    last_callback_us: AtomicU64,
    interval_samples: AtomicU64,
    min_interval_us: AtomicU64,
    max_interval_us: AtomicU64,
    sum_interval_us: AtomicU64,
    max_duration_us: AtomicU64,
    sum_duration_us: AtomicU64,
    alloc_events: AtomicU64,
    pending_pcm_peak_bytes: AtomicU64,
    channel_full_drops: AtomicU64,
    underrun_callbacks: AtomicU64,
    underrun_silence_bytes: AtomicU64,
    overflow_drop_bytes: AtomicU64,
}

impl Default for AudioCallbackTelemetry {
    fn default() -> Self {
        Self::new(false)
    }
}

impl AudioCallbackTelemetry {
    /// Construct a collector configured from [`AUDIO_TELEMETRY_ENV`] (default OFF).
    pub fn from_env() -> Self {
        let enabled = parse_telemetry_flag(std::env::var(AUDIO_TELEMETRY_ENV).ok().as_deref());
        Self::new(enabled)
    }

    /// Construct a collector with explicit enabled state.
    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            callbacks: AtomicU64::new(0),
            last_callback_us: AtomicU64::new(u64::MAX),
            interval_samples: AtomicU64::new(0),
            min_interval_us: AtomicU64::new(u64::MAX),
            max_interval_us: AtomicU64::new(0),
            sum_interval_us: AtomicU64::new(0),
            max_duration_us: AtomicU64::new(0),
            sum_duration_us: AtomicU64::new(0),
            alloc_events: AtomicU64::new(0),
            pending_pcm_peak_bytes: AtomicU64::new(0),
            channel_full_drops: AtomicU64::new(0),
            underrun_callbacks: AtomicU64::new(0),
            underrun_silence_bytes: AtomicU64::new(0),
            overflow_drop_bytes: AtomicU64::new(0),
        }
    }

    /// Fast check whether telemetry recording is active.
    #[inline]
    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Record one real-time callback invocation (zero allocations, zero locks, zero I/O).
    pub fn record_callback(
        &self,
        since_start_us: u64,
        duration_us: u64,
        alloc_events: u64,
        pending_bytes: u64,
    ) {
        if !self.enabled {
            return;
        }
        self.callbacks.fetch_add(1, Ordering::Relaxed);
        let prev = self
            .last_callback_us
            .swap(since_start_us, Ordering::Relaxed);
        if prev != u64::MAX && since_start_us >= prev {
            let interval = since_start_us - prev;
            self.interval_samples.fetch_add(1, Ordering::Relaxed);
            self.min_interval_us.fetch_min(interval, Ordering::Relaxed);
            self.max_interval_us.fetch_max(interval, Ordering::Relaxed);
            self.sum_interval_us.fetch_add(interval, Ordering::Relaxed);
        }
        self.max_duration_us
            .fetch_max(duration_us, Ordering::Relaxed);
        self.sum_duration_us
            .fetch_add(duration_us, Ordering::Relaxed);
        if alloc_events > 0 {
            self.alloc_events.fetch_add(alloc_events, Ordering::Relaxed);
        }
        self.pending_pcm_peak_bytes
            .fetch_max(pending_bytes, Ordering::Relaxed);
    }

    /// Record a capture frame dropped because the downstream channel was full.
    pub fn record_channel_full_drop(&self) {
        if !self.enabled {
            return;
        }
        self.channel_full_drops.fetch_add(1, Ordering::Relaxed);
    }

    /// Record an output callback underrun that padded `silence_bytes` of zeros.
    pub fn record_underrun(&self, silence_bytes: u64) {
        if !self.enabled {
            return;
        }
        self.underrun_callbacks.fetch_add(1, Ordering::Relaxed);
        if silence_bytes > 0 {
            self.underrun_silence_bytes
                .fetch_add(silence_bytes, Ordering::Relaxed);
        }
    }

    /// Record `dropped_bytes` discarded from the player queue due to overflow.
    pub fn record_overflow_drop(&self, dropped_bytes: u64) {
        if !self.enabled || dropped_bytes == 0 {
            return;
        }
        self.overflow_drop_bytes
            .fetch_add(dropped_bytes, Ordering::Relaxed);
    }

    /// Capture an aggregated snapshot of all counters at `elapsed_ms`.
    pub fn snapshot(&self, elapsed_ms: u64) -> AudioCallbackSnapshot {
        let callbacks = self.callbacks.load(Ordering::Relaxed);
        let interval_samples = self.interval_samples.load(Ordering::Relaxed);
        let raw_min_interval = self.min_interval_us.load(Ordering::Relaxed);
        let min_interval_us = if interval_samples == 0 || raw_min_interval == u64::MAX {
            0
        } else {
            raw_min_interval
        };
        let max_interval_us = self.max_interval_us.load(Ordering::Relaxed);
        let sum_interval_us = self.sum_interval_us.load(Ordering::Relaxed);
        let avg_interval_us = sum_interval_us.checked_div(interval_samples).unwrap_or(0);
        let max_duration_us = self.max_duration_us.load(Ordering::Relaxed);
        let sum_duration_us = self.sum_duration_us.load(Ordering::Relaxed);
        let avg_duration_us = sum_duration_us.checked_div(callbacks).unwrap_or(0);

        AudioCallbackSnapshot {
            elapsed_ms,
            callbacks,
            interval_samples,
            min_interval_us,
            max_interval_us,
            avg_interval_us,
            max_duration_us,
            avg_duration_us,
            alloc_events: self.alloc_events.load(Ordering::Relaxed),
            pending_pcm_peak_bytes: self.pending_pcm_peak_bytes.load(Ordering::Relaxed),
            channel_full_drops: self.channel_full_drops.load(Ordering::Relaxed),
            underrun_callbacks: self.underrun_callbacks.load(Ordering::Relaxed),
            underrun_silence_bytes: self.underrun_silence_bytes.load(Ordering::Relaxed),
            overflow_drop_bytes: self.overflow_drop_bytes.load(Ordering::Relaxed),
        }
    }
}

pub const TARGET_AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_AUDIO_CHANNELS: u8 = 2;

/// 20 ms chunk at 48 kHz stereo S16LE = 960 frames * 4 bytes = 3,840 bytes.
pub const AUDIO_CHUNK_BYTES: usize =
    (TARGET_AUDIO_SAMPLE_RATE as usize / 50) * (TARGET_AUDIO_CHANNELS as usize) * 2;

#[inline]
fn decode_mix_sample(slice: &[u8], is_float: bool) -> f32 {
    if is_float {
        let v = f32::from_le_bytes(slice[..4].try_into().unwrap());
        if v.is_finite() {
            v.clamp(-1.0, 1.0)
        } else {
            0.0
        }
    } else {
        let s = i16::from_le_bytes(slice[..2].try_into().unwrap());
        (s as f32) / 32768.0
    }
}

#[inline]
fn f32_to_s16le(sample: f32) -> [u8; 2] {
    let s = (sample.clamp(-1.0, 1.0) * 32767.0)
        .round()
        .clamp(-32768.0, 32767.0) as i16;
    s.to_le_bytes()
}

/// Stateful continuous linear audio resampler carrying exact rational phase and
/// the previous packet's boundary stereo sample across successive 10-20 ms chunks.
#[derive(Debug, Clone)]
pub struct LinearResampler {
    src_rate: u32,
    dst_rate: u32,
    idx: isize,
    frac_num: u64,
    prev: [f32; 2],
    has_prev: bool,
}

impl Default for LinearResampler {
    fn default() -> Self {
        Self::new()
    }
}

impl LinearResampler {
    pub fn new() -> Self {
        Self {
            src_rate: 0,
            dst_rate: 0,
            idx: 0,
            frac_num: 0,
            prev: [0.0, 0.0],
            has_prev: false,
        }
    }

    pub fn reset(&mut self) {
        self.src_rate = 0;
        self.dst_rate = 0;
        self.idx = 0;
        self.frac_num = 0;
        self.prev = [0.0, 0.0];
        self.has_prev = false;
    }

    fn prepare(&mut self, src_rate: u32, dst_rate: u32) {
        if self.src_rate != src_rate || self.dst_rate != dst_rate {
            self.src_rate = src_rate;
            self.dst_rate = dst_rate;
            self.idx = 0;
            self.frac_num = 0;
            self.prev = [0.0, 0.0];
            self.has_prev = false;
        }
    }

    fn step_frames<R, E>(
        &mut self,
        src_frames: usize,
        src_rate: u32,
        dst_rate: u32,
        max_out_frames: usize,
        read_lr: R,
        mut emit: E,
    ) -> usize
    where
        R: Fn(usize) -> [f32; 2],
        E: FnMut([f32; 2]),
    {
        if src_frames == 0 || src_rate == 0 || dst_rate == 0 || max_out_frames == 0 {
            return 0;
        }
        self.prepare(src_rate, dst_rate);
        if src_rate == dst_rate {
            let count = src_frames.min(max_out_frames);
            for i in 0..count {
                emit(read_lr(i));
            }
            self.prev = read_lr(src_frames - 1);
            self.has_prev = true;
            self.idx = 0;
            self.frac_num = 0;
            return count;
        }

        let src_u = src_rate as u64;
        let dst_u = dst_rate as u64;
        let dst_f = dst_rate as f32;
        let last_idx = (src_frames - 1) as isize;
        let mut emitted = 0usize;

        while emitted < max_out_frames {
            if self.idx > last_idx || (self.idx == last_idx && self.frac_num > 0) {
                break;
            }
            let sample = if self.idx < 0 {
                let a = if self.has_prev { self.prev } else { read_lr(0) };
                let b = read_lr(0);
                let frac = (self.frac_num as f32) / dst_f;
                [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
            } else if self.idx == last_idx {
                read_lr(last_idx as usize)
            } else {
                let i0 = self.idx as usize;
                let a = read_lr(i0);
                let b = read_lr(i0 + 1);
                let frac = (self.frac_num as f32) / dst_f;
                [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
            };
            emit(sample);
            emitted += 1;

            let num = self.frac_num + src_u;
            self.idx += (num / dst_u) as isize;
            self.frac_num = num % dst_u;
        }

        self.prev = read_lr(src_frames - 1);
        self.has_prev = true;
        self.idx -= src_frames as isize;
        emitted
    }

    /// Stateful mix-format -> 48 kHz stereo S16LE conversion across chunks.
    pub fn convert_mix_samples_to_48k_stereo_s16le(
        &mut self,
        input: &[u8],
        src_rate: u32,
        src_channels: u8,
        is_float: bool,
    ) -> Vec<u8> {
        if input.is_empty() || src_rate == 0 || src_channels == 0 {
            return Vec::new();
        }
        let ch = src_channels as usize;
        let bps = if is_float { 4 } else { 2 };
        let frame_bytes = ch * bps;
        let frame_count = input.len() / frame_bytes;
        if frame_count == 0 {
            return Vec::new();
        }
        let est_frames =
            ((frame_count as u64 * TARGET_AUDIO_SAMPLE_RATE as u64) / src_rate as u64) + 2;
        let mut out = Vec::with_capacity((est_frames as usize) * 4);
        let read_lr = |f: usize| -> [f32; 2] {
            let base = f * frame_bytes;
            let l = decode_mix_sample(&input[base..], is_float);
            let r = if ch >= 2 {
                decode_mix_sample(&input[base + bps..], is_float)
            } else {
                l
            };
            [l, r]
        };
        self.step_frames(
            frame_count,
            src_rate,
            TARGET_AUDIO_SAMPLE_RATE,
            usize::MAX,
            read_lr,
            |lr| {
                out.extend_from_slice(&f32_to_s16le(lr[0]));
                out.extend_from_slice(&f32_to_s16le(lr[1]));
            },
        );
        out
    }

    /// Stateful S16LE -> render mix-format conversion across chunks.
    pub fn convert_s16le_to_render_format(
        &mut self,
        pcm: &[u8],
        src_rate: u32,
        src_channels: u8,
        dst_rate: u32,
        dst_channels: u8,
        dst_is_float: bool,
    ) -> Vec<u8> {
        if pcm.is_empty()
            || src_rate == 0
            || src_channels == 0
            || dst_rate == 0
            || dst_channels == 0
        {
            return Vec::new();
        }
        let sc = src_channels as usize;
        let dc = dst_channels as usize;
        let src_frames = pcm.len() / (sc * 2);
        if src_frames == 0 {
            return Vec::new();
        }
        let est_frames = ((src_frames as u64 * dst_rate as u64) / src_rate as u64) + 2;
        let sample_bytes = if dst_is_float { 4 } else { 2 };
        let mut out = Vec::with_capacity((est_frames as usize) * dc * sample_bytes);
        let read_lr = |f: usize| -> [f32; 2] {
            let base = f * sc * 2;
            let l = decode_mix_sample(&pcm[base..], false);
            let r = if sc >= 2 {
                decode_mix_sample(&pcm[base + 2..], false)
            } else {
                l
            };
            [l, r]
        };
        self.step_frames(
            src_frames,
            src_rate,
            dst_rate,
            usize::MAX,
            read_lr,
            |[l, r]| {
                for c in 0..dc {
                    let v = match c {
                        0 => l,
                        1 => r,
                        _ => 0.0,
                    }
                    .clamp(-1.0, 1.0);
                    if dst_is_float {
                        out.extend_from_slice(&v.to_le_bytes());
                    } else {
                        out.extend_from_slice(&f32_to_s16le(v));
                    }
                }
            },
        );
        out
    }

    /// Zero-allocation stateful converter for real-time audio callbacks.
    pub fn convert_coreaudio_buffers_to_48k_stereo_s16le_into(
        &mut self,
        buffers: &[&[u8]],
        src_rate: u32,
        src_channels: u8,
        is_float: bool,
        is_non_interleaved: bool,
        out: &mut [u8],
    ) -> usize {
        if buffers.is_empty() || src_rate == 0 || src_channels == 0 || out.len() < 4 {
            return 0;
        }
        let bps = if is_float { 4 } else { 2 };
        let ch = src_channels as usize;
        let frame_bytes = ch * bps;
        let (left, right, src_frames) = if !is_non_interleaved {
            let buf0 = buffers[0];
            let frames = buf0.len() / frame_bytes;
            (buf0, buf0, frames)
        } else {
            let l = buffers[0];
            let r = if buffers.len() >= 2 { buffers[1] } else { l };
            let frames = l.len().min(r.len()) / bps;
            (l, r, frames)
        };
        if src_frames == 0 {
            return 0;
        }
        let max_out_frames = out.len() / 4;
        let read_lr = |frame_idx: usize| -> [f32; 2] {
            if !is_non_interleaved {
                let base = frame_idx * frame_bytes;
                let l = decode_mix_sample(&left[base..], is_float);
                let r = if ch >= 2 {
                    decode_mix_sample(&left[base + bps..], is_float)
                } else {
                    l
                };
                [l, r]
            } else {
                let off = frame_idx * bps;
                [
                    decode_mix_sample(&left[off..], is_float),
                    decode_mix_sample(&right[off..], is_float),
                ]
            }
        };
        let mut idx = 0usize;
        let emitted = self.step_frames(
            src_frames,
            src_rate,
            TARGET_AUDIO_SAMPLE_RATE,
            max_out_frames,
            read_lr,
            |lr| {
                let dst = idx * 4;
                out[dst..dst + 2].copy_from_slice(&f32_to_s16le(lr[0]));
                out[dst + 2..dst + 4].copy_from_slice(&f32_to_s16le(lr[1]));
                idx += 1;
            },
        );
        emitted * 4
    }
}

/// Convert raw WASAPI mix-format samples (IEEE float32 or S16LE PCM, arbitrary
/// channel count and sample rate) into 48 kHz stereo S16LE PCM bytes.
pub fn convert_mix_samples_to_48k_stereo_s16le(
    input: &[u8],
    src_rate: u32,
    src_channels: u8,
    is_float: bool,
) -> Vec<u8> {
    if input.is_empty() || src_rate == 0 || src_channels == 0 {
        return Vec::new();
    }
    let ch = src_channels as usize;
    let bps = if is_float { 4 } else { 2 };
    let frame_bytes = ch * bps;
    let frame_count = input.len() / frame_bytes;
    if frame_count == 0 {
        return Vec::new();
    }

    let mut stereo: Vec<[f32; 2]> = Vec::with_capacity(frame_count);
    for f in 0..frame_count {
        let base = f * frame_bytes;
        let read_sample = |c: usize| -> f32 {
            let off = base + c * bps;
            if is_float {
                let v = f32::from_le_bytes(input[off..off + 4].try_into().unwrap());
                if v.is_finite() {
                    v.clamp(-1.0, 1.0)
                } else {
                    0.0
                }
            } else {
                let s = i16::from_le_bytes(input[off..off + 2].try_into().unwrap());
                (s as f32) / 32768.0
            }
        };
        let l = read_sample(0);
        let r = if ch >= 2 { read_sample(1) } else { l };
        stereo.push([l, r]);
    }

    let out_frames = if src_rate == TARGET_AUDIO_SAMPLE_RATE {
        stereo.len()
    } else {
        ((stereo.len() as u64 * TARGET_AUDIO_SAMPLE_RATE as u64) / src_rate as u64).max(1) as usize
    };
    let mut out = Vec::with_capacity(out_frames * 4);
    for i in 0..out_frames {
        let [l, r] = if src_rate == TARGET_AUDIO_SAMPLE_RATE {
            stereo[i]
        } else {
            let pos = (i as f64) * (src_rate as f64) / (TARGET_AUDIO_SAMPLE_RATE as f64);
            let idx = (pos as usize).min(stereo.len() - 1);
            let next = (idx + 1).min(stereo.len() - 1);
            let frac = (pos - idx as f64) as f32;
            [
                stereo[idx][0] + (stereo[next][0] - stereo[idx][0]) * frac,
                stereo[idx][1] + (stereo[next][1] - stereo[idx][1]) * frac,
            ]
        };
        let l_i16 = (l.clamp(-1.0, 1.0) * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        let r_i16 = (r.clamp(-1.0, 1.0) * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&l_i16.to_le_bytes());
        out.extend_from_slice(&r_i16.to_le_bytes());
    }
    out
}

/// Convert interleaved S16LE PCM (`src_rate`, `src_channels`) to a render
/// endpoint's mix format (`dst_rate`, `dst_channels`, float32 or S16LE).
pub fn convert_s16le_to_render_format(
    pcm: &[u8],
    src_rate: u32,
    src_channels: u8,
    dst_rate: u32,
    dst_channels: u8,
    dst_is_float: bool,
) -> Vec<u8> {
    if pcm.is_empty() || src_rate == 0 || src_channels == 0 || dst_rate == 0 || dst_channels == 0 {
        return Vec::new();
    }
    let sc = src_channels as usize;
    let dc = dst_channels as usize;
    let src_frames = pcm.len() / (sc * 2);
    if src_frames == 0 {
        return Vec::new();
    }

    let mut stereo: Vec<[f32; 2]> = Vec::with_capacity(src_frames);
    for f in 0..src_frames {
        let base = f * sc * 2;
        let l = i16::from_le_bytes(pcm[base..base + 2].try_into().unwrap()) as f32 / 32768.0;
        let r = if sc >= 2 {
            i16::from_le_bytes(pcm[base + 2..base + 4].try_into().unwrap()) as f32 / 32768.0
        } else {
            l
        };
        stereo.push([l, r]);
    }

    let dst_frames = if src_rate == dst_rate {
        stereo.len()
    } else {
        ((stereo.len() as u64 * dst_rate as u64) / src_rate as u64).max(1) as usize
    };
    let sample_bytes = if dst_is_float { 4 } else { 2 };
    let mut out = Vec::with_capacity(dst_frames * dc * sample_bytes);
    for i in 0..dst_frames {
        let [l, r] = if src_rate == dst_rate {
            stereo[i]
        } else {
            let pos = (i as f64) * (src_rate as f64) / (dst_rate as f64);
            let idx = (pos as usize).min(stereo.len() - 1);
            let next = (idx + 1).min(stereo.len() - 1);
            let frac = (pos - idx as f64) as f32;
            [
                stereo[idx][0] + (stereo[next][0] - stereo[idx][0]) * frac,
                stereo[idx][1] + (stereo[next][1] - stereo[idx][1]) * frac,
            ]
        };
        for c in 0..dc {
            let v = match c {
                0 => l,
                1 => r,
                _ => 0.0,
            }
            .clamp(-1.0, 1.0);
            if dst_is_float {
                out.extend_from_slice(&v.to_le_bytes());
            } else {
                let s = (v * 32767.0).round().clamp(-32768.0, 32767.0) as i16;
                out.extend_from_slice(&s.to_le_bytes());
            }
        }
    }
    out
}

/// Lock-free single-producer / single-consumer circular byte buffer.
///
/// Split ownership (`SpscProducer` + `SpscConsumer`, both `Send + !Sync`) makes
/// single-writer / single-reader invariants enforceable in safe Rust, with
/// `Acquire`/`Release` cursor ordering and zero heap allocations per callback.
#[derive(Debug)]
struct SpscRingInner {
    buf: Box<[std::cell::UnsafeCell<u8>]>,
    cap: usize,
    mask: usize,
    head: AtomicUsize,
    tail: AtomicUsize,
}

// SAFETY: `spsc_byte_ring()` issues exactly one `!Sync` `SpscProducer` and one
// `!Sync` `SpscConsumer`. Producer only mutates `[tail .. head + cap)` via
// `UnsafeCell::raw_get` and publishes via `tail.store(..., Release)`; consumer
// only reads `[head .. tail)` synchronized via `tail.load(Acquire)` and commits
// via `head.store(..., Release)`. No aliasing `&[u8]` / `&mut [u8]` slices over
// backing ring storage are ever created.
unsafe impl Send for SpscRingInner {}
unsafe impl Sync for SpscRingInner {}

impl SpscRingInner {
    #[inline]
    fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }

    #[inline]
    fn capacity(&self) -> usize {
        self.cap
    }
}

/// Exclusive producer endpoint for an SPSC PCM byte ring (`Send + !Sync`).
#[derive(Debug)]
pub struct SpscProducer {
    inner: std::sync::Arc<SpscRingInner>,
    _not_sync: std::marker::PhantomData<std::cell::Cell<()>>,
}

/// Exclusive consumer endpoint for an SPSC PCM byte ring (`Send + !Sync`).
#[derive(Debug)]
pub struct SpscConsumer {
    inner: std::sync::Arc<SpscRingInner>,
    _not_sync: std::marker::PhantomData<std::cell::Cell<()>>,
}

/// Allocate a power-of-two SPSC byte ring with capacity at least `min_bytes`
/// and return its unique `(SpscProducer, SpscConsumer)` endpoint pair.
pub fn spsc_byte_ring(min_bytes: usize) -> (SpscProducer, SpscConsumer) {
    let cap = min_bytes.max(2).next_power_of_two();
    let buf: Box<[std::cell::UnsafeCell<u8>]> = (0..cap)
        .map(|_| std::cell::UnsafeCell::new(0u8))
        .collect::<Vec<_>>()
        .into_boxed_slice();
    let inner = std::sync::Arc::new(SpscRingInner {
        buf,
        cap,
        mask: cap - 1,
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
    });
    (
        SpscProducer {
            inner: std::sync::Arc::clone(&inner),
            _not_sync: std::marker::PhantomData,
        },
        SpscConsumer {
            inner,
            _not_sync: std::marker::PhantomData,
        },
    )
}

impl SpscProducer {
    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// # Safety
    /// Caller must hold exclusive producer access (`&mut self`) and ensure
    /// at least `data.len()` free bytes starting at `tail`.
    #[inline]
    unsafe fn write_at(&mut self, tail: usize, data: &[u8]) {
        let n = data.len();
        let start = tail & self.inner.mask;
        let first = n.min(self.inner.cap - start);
        let second = n - first;
        let base = self.inner.buf.as_ptr();
        // SAFETY: `[tail .. tail + n)` is free and disjoint from `[head .. tail)`,
        // and `&mut self` + `!Sync` guarantees no concurrent producer writes.
        unsafe {
            let dst1 = std::cell::UnsafeCell::raw_get(base.add(start));
            std::ptr::copy_nonoverlapping(data.as_ptr(), dst1, first);
            if second > 0 {
                let dst2 = std::cell::UnsafeCell::raw_get(base);
                std::ptr::copy_nonoverlapping(data.as_ptr().add(first), dst2, second);
            }
        }
        self.inner
            .tail
            .store(tail.wrapping_add(n), Ordering::Release);
    }

    /// Push up to free capacity, dropping any trailing bytes that do not fit.
    /// Returns the number of bytes written.
    pub fn push(&mut self, data: &[u8]) -> usize {
        if data.is_empty() {
            return 0;
        }
        let tail = self.inner.tail.load(Ordering::Acquire);
        let head = self.inner.head.load(Ordering::Acquire);
        let used = tail.wrapping_sub(head);
        let free = self.inner.cap.saturating_sub(used);
        let n = data.len().min(free);
        if n == 0 {
            return 0;
        }
        // SAFETY: `n <= free`, exclusive producer via `&mut self`.
        unsafe { self.write_at(tail, &data[..n]) };
        n
    }

    /// Push `data` atomically only if all bytes fit, otherwise drop the whole
    /// chunk so multi-byte PCM frame alignment is never split.
    pub fn push_exact(&mut self, data: &[u8]) -> bool {
        if data.is_empty() {
            return true;
        }
        let tail = self.inner.tail.load(Ordering::Acquire);
        let head = self.inner.head.load(Ordering::Acquire);
        let used = tail.wrapping_sub(head);
        let free = self.inner.cap.saturating_sub(used);
        if free < data.len() {
            return false;
        }
        // SAFETY: `data.len() <= free`, exclusive producer via `&mut self`.
        unsafe { self.write_at(tail, data) };
        true
    }
}

impl SpscConsumer {
    #[inline]
    pub fn capacity(&self) -> usize {
        self.inner.capacity()
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Pop up to `out.len()` bytes into `out`, returning the number of bytes read.
    pub fn pop(&mut self, out: &mut [u8]) -> usize {
        if out.is_empty() {
            return 0;
        }
        let head = self.inner.head.load(Ordering::Acquire);
        let tail = self.inner.tail.load(Ordering::Acquire);
        let avail = tail.wrapping_sub(head);
        let n = out.len().min(avail);
        if n == 0 {
            return 0;
        }
        let start = head & self.inner.mask;
        let first = n.min(self.inner.cap - start);
        let second = n - first;
        let base = self.inner.buf.as_ptr();
        // SAFETY: `[head .. head + n)` was published by producer's `Release` store
        // to `tail`, and `&mut self` + `!Sync` guarantees exclusive consumer reads.
        unsafe {
            let src1 = std::cell::UnsafeCell::raw_get(base.add(start)).cast_const();
            std::ptr::copy_nonoverlapping(src1, out.as_mut_ptr(), first);
            if second > 0 {
                let src2 = std::cell::UnsafeCell::raw_get(base).cast_const();
                std::ptr::copy_nonoverlapping(src2, out.as_mut_ptr().add(first), second);
            }
        }
        self.inner
            .head
            .store(head.wrapping_add(n), Ordering::Release);
        n
    }

    /// Pop up to `out.len()` bytes into `out`, zero-filling any remaining tail on
    /// underflow. Returns the number of PCM bytes popped from the ring.
    pub fn pop_or_zero(&mut self, out: &mut [u8]) -> usize {
        let read = self.pop(out);
        if read < out.len() {
            out[read..].fill(0);
        }
        read
    }
}

/// Convert CoreAudio buffer slices (interleaved or planar non-interleaved,
/// IEEE float32 or S16LE PCM) into 48 kHz stereo S16LE PCM bytes.
pub fn convert_coreaudio_buffers_to_48k_stereo_s16le(
    buffers: &[&[u8]],
    src_rate: u32,
    src_channels: u8,
    is_float: bool,
    is_non_interleaved: bool,
) -> Vec<u8> {
    if buffers.is_empty() || src_rate == 0 || src_channels == 0 {
        return Vec::new();
    }
    if !is_non_interleaved {
        return convert_mix_samples_to_48k_stereo_s16le(
            buffers[0],
            src_rate,
            src_channels,
            is_float,
        );
    }
    let bps = if is_float { 4 } else { 2 };
    let left = buffers[0];
    let right = if buffers.len() >= 2 { buffers[1] } else { left };
    let frames = left.len().min(right.len()) / bps;
    if frames == 0 {
        return Vec::new();
    }
    let mut interleaved = Vec::with_capacity(frames * 2 * bps);
    for f in 0..frames {
        let off = f * bps;
        interleaved.extend_from_slice(&left[off..off + bps]);
        interleaved.extend_from_slice(&right[off..off + bps]);
    }
    convert_mix_samples_to_48k_stereo_s16le(&interleaved, src_rate, 2, is_float)
}

/// Zero-allocation converter for real-time audio callbacks: writes converted
/// 48 kHz stereo S16LE PCM bytes directly into a pre-allocated `out` slice
/// (clamped to `out.len() / 4` stereo frames) and returns bytes written.
pub fn convert_coreaudio_buffers_to_48k_stereo_s16le_into(
    buffers: &[&[u8]],
    src_rate: u32,
    src_channels: u8,
    is_float: bool,
    is_non_interleaved: bool,
    out: &mut [u8],
) -> usize {
    if buffers.is_empty() || src_rate == 0 || src_channels == 0 || out.len() < 4 {
        return 0;
    }
    let bps = if is_float { 4 } else { 2 };
    let ch = src_channels as usize;
    let frame_bytes = ch * bps;

    let (left, right, src_frames) = if !is_non_interleaved {
        let buf0 = buffers[0];
        let frames = buf0.len() / frame_bytes;
        (buf0, buf0, frames)
    } else {
        let l = buffers[0];
        let r = if buffers.len() >= 2 { buffers[1] } else { l };
        let frames = l.len().min(r.len()) / bps;
        (l, r, frames)
    };
    if src_frames == 0 {
        return 0;
    }

    let out_frames = if src_rate == TARGET_AUDIO_SAMPLE_RATE {
        src_frames
    } else {
        ((src_frames as u64 * TARGET_AUDIO_SAMPLE_RATE as u64) / src_rate as u64).max(1) as usize
    };
    let out_frames = out_frames.min(out.len() / 4);
    if out_frames == 0 {
        return 0;
    }

    let read_sample = |slice: &[u8], off: usize| -> f32 {
        if is_float {
            let v = f32::from_le_bytes(slice[off..off + 4].try_into().unwrap());
            if v.is_finite() {
                v.clamp(-1.0, 1.0)
            } else {
                0.0
            }
        } else {
            let s = i16::from_le_bytes(slice[off..off + 2].try_into().unwrap());
            (s as f32) / 32768.0
        }
    };

    let read_lr = |frame_idx: usize| -> [f32; 2] {
        if !is_non_interleaved {
            let base = frame_idx * frame_bytes;
            let l = read_sample(left, base);
            let r = if ch >= 2 {
                read_sample(left, base + bps)
            } else {
                l
            };
            [l, r]
        } else {
            let off = frame_idx * bps;
            [read_sample(left, off), read_sample(right, off)]
        }
    };

    for i in 0..out_frames {
        let [l, r] = if src_rate == TARGET_AUDIO_SAMPLE_RATE {
            read_lr(i)
        } else {
            let pos = (i as f64) * (src_rate as f64) / (TARGET_AUDIO_SAMPLE_RATE as f64);
            let idx = (pos as usize).min(src_frames - 1);
            let next = (idx + 1).min(src_frames - 1);
            let frac = (pos - idx as f64) as f32;
            let a = read_lr(idx);
            let b = read_lr(next);
            [a[0] + (b[0] - a[0]) * frac, a[1] + (b[1] - a[1]) * frac]
        };
        let l_i16 = (l.clamp(-1.0, 1.0) * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        let r_i16 = (r.clamp(-1.0, 1.0) * 32767.0)
            .round()
            .clamp(-32768.0, 32767.0) as i16;
        let dst = i * 4;
        out[dst..dst + 2].copy_from_slice(&l_i16.to_le_bytes());
        out[dst + 2..dst + 4].copy_from_slice(&r_i16.to_le_bytes());
    }
    out_frames * 4
}

#[cfg(windows)]
mod win_wasapi {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};
    use windows::core::GUID;
    use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, S_FALSE, S_OK};
    use windows::Win32::Media::Audio::{
        eConsole, eRender, IAudioCaptureClient, IAudioClient, IAudioRenderClient,
        IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
        AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, WAVEFORMATEX, WAVEFORMATEXTENSIBLE,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
        COINIT_MULTITHREADED,
    };

    const WAVE_FORMAT_PCM: u16 = 1;
    const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
    const KSDATAFORMAT_SUBTYPE_PCM: GUID = GUID::from_values(
        0x0000_0001,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
    );
    const KSDATAFORMAT_SUBTYPE_IEEE_FLOAT: GUID = GUID::from_values(
        0x0000_0003,
        0x0000,
        0x0010,
        [0x80, 0x00, 0x00, 0xaa, 0x00, 0x38, 0x9b, 0x71],
    );

    struct ComInitGuard {
        should_uninit: bool,
    }

    impl ComInitGuard {
        fn init_mta() -> Result<Self, windows::core::Error> {
            // SAFETY: Initializes COM MTA on the current worker thread.
            let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            if hr == S_OK || hr == S_FALSE {
                Ok(Self {
                    should_uninit: true,
                })
            } else if hr == RPC_E_CHANGED_MODE {
                Ok(Self {
                    should_uninit: false,
                })
            } else {
                Err(windows::core::Error::from(hr))
            }
        }
    }

    impl Drop for ComInitGuard {
        fn drop(&mut self) {
            if self.should_uninit {
                // SAFETY: Matches successful CoInitializeEx on this thread.
                unsafe { CoUninitialize() };
            }
        }
    }

    struct MixFormatGuard(*mut WAVEFORMATEX);

    impl Drop for MixFormatGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: Mix format buffer returned by `IAudioClient::GetMixFormat`
                // is owned via COM task allocator.
                unsafe { CoTaskMemFree(Some(self.0.cast())) };
            }
        }
    }

    #[derive(Clone, Copy)]
    struct MixFormatInfo {
        sample_rate: u32,
        channels: u8,
        is_float: bool,
        frame_bytes: usize,
    }

    unsafe fn parse_mix_format(fmt_ptr: *const WAVEFORMATEX) -> Option<MixFormatInfo> {
        if fmt_ptr.is_null() {
            return None;
        }
        // SAFETY: Caller guarantees `fmt_ptr` points to a valid `WAVEFORMATEX`.
        let fmt = unsafe { fmt_ptr.read_unaligned() };
        let tag = fmt.wFormatTag;
        let channels = fmt.nChannels.min(u8::MAX as u16) as u8;
        let sample_rate = fmt.nSamplesPerSec;
        let bits = fmt.wBitsPerSample;
        if channels == 0 || sample_rate == 0 {
            return None;
        }
        let is_float = if tag == WAVE_FORMAT_IEEE_FLOAT {
            true
        } else if tag == WAVE_FORMAT_PCM {
            false
        } else if tag == WAVE_FORMAT_EXTENSIBLE {
            let ext_ptr = fmt_ptr.cast::<WAVEFORMATEXTENSIBLE>();
            // SAFETY: `wFormatTag == WAVE_FORMAT_EXTENSIBLE` guarantees `WAVEFORMATEXTENSIBLE` layout.
            let sub = unsafe { std::ptr::addr_of!((*ext_ptr).SubFormat).read_unaligned() };
            if sub == KSDATAFORMAT_SUBTYPE_IEEE_FLOAT {
                true
            } else if sub == KSDATAFORMAT_SUBTYPE_PCM {
                false
            } else {
                return None;
            }
        } else {
            return None;
        };
        if (is_float && bits != 32) || (!is_float && bits != 16) {
            return None;
        }
        let frame_bytes = (channels as usize) * ((bits as usize) / 8);
        Some(MixFormatInfo {
            sample_rate,
            channels,
            is_float,
            frame_bytes,
        })
    }

    /// Windows WASAPI shared-mode loopback audio capture thread.
    pub struct WasapiLoopbackCapture {
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl WasapiLoopbackCapture {
        pub fn is_supported() -> bool {
            true
        }

        pub fn start(tx: tokio::sync::mpsc::Sender<ScreenAudioFrame>) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = std::thread::Builder::new()
                .name("tetherly-wasapi-capture".into())
                .spawn(move || {
                    run_loopback_capture(tx, stop_flag);
                })
                .ok();
            Self { stop, handle }
        }

        pub fn stop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    impl Drop for WasapiLoopbackCapture {
        fn drop(&mut self) {
            self.stop();
        }
    }

    const WASAPI_BACKOFF_MIN: Duration = Duration::from_millis(200);
    const WASAPI_BACKOFF_MAX: Duration = Duration::from_secs(2);
    const AUDCLNT_E_NOT_INITIALIZED_CODE: i32 = 0x8889_0001_u32 as i32;
    const AUDCLNT_E_DEVICE_INVALIDATED_CODE: i32 = 0x8889_0004_u32 as i32;
    const AUDCLNT_E_ENDPOINT_CREATE_FAILED_CODE: i32 = 0x8889_000F_u32 as i32;
    const AUDCLNT_E_SERVICE_NOT_RUNNING_CODE: i32 = 0x8889_0010_u32 as i32;
    const AUDCLNT_E_RESOURCES_INVALIDATED_CODE: i32 = 0x8889_0026_u32 as i32;
    const HRESULT_ERROR_NOT_FOUND_CODE: i32 = 0x8007_0490_u32 as i32;

    fn is_recoverable_wasapi_hresult(code: i32) -> bool {
        matches!(
            code,
            AUDCLNT_E_DEVICE_INVALIDATED_CODE
                | AUDCLNT_E_ENDPOINT_CREATE_FAILED_CODE
                | AUDCLNT_E_SERVICE_NOT_RUNNING_CODE
                | AUDCLNT_E_RESOURCES_INVALIDATED_CODE
                | AUDCLNT_E_NOT_INITIALIZED_CODE
                | HRESULT_ERROR_NOT_FOUND_CODE
        )
    }

    fn sleep_backoff_interruptible(stop: &AtomicBool, delay: Duration) -> bool {
        let step = Duration::from_millis(10);
        let mut elapsed = Duration::ZERO;
        while elapsed < delay {
            if stop.load(Ordering::Acquire) {
                return false;
            }
            let slice = (delay - elapsed).min(step);
            std::thread::sleep(slice);
            elapsed += slice;
        }
        !stop.load(Ordering::Acquire)
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum CaptureSessionExit {
        Stopped,
        DeviceInvalidated { made_progress: bool },
    }

    fn run_loopback_recovery_loop<F>(
        tx: &tokio::sync::mpsc::Sender<ScreenAudioFrame>,
        stop: &AtomicBool,
        initial_backoff: Duration,
        max_backoff: Duration,
        mut run_once: F,
    ) where
        F: FnMut(&tokio::sync::mpsc::Sender<ScreenAudioFrame>, &AtomicBool) -> CaptureSessionExit,
    {
        let mut backoff = initial_backoff;
        while !stop.load(Ordering::Acquire) && !tx.is_closed() {
            match run_once(tx, stop) {
                CaptureSessionExit::Stopped => break,
                CaptureSessionExit::DeviceInvalidated { made_progress } => {
                    if made_progress {
                        backoff = initial_backoff;
                    }
                    if !sleep_backoff_interruptible(stop, backoff) {
                        break;
                    }
                    backoff = backoff.saturating_mul(2).min(max_backoff);
                }
            }
        }
    }

    fn run_loopback_capture_once(
        tx: &tokio::sync::mpsc::Sender<ScreenAudioFrame>,
        stop: &AtomicBool,
        seq: &mut u64,
        started: Instant,
    ) -> CaptureSessionExit {
        // SAFETY: COM MTA initialized on caller thread; enumerating default render endpoint.
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(%e, "wasapi loopback: IMMDeviceEnumerator unavailable");
                    return CaptureSessionExit::DeviceInvalidated {
                        made_progress: false,
                    };
                }
            };
        let device = match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) } {
            Ok(d) => d,
            Err(e) => {
                tracing::info!(%e, "wasapi loopback: no default render endpoint; will retry");
                return CaptureSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let audio_client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: Activate(IAudioClient) failed");
                return CaptureSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let mix_ptr = match unsafe { audio_client.GetMixFormat() } {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: GetMixFormat failed");
                return CaptureSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let _mix_guard = MixFormatGuard(mix_ptr);
        let Some(mix) = (unsafe { parse_mix_format(mix_ptr) }) else {
            tracing::warn!("wasapi loopback: unsupported mix format; will retry");
            return CaptureSessionExit::DeviceInvalidated {
                made_progress: false,
            };
        };

        if let Err(e) = unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                1_000_000, // 100 ms buffer in 100ns units
                0,
                mix_ptr,
                None,
            )
        } {
            tracing::warn!(%e, "wasapi loopback: Initialize failed");
            return CaptureSessionExit::DeviceInvalidated {
                made_progress: false,
            };
        }
        let capture_client: IAudioCaptureClient = match unsafe { audio_client.GetService() } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: GetService(IAudioCaptureClient) failed");
                return CaptureSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        if let Err(e) = unsafe { audio_client.Start() } {
            tracing::warn!(%e, "wasapi loopback: Start failed");
            return CaptureSessionExit::DeviceInvalidated {
                made_progress: false,
            };
        }

        let mut resampler = LinearResampler::new();
        let mut pending_pcm: Vec<u8> = Vec::with_capacity(AUDIO_CHUNK_BYTES * 2);
        let mut made_progress = false;

        while !stop.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(10));
            if stop.load(Ordering::Acquire) {
                break;
            }
            loop {
                let packet_frames = match unsafe { capture_client.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(e) => {
                        tracing::info!(
                            %e,
                            code = e.code().0,
                            recoverable = is_recoverable_wasapi_hresult(e.code().0),
                            "wasapi loopback: capture stream interrupted"
                        );
                        let _ = unsafe { audio_client.Stop() };
                        return CaptureSessionExit::DeviceInvalidated { made_progress };
                    }
                };
                if packet_frames == 0 {
                    break;
                }
                let mut data_ptr: *mut u8 = std::ptr::null_mut();
                let mut num_frames: u32 = 0;
                let mut flags: u32 = 0;
                if let Err(e) = unsafe {
                    capture_client.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None)
                } {
                    tracing::info!(%e, code = e.code().0, "wasapi loopback: GetBuffer ended");
                    let _ = unsafe { audio_client.Stop() };
                    return CaptureSessionExit::DeviceInvalidated { made_progress };
                }
                if num_frames > 0 && !data_ptr.is_null() {
                    let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                    if !silent {
                        let byte_len = (num_frames as usize).saturating_mul(mix.frame_bytes);
                        // SAFETY: WASAPI guarantees `data_ptr` is valid for `byte_len` bytes until ReleaseBuffer.
                        let slice = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                        let converted = resampler.convert_mix_samples_to_48k_stereo_s16le(
                            slice,
                            mix.sample_rate,
                            mix.channels,
                            mix.is_float,
                        );
                        pending_pcm.extend_from_slice(&converted);
                    }
                }
                if let Err(e) = unsafe { capture_client.ReleaseBuffer(num_frames) } {
                    tracing::info!(%e, code = e.code().0, "wasapi loopback: ReleaseBuffer ended");
                    let _ = unsafe { audio_client.Stop() };
                    return CaptureSessionExit::DeviceInvalidated { made_progress };
                }

                while pending_pcm.len() >= AUDIO_CHUNK_BYTES {
                    let chunk: Vec<u8> = pending_pcm.drain(..AUDIO_CHUNK_BYTES).collect();
                    let pts_us = started.elapsed().as_micros() as u64;
                    let frame = ScreenAudioFrame {
                        seq: *seq,
                        pts_us,
                        sample_rate: TARGET_AUDIO_SAMPLE_RATE,
                        channels: TARGET_AUDIO_CHANNELS,
                        codec: AUDIO_CODEC_PCM_S16LE,
                        pcm: chunk,
                    };
                    *seq = seq.saturating_add(1);
                    made_progress = true;
                    if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                        tx.try_send(frame)
                    {
                        let _ = unsafe { audio_client.Stop() };
                        return CaptureSessionExit::Stopped;
                    }
                }
            }
        }
        let _ = unsafe { audio_client.Stop() };
        CaptureSessionExit::Stopped
    }

    fn run_loopback_capture(
        tx: tokio::sync::mpsc::Sender<ScreenAudioFrame>,
        stop: Arc<AtomicBool>,
    ) {
        let _com = match ComInitGuard::init_mta() {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: CoInitializeEx failed; audio capture disabled");
                return;
            }
        };
        let started = Instant::now();
        let mut seq: u64 = 1;
        run_loopback_recovery_loop(
            &tx,
            &stop,
            WASAPI_BACKOFF_MIN,
            WASAPI_BACKOFF_MAX,
            |tx, stop| run_loopback_capture_once(tx, stop, &mut seq, started),
        );
    }

    /// Windows WASAPI shared-mode audio render player on a dedicated OS thread.
    pub struct WasapiAudioPlayer {
        tx: Option<mpsc::SyncSender<ScreenAudioFrame>>,
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl WasapiAudioPlayer {
        pub fn is_supported() -> bool {
            true
        }

        pub fn start() -> Self {
            let (tx, rx) = mpsc::sync_channel::<ScreenAudioFrame>(32);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = std::thread::Builder::new()
                .name("tetherly-wasapi-player".into())
                .spawn(move || {
                    run_audio_player(rx, stop_flag);
                })
                .ok();
            Self {
                tx: Some(tx),
                stop,
                handle,
            }
        }

        #[cfg(test)]
        fn start_with_runner<F>(runner: F) -> Self
        where
            F: FnOnce(mpsc::Receiver<ScreenAudioFrame>, Arc<AtomicBool>) + Send + 'static,
        {
            let (tx, rx) = mpsc::sync_channel::<ScreenAudioFrame>(32);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = std::thread::Builder::new()
                .name("tetherly-wasapi-player-test".into())
                .spawn(move || runner(rx, stop_flag))
                .ok();
            Self {
                tx: Some(tx),
                stop,
                handle,
            }
        }

        pub fn push(&self, frame: ScreenAudioFrame) {
            if self.stop.load(Ordering::Relaxed) {
                return;
            }
            if let Some(tx) = &self.tx {
                let _ = tx.try_send(frame);
            }
        }
    }

    impl Drop for WasapiAudioPlayer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            self.tx.take();
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn drain_only(rx: mpsc::Receiver<ScreenAudioFrame>, stop: &AtomicBool) {
        while !stop.load(Ordering::Acquire) {
            if rx.recv().is_err() {
                break;
            }
        }
    }

    enum RenderWrite {
        Wrote(usize),
        BufferFull,
        DeviceInvalidated,
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum RenderSessionExit {
        Stopped,
        DeviceInvalidated { made_progress: bool },
    }

    fn sleep_player_backoff_interruptible(
        rx: &mpsc::Receiver<ScreenAudioFrame>,
        stop: &AtomicBool,
        delay: Duration,
    ) -> bool {
        let step = Duration::from_millis(10);
        let mut elapsed = Duration::ZERO;
        while elapsed < delay {
            if stop.load(Ordering::Acquire) {
                return false;
            }
            loop {
                match rx.try_recv() {
                    Ok(_) => {}
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => return false,
                }
            }
            let slice = (delay - elapsed).min(step);
            std::thread::sleep(slice);
            elapsed += slice;
        }
        !stop.load(Ordering::Acquire)
    }

    fn run_player_recovery_loop<F>(
        rx: &mpsc::Receiver<ScreenAudioFrame>,
        stop: &AtomicBool,
        initial_backoff: Duration,
        max_backoff: Duration,
        mut run_once: F,
    ) where
        F: FnMut(&mpsc::Receiver<ScreenAudioFrame>, &AtomicBool) -> RenderSessionExit,
    {
        let mut backoff = initial_backoff;
        while !stop.load(Ordering::Acquire) {
            match run_once(rx, stop) {
                RenderSessionExit::Stopped => break,
                RenderSessionExit::DeviceInvalidated { made_progress } => {
                    if made_progress {
                        backoff = initial_backoff;
                    }
                    if !sleep_player_backoff_interruptible(rx, stop, backoff) {
                        break;
                    }
                    backoff = backoff.saturating_mul(2).min(max_backoff);
                }
            }
        }
    }

    fn drive_audio_player_loop<F>(
        rx: &mpsc::Receiver<ScreenAudioFrame>,
        stop: &AtomicBool,
        mix: MixFormatInfo,
        mut write_chunk: F,
    ) -> RenderSessionExit
    where
        F: FnMut(&[u8], usize) -> RenderWrite,
    {
        let mut resampler = LinearResampler::new();
        let mut made_progress = false;
        'play_loop: while !stop.load(Ordering::Acquire) {
            let Ok(frame) = rx.recv() else {
                return RenderSessionExit::Stopped;
            };
            if stop.load(Ordering::Acquire) {
                return RenderSessionExit::Stopped;
            }
            let rendered = resampler.convert_s16le_to_render_format(
                &frame.pcm,
                frame.sample_rate,
                frame.channels,
                mix.sample_rate,
                mix.channels,
                mix.is_float,
            );
            let total_frames = rendered.len() / mix.frame_bytes;
            if total_frames == 0 {
                continue;
            }
            let mut offset_frames = 0usize;
            let mut retries = 0u8;
            while offset_frames < total_frames {
                if stop.load(Ordering::Acquire) {
                    return RenderSessionExit::Stopped;
                }
                let src_off = offset_frames * mix.frame_bytes;
                let remaining = total_frames - offset_frames;
                match write_chunk(&rendered[src_off..], remaining) {
                    RenderWrite::Wrote(written) => {
                        retries = 0;
                        offset_frames += written;
                        if written > 0 {
                            made_progress = true;
                        }
                    }
                    RenderWrite::BufferFull => {
                        retries = retries.saturating_add(1);
                        if retries >= 8 || stop.load(Ordering::Acquire) {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(5));
                        if stop.load(Ordering::Acquire) {
                            break 'play_loop;
                        }
                    }
                    RenderWrite::DeviceInvalidated => {
                        return RenderSessionExit::DeviceInvalidated { made_progress };
                    }
                }
            }
        }
        RenderSessionExit::Stopped
    }

    fn run_audio_player_once(
        rx: &mpsc::Receiver<ScreenAudioFrame>,
        stop: &AtomicBool,
    ) -> RenderSessionExit {
        if stop.load(Ordering::Acquire) {
            return RenderSessionExit::Stopped;
        }
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(%e, "wasapi player: IMMDeviceEnumerator unavailable");
                    return RenderSessionExit::DeviceInvalidated {
                        made_progress: false,
                    };
                }
            };
        let device = match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) } {
            Ok(d) => d,
            Err(e) => {
                tracing::info!(%e, "wasapi player: no default render endpoint; will retry");
                return RenderSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let audio_client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: Activate(IAudioClient) failed");
                return RenderSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let mix_ptr = match unsafe { audio_client.GetMixFormat() } {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: GetMixFormat failed");
                return RenderSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let _mix_guard = MixFormatGuard(mix_ptr);
        let Some(mix) = (unsafe { parse_mix_format(mix_ptr) }) else {
            tracing::warn!("wasapi player: unsupported mix format; will retry");
            return RenderSessionExit::DeviceInvalidated {
                made_progress: false,
            };
        };

        if let Err(e) = unsafe {
            audio_client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                0,
                1_600_000, // 160 ms buffer absorbs wireless/TCP arrival bursts
                0,
                mix_ptr,
                None,
            )
        } {
            tracing::warn!(%e, "wasapi player: Initialize failed");
            return RenderSessionExit::DeviceInvalidated {
                made_progress: false,
            };
        }
        let buffer_frames = match unsafe { audio_client.GetBufferSize() } {
            Ok(n) => n,
            Err(_) => {
                return RenderSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        let render_client: IAudioRenderClient = match unsafe { audio_client.GetService() } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: GetService(IAudioRenderClient) failed");
                return RenderSessionExit::DeviceInvalidated {
                    made_progress: false,
                };
            }
        };
        if let Err(e) = unsafe { audio_client.Start() } {
            tracing::warn!(%e, "wasapi player: Start failed");
            return RenderSessionExit::DeviceInvalidated {
                made_progress: false,
            };
        }
        tracing::info!(
            rate = mix.sample_rate,
            channels = mix.channels,
            is_float = mix.is_float,
            buffer_frames,
            "wasapi player started"
        );

        let exit = drive_audio_player_loop(rx, stop, mix, |src, remaining| {
            let padding = match unsafe { audio_client.GetCurrentPadding() } {
                Ok(p) => p,
                Err(e) => {
                    tracing::info!(
                        %e,
                        code = e.code().0,
                        recoverable = is_recoverable_wasapi_hresult(e.code().0),
                        "wasapi player: GetCurrentPadding interrupted"
                    );
                    return RenderWrite::DeviceInvalidated;
                }
            };
            let avail = buffer_frames.saturating_sub(padding) as usize;
            let write_frames = remaining.min(avail);
            if write_frames == 0 {
                return RenderWrite::BufferFull;
            }
            let write_bytes = write_frames * mix.frame_bytes;
            match unsafe { render_client.GetBuffer(write_frames as u32) } {
                Ok(dst_ptr) => {
                    if !dst_ptr.is_null() {
                        // SAFETY: `GetBuffer(write_frames)` returns writable buffer of `write_bytes`.
                        unsafe {
                            std::ptr::copy_nonoverlapping(src.as_ptr(), dst_ptr, write_bytes);
                        }
                    }
                    if let Err(e) = unsafe { render_client.ReleaseBuffer(write_frames as u32, 0) } {
                        tracing::info!(
                            %e,
                            code = e.code().0,
                            recoverable = is_recoverable_wasapi_hresult(e.code().0),
                            "wasapi player: ReleaseBuffer interrupted"
                        );
                        return RenderWrite::DeviceInvalidated;
                    }
                    RenderWrite::Wrote(write_frames)
                }
                Err(_) => RenderWrite::DeviceInvalidated,
            }
        });
        let _ = unsafe { audio_client.Stop() };
        exit
    }

    fn run_audio_player(rx: mpsc::Receiver<ScreenAudioFrame>, stop: Arc<AtomicBool>) {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let _com = match ComInitGuard::init_mta() {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: CoInitializeEx failed; audio playback disabled");
                drain_only(rx, &stop);
                return;
            }
        };
        run_player_recovery_loop(
            &rx,
            &stop,
            WASAPI_BACKOFF_MIN,
            WASAPI_BACKOFF_MAX,
            run_audio_player_once,
        );
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn wasapi_player_drop_exits_quickly_when_buffer_is_full_with_queued_frames() {
            let attempts = Arc::new(AtomicUsize::new(0));
            let attempts_worker = Arc::clone(&attempts);
            let (entered_tx, entered_rx) = std::sync::mpsc::channel();
            let mix = MixFormatInfo {
                sample_rate: 48_000,
                channels: 2,
                is_float: false,
                frame_bytes: 4,
            };

            let player = WasapiAudioPlayer::start_with_runner(move |rx, stop| {
                let mut signalled = false;
                let _ = drive_audio_player_loop(&rx, &stop, mix, |_src, _remaining| {
                    attempts_worker.fetch_add(1, Ordering::Relaxed);
                    if !signalled {
                        signalled = true;
                        let _ = entered_tx.send(());
                    }
                    RenderWrite::BufferFull
                });
            });

            // Fill all 32 sync_channel slots (without stop flag, draining 32 x 40ms = 1.28s).
            for seq in 1..=32u64 {
                player.push(ScreenAudioFrame {
                    seq,
                    pts_us: seq * 20_000,
                    sample_rate: TARGET_AUDIO_SAMPLE_RATE,
                    channels: TARGET_AUDIO_CHANNELS,
                    codec: AUDIO_CODEC_PCM_S16LE,
                    pcm: vec![0u8; AUDIO_CHUNK_BYTES],
                });
            }
            entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

            let started = Instant::now();
            drop(player);
            let elapsed = started.elapsed();

            assert!(
                elapsed < Duration::from_millis(100),
                "WasapiAudioPlayer::drop took {elapsed:?} instead of exiting promptly on stop"
            );
            assert!(
                attempts.load(Ordering::Relaxed) <= 8,
                "drop must stop after at most the in-flight frame instead of draining all 32 queued frames"
            );
        }

        #[test]
        fn wasapi_device_invalidated_recovery_reinitializes_capture_and_render_and_aborts_fast() {
            assert!(is_recoverable_wasapi_hresult(
                AUDCLNT_E_DEVICE_INVALIDATED_CODE
            ));

            // 1. Capture worker recovers across DeviceInvalidated failures with backoff and delivers frames.
            let (tx, mut rx) = tokio::sync::mpsc::channel::<ScreenAudioFrame>(4);
            let stop = Arc::new(AtomicBool::new(false));
            let stop_c = Arc::clone(&stop);
            let capture_attempts = Arc::new(AtomicUsize::new(0));
            let capture_attempts_c = Arc::clone(&capture_attempts);
            let t = std::thread::spawn(move || {
                run_loopback_recovery_loop(
                    &tx,
                    &stop_c,
                    Duration::from_millis(15),
                    Duration::from_millis(60),
                    move |tx, stop| {
                        let n = capture_attempts_c.fetch_add(1, Ordering::SeqCst) + 1;
                        if n <= 2 {
                            return CaptureSessionExit::DeviceInvalidated {
                                made_progress: false,
                            };
                        }
                        let _ = tx.try_send(ScreenAudioFrame {
                            seq: n as u64,
                            pts_us: 1000,
                            sample_rate: TARGET_AUDIO_SAMPLE_RATE,
                            channels: TARGET_AUDIO_CHANNELS,
                            codec: AUDIO_CODEC_PCM_S16LE,
                            pcm: vec![0u8; AUDIO_CHUNK_BYTES],
                        });
                        stop.store(true, Ordering::Release);
                        CaptureSessionExit::Stopped
                    },
                );
            });
            let frame = rx
                .blocking_recv()
                .expect("recovered capture must deliver frame");
            assert_eq!(frame.seq, 3);
            t.join().unwrap();
            assert_eq!(capture_attempts.load(Ordering::SeqCst), 3);

            // 2. Render worker recovers after DeviceInvalidated and renders queued audio on reinit.
            let (r_tx, r_rx) = mpsc::sync_channel::<ScreenAudioFrame>(8);
            let r_stop = Arc::new(AtomicBool::new(false));
            let r_stop_w = Arc::clone(&r_stop);
            let render_attempts = Arc::new(AtomicUsize::new(0));
            let render_attempts_w = Arc::clone(&render_attempts);
            let rendered_frames = Arc::new(AtomicUsize::new(0));
            let rendered_frames_w = Arc::clone(&rendered_frames);
            let (done_tx, done_rx) = mpsc::channel();
            let mix = MixFormatInfo {
                sample_rate: 48_000,
                channels: 2,
                is_float: false,
                frame_bytes: 4,
            };
            let rt = std::thread::spawn(move || {
                run_player_recovery_loop(
                    &r_rx,
                    &r_stop_w,
                    Duration::from_millis(15),
                    Duration::from_millis(60),
                    move |rx, stop| {
                        let attempt = render_attempts_w.fetch_add(1, Ordering::SeqCst) + 1;
                        if attempt == 1 {
                            return RenderSessionExit::DeviceInvalidated {
                                made_progress: false,
                            };
                        }
                        drive_audio_player_loop(rx, stop, mix, |_src, remaining| {
                            rendered_frames_w.fetch_add(remaining, Ordering::SeqCst);
                            let _ = done_tx.send(());
                            RenderWrite::Wrote(remaining)
                        })
                    },
                );
            });
            // Send after first backoff tick so recovery sees queued playback frame.
            std::thread::sleep(Duration::from_millis(30));
            r_tx.send(ScreenAudioFrame {
                seq: 1,
                pts_us: 20_000,
                sample_rate: TARGET_AUDIO_SAMPLE_RATE,
                channels: TARGET_AUDIO_CHANNELS,
                codec: AUDIO_CODEC_PCM_S16LE,
                pcm: vec![1u8; AUDIO_CHUNK_BYTES],
            })
            .unwrap();
            done_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            r_stop.store(true, Ordering::Release);
            drop(r_tx);
            rt.join().unwrap();
            assert!(render_attempts.load(Ordering::SeqCst) >= 2);
            assert!(rendered_frames.load(Ordering::SeqCst) > 0);

            // 3. Fast abort when stopped mid-backoff (2s backoff aborts promptly on stop).
            let stop_fast = Arc::new(AtomicBool::new(false));
            let stop_fast_w = Arc::clone(&stop_fast);
            let (ready_tx, ready_rx) = mpsc::channel();
            let j = std::thread::spawn(move || {
                let _ = ready_tx.send(());
                sleep_backoff_interruptible(&stop_fast_w, Duration::from_secs(2));
            });
            ready_rx.recv().unwrap();
            std::thread::sleep(Duration::from_millis(15));
            let stop_signaled_at = Instant::now();
            stop_fast.store(true, Ordering::Release);
            j.join().unwrap();
            assert!(
                stop_signaled_at.elapsed() < Duration::from_millis(500),
                "backoff sleep must abort promptly on stop"
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod mac_audio {
    use super::*;
    use std::ffi::{c_char, c_void};
    use std::ptr::{addr_of, addr_of_mut, null, null_mut};
    use std::time::{Duration, Instant};

    const K_AUDIO_FORMAT_LINEAR_PCM: u32 = u32::from_be_bytes(*b"lpcm");
    const K_AUDIO_FORMAT_FLAG_IS_FLOAT: u32 = 1 << 0;
    const K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER: u32 = 1 << 2;
    const K_AUDIO_FORMAT_FLAG_IS_PACKED: u32 = 1 << 3;
    const K_AUDIO_FORMAT_FLAG_IS_NON_INTERLEAVED: u32 = 1 << 5;

    const K_AUDIO_OBJECT_SYSTEM_OBJECT: u32 = 1;
    const K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL: u32 = u32::from_be_bytes(*b"glob");
    const K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN: u32 = 0;
    const K_AUDIO_HARDWARE_PROPERTY_TRANSLATE_PID_TO_PROCESS_OBJECT: u32 =
        u32::from_be_bytes(*b"id2p");
    const K_AUDIO_TAP_PROPERTY_UID: u32 = u32::from_be_bytes(*b"tuid");
    const K_AUDIO_TAP_PROPERTY_FORMAT: u32 = u32::from_be_bytes(*b"tfmt");

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const RTLD_DEFAULT: *mut c_void = (-2isize) as *mut c_void;

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct AudioStreamBasicDescription {
        m_sample_rate: f64,
        m_format_id: u32,
        m_format_flags: u32,
        m_bytes_per_packet: u32,
        m_frames_per_packet: u32,
        m_bytes_per_frame: u32,
        m_channels_per_frame: u32,
        m_bits_per_channel: u32,
        m_reserved: u32,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct AudioQueueBuffer {
        m_audio_data_bytes_capacity: u32,
        m_audio_data: *mut c_void,
        m_audio_data_byte_size: u32,
        m_user_data: *mut c_void,
        m_packet_description_capacity: u32,
        m_packet_descriptions: *const c_void,
        m_packet_description_count: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct AudioObjectPropertyAddress {
        m_selector: u32,
        m_scope: u32,
        m_element: u32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    #[allow(dead_code)]
    struct CaAudioBuffer {
        m_number_channels: u32,
        m_data_byte_size: u32,
        m_data: *mut c_void,
    }

    #[repr(C)]
    struct CaAudioBufferList {
        m_number_buffers: u32,
        m_buffers: [CaAudioBuffer; 1],
    }

    type AudioQueueRef = *mut c_void;
    type AudioQueueBufferRef = *mut AudioQueueBuffer;
    type AudioQueueOutputCallback =
        unsafe extern "C" fn(*mut c_void, AudioQueueRef, AudioQueueBufferRef);
    type AudioDeviceIOProc = unsafe extern "C" fn(
        u32,
        *const c_void,
        *const CaAudioBufferList,
        *const c_void,
        *mut CaAudioBufferList,
        *const c_void,
        *mut c_void,
    ) -> i32;
    type CreateProcessTapFn = unsafe extern "C" fn(*mut objc2::runtime::AnyObject, *mut u32) -> i32;
    type DestroyProcessTapFn = unsafe extern "C" fn(u32) -> i32;

    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }

    #[link(name = "AudioToolbox", kind = "framework")]
    extern "C" {
        fn AudioQueueNewOutput(
            in_format: *const AudioStreamBasicDescription,
            in_callback_proc: AudioQueueOutputCallback,
            in_user_data: *mut c_void,
            in_callback_run_loop: *const c_void,
            in_callback_run_loop_mode: *const c_void,
            in_flags: u32,
            out_aq: *mut AudioQueueRef,
        ) -> i32;
        fn AudioQueueAllocateBuffer(
            in_aq: AudioQueueRef,
            in_buffer_byte_size: u32,
            out_buffer: *mut AudioQueueBufferRef,
        ) -> i32;
        fn AudioQueueEnqueueBuffer(
            in_aq: AudioQueueRef,
            in_buffer: AudioQueueBufferRef,
            in_num_packet_descs: u32,
            in_packet_descs: *const c_void,
        ) -> i32;
        fn AudioQueueStart(in_aq: AudioQueueRef, in_start_time: *const c_void) -> i32;
        fn AudioQueueStop(in_aq: AudioQueueRef, in_immediate: u8) -> i32;
        fn AudioQueueDispose(in_aq: AudioQueueRef, in_immediate: u8) -> i32;
    }

    #[link(name = "CoreAudio", kind = "framework")]
    extern "C" {
        fn AudioObjectGetPropertyData(
            in_object_id: u32,
            in_address: *const AudioObjectPropertyAddress,
            in_qualifier_data_size: u32,
            in_qualifier_data: *const c_void,
            io_data_size: *mut u32,
            out_data: *mut c_void,
        ) -> i32;
        fn AudioHardwareCreateAggregateDevice(
            in_description: *const c_void,
            out_device_id: *mut u32,
        ) -> i32;
        fn AudioHardwareDestroyAggregateDevice(in_device_id: u32) -> i32;
        fn AudioDeviceCreateIOProcID(
            in_device: u32,
            in_proc: AudioDeviceIOProc,
            in_client_data: *mut c_void,
            out_io_proc_id: *mut *mut c_void,
        ) -> i32;
        fn AudioDeviceDestroyIOProcID(in_device: u32, in_io_proc_id: *mut c_void) -> i32;
        fn AudioDeviceStart(in_device: u32, in_proc_id: *mut c_void) -> i32;
        fn AudioDeviceStop(in_device: u32, in_proc_id: *mut c_void) -> i32;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: u8;
        static kCFTypeDictionaryValueCallBacks: u8;
        static kCFTypeArrayCallBacks: u8;
        static kCFBooleanTrue: *const c_void;
        static kCFBooleanFalse: *const c_void;

        fn CFRelease(cf: *const c_void);
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const c_char,
            encoding: u32,
        ) -> *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            num_values: isize,
            call_backs: *const c_void,
        ) -> *const c_void;
    }

    struct CfGuard(*const c_void);
    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn resolve_tap_fns() -> Option<(CreateProcessTapFn, DestroyProcessTapFn)> {
        let create_sym = unsafe { dlsym(RTLD_DEFAULT, c"AudioHardwareCreateProcessTap".as_ptr()) };
        let destroy_sym =
            unsafe { dlsym(RTLD_DEFAULT, c"AudioHardwareDestroyProcessTap".as_ptr()) };
        if create_sym.is_null() || destroy_sym.is_null() {
            return None;
        }
        objc2::runtime::AnyClass::get(c"CATapDescription")?;
        let create_fn: CreateProcessTapFn =
            unsafe { std::mem::transmute::<*mut c_void, CreateProcessTapFn>(create_sym) };
        let destroy_fn: DestroyProcessTapFn =
            unsafe { std::mem::transmute::<*mut c_void, DestroyProcessTapFn>(destroy_sym) };
        Some((create_fn, destroy_fn))
    }

    /// macOS CoreAudio Process Tap (macOS 14.2+) system audio loopback capture.
    pub struct DesktopAudioCapture {
        stop: Arc<AtomicBool>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl DesktopAudioCapture {
        pub fn is_supported() -> bool {
            resolve_tap_fns().is_some()
        }

        pub fn start(tx: tokio::sync::mpsc::Sender<ScreenAudioFrame>) -> Self {
            let stop = Arc::new(AtomicBool::new(false));
            let stop_flag = Arc::clone(&stop);
            let handle = std::thread::Builder::new()
                .name("tetherly-coreaudio-capture".into())
                .spawn(move || {
                    run_coreaudio_capture(tx, stop_flag);
                })
                .ok();
            Self { stop, handle }
        }

        pub fn stop(&mut self) {
            self.stop.store(true, Ordering::Release);
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    impl Drop for DesktopAudioCapture {
        fn drop(&mut self) {
            self.stop();
        }
    }

    struct TapIoState {
        sample_rate: u32,
        channels: u8,
        is_float: bool,
        is_non_interleaved: bool,
        started: Instant,
        resampler: LinearResampler,
        scratch_pcm: Box<[u8]>,
        ring_tx: SpscProducer,
        stop: Arc<AtomicBool>,
        telemetry: Arc<AudioCallbackTelemetry>,
    }

    unsafe extern "C" fn tap_io_proc(
        _in_device: u32,
        _in_now: *const c_void,
        in_input_data: *const CaAudioBufferList,
        _in_input_time: *const c_void,
        _out_output_data: *mut CaAudioBufferList,
        _in_output_time: *const c_void,
        in_client_data: *mut c_void,
    ) -> i32 {
        if in_input_data.is_null() || in_client_data.is_null() {
            return 0;
        }
        let state = unsafe { &mut *(in_client_data as *mut TapIoState) };
        if state.stop.load(Ordering::Relaxed) {
            return 0;
        }
        let num_buffers = unsafe { (*in_input_data).m_number_buffers as usize };
        if num_buffers == 0 {
            return 0;
        }
        let telemetry_enabled = state.telemetry.is_enabled();
        let cb_start = telemetry_enabled.then(Instant::now);
        const MAX_IO_BUFFERS: usize = 8;
        let base_ptr = unsafe { addr_of!((*in_input_data).m_buffers).cast::<CaAudioBuffer>() };
        let mut slices: [&[u8]; MAX_IO_BUFFERS] = [&[]; MAX_IO_BUFFERS];
        let mut slice_count = 0usize;
        for i in 0..num_buffers.min(MAX_IO_BUFFERS) {
            let buf = unsafe { *base_ptr.add(i) };
            if !buf.m_data.is_null() && buf.m_data_byte_size > 0 {
                slices[slice_count] = unsafe {
                    std::slice::from_raw_parts(
                        buf.m_data.cast::<u8>(),
                        buf.m_data_byte_size as usize,
                    )
                };
                slice_count += 1;
            }
        }
        if slice_count == 0 {
            if let Some(cb_start) = cb_start {
                let since_start_us = cb_start
                    .saturating_duration_since(state.started)
                    .as_micros() as u64;
                let duration_us = cb_start.elapsed().as_micros() as u64;
                state.telemetry.record_callback(
                    since_start_us,
                    duration_us,
                    0,
                    state.ring_tx.len() as u64,
                );
            }
            return 0;
        }
        let written = state
            .resampler
            .convert_coreaudio_buffers_to_48k_stereo_s16le_into(
                &slices[..slice_count],
                state.sample_rate,
                state.channels,
                state.is_float,
                state.is_non_interleaved,
                &mut state.scratch_pcm,
            );
        if written > 0 && !state.ring_tx.push_exact(&state.scratch_pcm[..written]) {
            state.telemetry.record_channel_full_drop();
        }
        if let Some(cb_start) = cb_start {
            let since_start_us = cb_start
                .saturating_duration_since(state.started)
                .as_micros() as u64;
            let duration_us = cb_start.elapsed().as_micros() as u64;
            state.telemetry.record_callback(
                since_start_us,
                duration_us,
                0,
                state.ring_tx.len() as u64,
            );
        }
        0
    }

    fn run_coreaudio_capture(
        tx: tokio::sync::mpsc::Sender<ScreenAudioFrame>,
        stop: Arc<AtomicBool>,
    ) {
        let Some((create_tap, destroy_tap)) = resolve_tap_fns() else {
            return;
        };
        use objc2::rc::Retained;
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2::{msg_send, sel};

        // Translate our PID to a CoreAudio process object so we exclude self playback when registered.
        let self_pid = std::process::id() as i32;
        let mut self_proc_obj: u32 = 0;
        let pid_addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_HARDWARE_PROPERTY_TRANSLATE_PID_TO_PROCESS_OBJECT,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut proc_size = std::mem::size_of::<u32>() as u32;
        let pid_status = unsafe {
            AudioObjectGetPropertyData(
                K_AUDIO_OBJECT_SYSTEM_OBJECT,
                &pid_addr,
                std::mem::size_of::<i32>() as u32,
                addr_of!(self_pid).cast(),
                &mut proc_size,
                addr_of_mut!(self_proc_obj).cast(),
            )
        };

        let Some(arr_cls) = AnyClass::get(c"NSArray") else {
            return;
        };
        let exclude_arr: Option<Retained<AnyObject>> = if pid_status == 0 && self_proc_obj != 0 {
            if let Some(num_cls) = AnyClass::get(c"NSNumber") {
                let num: Option<Retained<AnyObject>> =
                    unsafe { msg_send![num_cls, numberWithUnsignedInt: self_proc_obj] };
                if let Some(num_obj) = num {
                    unsafe { msg_send![arr_cls, arrayWithObject: &*num_obj] }
                } else {
                    unsafe { msg_send![arr_cls, array] }
                }
            } else {
                unsafe { msg_send![arr_cls, array] }
            }
        } else {
            unsafe { msg_send![arr_cls, array] }
        };
        let Some(exclude_arr) = exclude_arr else {
            return;
        };

        let Some(tap_cls) = AnyClass::get(c"CATapDescription") else {
            return;
        };
        let raw_alloc: *mut AnyObject = unsafe { msg_send![tap_cls, alloc] };
        if raw_alloc.is_null() {
            return;
        }
        let raw_tap_desc: *mut AnyObject =
            unsafe { msg_send![raw_alloc, initStereoGlobalTapButExcludeProcesses: &*exclude_arr] };
        let Some(tap_desc) = (unsafe { Retained::from_raw(raw_tap_desc) }) else {
            return;
        };
        let _: () = unsafe { msg_send![&*tap_desc, setMuteBehavior: 0isize] };
        let has_set_private: bool =
            unsafe { msg_send![&*tap_desc, respondsToSelector: sel!(setPrivate:)] };
        if has_set_private {
            let _: () = unsafe { msg_send![&*tap_desc, setPrivate: true] };
        }

        let mut tap_id: u32 = 0;
        let status = unsafe { create_tap(Retained::as_ptr(&tap_desc).cast_mut(), &mut tap_id) };
        if status != 0 || tap_id == 0 {
            tracing::info!(
                status,
                "coreaudio process tap creation failed (check System Audio Recording permission)"
            );
            return;
        }

        // Fetch tap UID string.
        let uid_addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_TAP_PROPERTY_UID,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut uid_cf: *const c_void = null();
        let mut uid_size = std::mem::size_of::<*const c_void>() as u32;
        let uid_status = unsafe {
            AudioObjectGetPropertyData(
                tap_id,
                &uid_addr,
                0,
                null(),
                &mut uid_size,
                addr_of_mut!(uid_cf).cast(),
            )
        };
        let _uid_guard = CfGuard(uid_cf);
        if uid_status != 0 || uid_cf.is_null() {
            tracing::warn!(uid_status, "coreaudio tap: failed to query tap UID");
            let _ = unsafe { destroy_tap(tap_id) };
            return;
        }

        // Fetch tap stream ASBD format.
        let mut asbd = AudioStreamBasicDescription {
            m_sample_rate: 48_000.0,
            m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
            m_format_flags: K_AUDIO_FORMAT_FLAG_IS_FLOAT | K_AUDIO_FORMAT_FLAG_IS_PACKED,
            m_bytes_per_packet: 8,
            m_frames_per_packet: 1,
            m_bytes_per_frame: 8,
            m_channels_per_frame: 2,
            m_bits_per_channel: 32,
            m_reserved: 0,
        };
        let fmt_addr = AudioObjectPropertyAddress {
            m_selector: K_AUDIO_TAP_PROPERTY_FORMAT,
            m_scope: K_AUDIO_OBJECT_PROPERTY_SCOPE_GLOBAL,
            m_element: K_AUDIO_OBJECT_PROPERTY_ELEMENT_MAIN,
        };
        let mut fmt_size = std::mem::size_of::<AudioStreamBasicDescription>() as u32;
        let fmt_status = unsafe {
            AudioObjectGetPropertyData(
                tap_id,
                &fmt_addr,
                0,
                null(),
                &mut fmt_size,
                addr_of_mut!(asbd).cast(),
            )
        };
        if fmt_status != 0 || asbd.m_sample_rate <= 0.0 || asbd.m_channels_per_frame == 0 {
            tracing::warn!(fmt_status, "coreaudio tap: failed to query tap format");
            let _ = unsafe { destroy_tap(tap_id) };
            return;
        }
        let is_float = (asbd.m_format_flags & K_AUDIO_FORMAT_FLAG_IS_FLOAT) != 0;
        let is_non_interleaved =
            (asbd.m_format_flags & K_AUDIO_FORMAT_FLAG_IS_NON_INTERLEAVED) != 0;

        // Build private aggregate device CFDictionary wrapping the tap.
        let mk_str = |s: &std::ffi::CStr| -> CfGuard {
            CfGuard(unsafe {
                CFStringCreateWithCString(null(), s.as_ptr(), K_CF_STRING_ENCODING_UTF8)
            })
        };
        let k_sub_uid = mk_str(c"uid");
        let k_sub_drift = mk_str(c"drift");
        let sub_keys = [k_sub_uid.0, k_sub_drift.0];
        let sub_vals = [uid_cf, unsafe { kCFBooleanTrue }];
        let sub_dict = CfGuard(unsafe {
            CFDictionaryCreate(
                null(),
                sub_keys.as_ptr(),
                sub_vals.as_ptr(),
                2,
                addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
                addr_of!(kCFTypeDictionaryValueCallBacks).cast(),
            )
        });
        let tap_list_vals = [sub_dict.0];
        let tap_list = CfGuard(unsafe {
            CFArrayCreate(
                null(),
                tap_list_vals.as_ptr(),
                1,
                addr_of!(kCFTypeArrayCallBacks).cast(),
            )
        });
        let agg_uid_cstr = std::ffi::CString::new(format!(
            "com.tetherly.tap.{}.{}",
            std::process::id(),
            tap_id
        ))
        .unwrap_or_else(|_| std::ffi::CString::new("com.tetherly.tap").unwrap());
        let k_name = mk_str(c"name");
        let v_name = mk_str(c"TetherlyTapAggregate");
        let k_uid = mk_str(c"uid");
        let v_uid = mk_str(&agg_uid_cstr);
        let k_priv = mk_str(c"private");
        let k_stacked = mk_str(c"stacked");
        let k_autostart = mk_str(c"tapautostart");
        let k_taplist = mk_str(c"taplist");

        let agg_keys = [
            k_name.0,
            k_uid.0,
            k_priv.0,
            k_stacked.0,
            k_autostart.0,
            k_taplist.0,
        ];
        let agg_vals = unsafe {
            [
                v_name.0,
                v_uid.0,
                kCFBooleanTrue,
                kCFBooleanFalse,
                kCFBooleanTrue,
                tap_list.0,
            ]
        };
        let agg_dict = CfGuard(unsafe {
            CFDictionaryCreate(
                null(),
                agg_keys.as_ptr(),
                agg_vals.as_ptr(),
                6,
                addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
                addr_of!(kCFTypeDictionaryValueCallBacks).cast(),
            )
        });

        let mut agg_id: u32 = 0;
        let agg_status = unsafe { AudioHardwareCreateAggregateDevice(agg_dict.0, &mut agg_id) };
        if agg_status != 0 || agg_id == 0 {
            tracing::warn!(
                agg_status,
                "coreaudio tap: AudioHardwareCreateAggregateDevice failed"
            );
            let _ = unsafe { destroy_tap(tap_id) };
            return;
        }

        let started = Instant::now();
        let (ring_tx, mut ring_rx) = spsc_byte_ring(AUDIO_CHUNK_BYTES * 10);
        let telemetry = Arc::new(AudioCallbackTelemetry::from_env());
        let state = Box::new(TapIoState {
            sample_rate: asbd.m_sample_rate.round() as u32,
            channels: asbd.m_channels_per_frame.min(u8::MAX as u32) as u8,
            is_float,
            is_non_interleaved,
            started,
            resampler: LinearResampler::new(),
            scratch_pcm: vec![0u8; AUDIO_CHUNK_BYTES * 16].into_boxed_slice(),
            ring_tx,
            stop: Arc::clone(&stop),
            telemetry: Arc::clone(&telemetry),
        });
        let state_ptr = Box::into_raw(state);
        let mut io_proc_id: *mut c_void = null_mut();
        let io_status = unsafe {
            AudioDeviceCreateIOProcID(agg_id, tap_io_proc, state_ptr.cast(), &mut io_proc_id)
        };
        if io_status != 0 || io_proc_id.is_null() {
            tracing::warn!(io_status, "coreaudio tap: AudioDeviceCreateIOProcID failed");
            unsafe {
                drop(Box::from_raw(state_ptr));
                let _ = AudioHardwareDestroyAggregateDevice(agg_id);
                let _ = destroy_tap(tap_id);
            }
            return;
        }

        let start_status = unsafe { AudioDeviceStart(agg_id, io_proc_id) };
        if start_status == 0 {
            let mut seq: u64 = 1;
            while !stop.load(Ordering::Acquire) {
                while ring_rx.len() >= AUDIO_CHUNK_BYTES && !stop.load(Ordering::Acquire) {
                    let mut chunk = vec![0u8; AUDIO_CHUNK_BYTES];
                    if ring_rx.pop(&mut chunk) < AUDIO_CHUNK_BYTES {
                        break;
                    }
                    let frame = ScreenAudioFrame {
                        seq,
                        pts_us: started.elapsed().as_micros() as u64,
                        sample_rate: TARGET_AUDIO_SAMPLE_RATE,
                        channels: TARGET_AUDIO_CHANNELS,
                        codec: AUDIO_CODEC_PCM_S16LE,
                        pcm: chunk,
                    };
                    seq = seq.saturating_add(1);
                    match tx.try_send(frame) {
                        Ok(()) => {}
                        Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                            telemetry.record_channel_full_drop();
                        }
                        Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                            stop.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
                if stop.load(Ordering::Acquire) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            let _ = unsafe { AudioDeviceStop(agg_id, io_proc_id) };
        } else {
            tracing::warn!(start_status, "coreaudio tap: AudioDeviceStart failed");
        }

        let state = unsafe {
            let _ = AudioDeviceDestroyIOProcID(agg_id, io_proc_id);
            Box::from_raw(state_ptr)
        };
        if state.telemetry.is_enabled() {
            let snap = state
                .telemetry
                .snapshot(state.started.elapsed().as_millis() as u64);
            tracing::info!(
                elapsed_ms = snap.elapsed_ms,
                callbacks = snap.callbacks,
                interval_samples = snap.interval_samples,
                min_interval_us = snap.min_interval_us,
                max_interval_us = snap.max_interval_us,
                avg_interval_us = snap.avg_interval_us,
                max_duration_us = snap.max_duration_us,
                avg_duration_us = snap.avg_duration_us,
                alloc_events = snap.alloc_events,
                pending_pcm_peak_bytes = snap.pending_pcm_peak_bytes,
                channel_full_drops = snap.channel_full_drops,
                "coreaudio capture callback telemetry summary"
            );
        }
        drop(state);
        unsafe {
            let _ = AudioHardwareDestroyAggregateDevice(agg_id);
            let _ = destroy_tap(tap_id);
        }
    }

    struct PlayerShared {
        resampler: std::sync::Mutex<LinearResampler>,
        stopped: AtomicBool,
        started: Instant,
        telemetry: AudioCallbackTelemetry,
    }

    struct AqPlayerContext {
        ring_rx: SpscConsumer,
        shared: Arc<PlayerShared>,
    }

    struct SendAq(AudioQueueRef);
    unsafe impl Send for SendAq {}

    struct SendCtxRaw(*mut AqPlayerContext);
    unsafe impl Send for SendCtxRaw {}

    unsafe extern "C" fn aq_output_callback(
        in_user_data: *mut c_void,
        in_aq: AudioQueueRef,
        in_buf: AudioQueueBufferRef,
    ) {
        if in_user_data.is_null() || in_buf.is_null() {
            return;
        }
        let ctx = unsafe { &mut *(in_user_data as *mut AqPlayerContext) };
        if ctx.shared.stopped.load(Ordering::Acquire) {
            return;
        }
        let telemetry_enabled = ctx.shared.telemetry.is_enabled();
        let cb_start = telemetry_enabled.then(Instant::now);
        let mut pending_bytes: u64 = 0;
        let cap = unsafe { (*in_buf).m_audio_data_bytes_capacity as usize };
        let data_ptr = unsafe { (*in_buf).m_audio_data.cast::<u8>() };
        if cap > 0 && !data_ptr.is_null() {
            let out = unsafe { std::slice::from_raw_parts_mut(data_ptr, cap) };
            if telemetry_enabled {
                pending_bytes = ctx.ring_rx.len() as u64;
            }
            let read = ctx.ring_rx.pop_or_zero(out);
            if read < cap && telemetry_enabled {
                ctx.shared.telemetry.record_underrun((cap - read) as u64);
            }
            unsafe { (*in_buf).m_audio_data_byte_size = cap as u32 };
        }
        let _ = unsafe { AudioQueueEnqueueBuffer(in_aq, in_buf, 0, null()) };
        if let Some(cb_start) = cb_start {
            let since_start_us = cb_start
                .saturating_duration_since(ctx.shared.started)
                .as_micros() as u64;
            let duration_us = cb_start.elapsed().as_micros() as u64;
            ctx.shared
                .telemetry
                .record_callback(since_start_us, duration_us, 0, pending_bytes);
        }
    }

    /// macOS AudioToolbox `AudioQueue` 48 kHz stereo S16LE output player.
    pub struct DesktopAudioPlayer {
        aq: Option<SendAq>,
        producer: std::sync::Mutex<SpscProducer>,
        shared: Arc<PlayerShared>,
        ctx_raw: Option<SendCtxRaw>,
    }

    impl DesktopAudioPlayer {
        pub fn is_supported() -> bool {
            true
        }

        pub fn start() -> Self {
            let (ring_tx, ring_rx) = spsc_byte_ring(AUDIO_CHUNK_BYTES * 10);
            let shared = Arc::new(PlayerShared {
                resampler: std::sync::Mutex::new(LinearResampler::new()),
                stopped: AtomicBool::new(false),
                started: Instant::now(),
                telemetry: AudioCallbackTelemetry::from_env(),
            });
            let asbd = AudioStreamBasicDescription {
                m_sample_rate: TARGET_AUDIO_SAMPLE_RATE as f64,
                m_format_id: K_AUDIO_FORMAT_LINEAR_PCM,
                m_format_flags: K_AUDIO_FORMAT_FLAG_IS_SIGNED_INTEGER
                    | K_AUDIO_FORMAT_FLAG_IS_PACKED,
                m_bytes_per_packet: 4,
                m_frames_per_packet: 1,
                m_bytes_per_frame: 4,
                m_channels_per_frame: TARGET_AUDIO_CHANNELS as u32,
                m_bits_per_channel: 16,
                m_reserved: 0,
            };
            let ctx_ptr = Box::into_raw(Box::new(AqPlayerContext {
                ring_rx,
                shared: Arc::clone(&shared),
            }));
            let mut aq: AudioQueueRef = null_mut();
            let status = unsafe {
                AudioQueueNewOutput(
                    &asbd,
                    aq_output_callback,
                    ctx_ptr.cast::<c_void>(),
                    null(),
                    null(),
                    0,
                    &mut aq,
                )
            };
            if status != 0 || aq.is_null() {
                tracing::warn!(status, "coreaudio player: AudioQueueNewOutput failed");
                unsafe { drop(Box::from_raw(ctx_ptr)) };
                return Self {
                    aq: None,
                    producer: std::sync::Mutex::new(ring_tx),
                    shared,
                    ctx_raw: None,
                };
            }
            for _ in 0..3 {
                let mut buf_ref: AudioQueueBufferRef = null_mut();
                if unsafe { AudioQueueAllocateBuffer(aq, AUDIO_CHUNK_BYTES as u32, &mut buf_ref) }
                    == 0
                    && !buf_ref.is_null()
                {
                    unsafe {
                        let ptr = (*buf_ref).m_audio_data.cast::<u8>();
                        if !ptr.is_null() {
                            std::ptr::write_bytes(ptr, 0, AUDIO_CHUNK_BYTES);
                        }
                        (*buf_ref).m_audio_data_byte_size = AUDIO_CHUNK_BYTES as u32;
                        let _ = AudioQueueEnqueueBuffer(aq, buf_ref, 0, null());
                    }
                }
            }
            let start_status = unsafe { AudioQueueStart(aq, null()) };
            if start_status != 0 {
                tracing::warn!(start_status, "coreaudio player: AudioQueueStart failed");
            }
            Self {
                aq: Some(SendAq(aq)),
                producer: std::sync::Mutex::new(ring_tx),
                shared,
                ctx_raw: Some(SendCtxRaw(ctx_ptr)),
            }
        }

        pub fn push(&self, frame: ScreenAudioFrame) {
            if self.aq.is_none() || self.shared.stopped.load(Ordering::Acquire) {
                return;
            }
            let converted;
            let pcm: &[u8] = if frame.sample_rate == TARGET_AUDIO_SAMPLE_RATE
                && frame.channels == TARGET_AUDIO_CHANNELS
            {
                &frame.pcm
            } else {
                let mut resampler = self.shared.resampler.lock().expect("resampler");
                converted = resampler.convert_mix_samples_to_48k_stereo_s16le(
                    &frame.pcm,
                    frame.sample_rate,
                    frame.channels,
                    false,
                );
                &converted
            };
            if pcm.is_empty() {
                return;
            }
            if let Ok(mut tx) = self.producer.lock() {
                if !tx.push_exact(pcm) && self.shared.telemetry.is_enabled() {
                    self.shared.telemetry.record_overflow_drop(pcm.len() as u64);
                }
            }
        }
    }

    impl Drop for DesktopAudioPlayer {
        fn drop(&mut self) {
            self.shared.stopped.store(true, Ordering::Release);
            if let Some(SendAq(aq)) = self.aq.take() {
                unsafe {
                    let _ = AudioQueueStop(aq, 1);
                    let _ = AudioQueueDispose(aq, 1);
                }
            }
            if let Some(SendCtxRaw(ptr)) = self.ctx_raw.take() {
                unsafe { drop(Box::from_raw(ptr)) };
            }
            if self.shared.telemetry.is_enabled() {
                let snap = self
                    .shared
                    .telemetry
                    .snapshot(self.shared.started.elapsed().as_millis() as u64);
                tracing::info!(
                    elapsed_ms = snap.elapsed_ms,
                    callbacks = snap.callbacks,
                    interval_samples = snap.interval_samples,
                    min_interval_us = snap.min_interval_us,
                    max_interval_us = snap.max_interval_us,
                    avg_interval_us = snap.avg_interval_us,
                    max_duration_us = snap.max_duration_us,
                    avg_duration_us = snap.avg_duration_us,
                    pending_pcm_peak_bytes = snap.pending_pcm_peak_bytes,
                    underrun_callbacks = snap.underrun_callbacks,
                    underrun_silence_bytes = snap.underrun_silence_bytes,
                    overflow_drop_bytes = snap.overflow_drop_bytes,
                    "coreaudio player callback telemetry summary"
                );
            }
        }
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod non_win_stub {
    use super::*;

    pub struct DesktopAudioCapture {
        _tx: Option<tokio::sync::mpsc::Sender<ScreenAudioFrame>>,
    }

    impl DesktopAudioCapture {
        pub fn is_supported() -> bool {
            false
        }

        pub fn start(tx: tokio::sync::mpsc::Sender<ScreenAudioFrame>) -> Self {
            Self { _tx: Some(tx) }
        }

        pub fn stop(&mut self) {
            self._tx.take();
        }
    }

    pub struct DesktopAudioPlayer;

    impl DesktopAudioPlayer {
        pub fn is_supported() -> bool {
            false
        }

        pub fn start() -> Self {
            Self
        }

        pub fn push(&self, _frame: ScreenAudioFrame) {}
    }
}

#[cfg(windows)]
pub use win_wasapi::{
    WasapiAudioPlayer as DesktopAudioPlayer, WasapiLoopbackCapture as DesktopAudioCapture,
};

#[cfg(target_os = "macos")]
pub use mac_audio::{DesktopAudioCapture, DesktopAudioPlayer};

#[cfg(not(any(windows, target_os = "macos")))]
pub use non_win_stub::{DesktopAudioCapture, DesktopAudioPlayer};

/// Platform screen-audio backend name reported by `/api/v1/remote/session/audio`.
pub fn backend_name() -> &'static str {
    #[cfg(windows)]
    {
        if DesktopAudioCapture::is_supported() {
            "wasapi"
        } else {
            "unavailable"
        }
    }
    #[cfg(target_os = "macos")]
    {
        if DesktopAudioCapture::is_supported() {
            "coreaudio"
        } else if DesktopAudioPlayer::is_supported() {
            "audiotoolbox"
        } else {
            "unavailable"
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        "unavailable"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn convert_float32_48k_stereo_passthrough_to_s16le() {
        let mut input = Vec::new();
        // 2 frames of 48kHz stereo float32: (0.5, -0.5), (1.0, -1.0)
        for v in [0.5f32, -0.5f32, 1.0f32, -1.0f32] {
            input.extend_from_slice(&v.to_le_bytes());
        }
        let out = convert_mix_samples_to_48k_stereo_s16le(&input, 48_000, 2, true);
        assert_eq!(out.len(), 8);
        let s0 = i16::from_le_bytes(out[0..2].try_into().unwrap());
        let s1 = i16::from_le_bytes(out[2..4].try_into().unwrap());
        let s2 = i16::from_le_bytes(out[4..6].try_into().unwrap());
        let s3 = i16::from_le_bytes(out[6..8].try_into().unwrap());
        assert!((s0 - 16384).abs() <= 2);
        assert!((s1 + 16384).abs() <= 2);
        assert_eq!(s2, 32767);
        assert_eq!(s3, -32767);
    }

    #[test]
    fn convert_44100_mono_s16le_resamples_to_48k_stereo() {
        // 441 frames at 44.1 kHz = 10 ms -> should resample to ~480 frames at 48 kHz stereo (480 * 4 = 1920 bytes)
        let mut input = Vec::with_capacity(441 * 2);
        for i in 0..441i16 {
            input.extend_from_slice(&(i * 20).to_le_bytes());
        }
        let out = convert_mix_samples_to_48k_stereo_s16le(&input, 44_100, 1, false);
        assert_eq!(out.len(), 480 * 4);
        // Mono duplicated to L and R
        for chunk in out.chunks_exact(4) {
            assert_eq!(&chunk[0..2], &chunk[2..4]);
        }
    }

    #[test]
    fn convert_render_format_handles_48k_to_44k1_float() {
        let mut pcm = Vec::with_capacity(480 * 4);
        for _ in 0..480 {
            pcm.extend_from_slice(&16384i16.to_le_bytes());
            pcm.extend_from_slice(&(-16384i16).to_le_bytes());
        }
        let out = convert_s16le_to_render_format(&pcm, 48_000, 2, 44_100, 2, true);
        assert_eq!(out.len(), 441 * 8);
        let l = f32::from_le_bytes(out[0..4].try_into().unwrap());
        let r = f32::from_le_bytes(out[4..8].try_into().unwrap());
        assert!((l - 0.5).abs() < 0.01);
        assert!((r + 0.5).abs() < 0.01);
    }

    #[test]
    fn convert_coreaudio_planar_float32_and_mono_s16le() {
        let mut l_plane = Vec::new();
        let mut r_plane = Vec::new();
        for _ in 0..480 {
            l_plane.extend_from_slice(&0.25f32.to_le_bytes());
            r_plane.extend_from_slice(&(-0.25f32).to_le_bytes());
        }
        let planar_out = convert_coreaudio_buffers_to_48k_stereo_s16le(
            &[&l_plane, &r_plane],
            48_000,
            2,
            true,
            true,
        );
        assert_eq!(planar_out.len(), 480 * 4);
        let s_l = i16::from_le_bytes(planar_out[0..2].try_into().unwrap());
        let s_r = i16::from_le_bytes(planar_out[2..4].try_into().unwrap());
        assert!((s_l - 8192).abs() <= 2);
        assert!((s_r + 8192).abs() <= 2);

        let mut mono = Vec::with_capacity(441 * 2);
        for _ in 0..441 {
            mono.extend_from_slice(&4000i16.to_le_bytes());
        }
        let mono_out =
            convert_coreaudio_buffers_to_48k_stereo_s16le(&[&mono], 44_100, 1, false, true);
        assert_eq!(mono_out.len(), 480 * 4);
    }

    #[test]
    fn telemetry_flag_parsing_handles_truthy_falsy_and_whitespace() {
        assert!(!parse_telemetry_flag(None));
        assert!(!parse_telemetry_flag(Some("")));
        assert!(!parse_telemetry_flag(Some("   ")));
        assert!(!parse_telemetry_flag(Some("0")));
        assert!(!parse_telemetry_flag(Some("false")));
        assert!(!parse_telemetry_flag(Some("no")));
        assert!(!parse_telemetry_flag(Some("off")));
        assert!(!parse_telemetry_flag(Some("2")));

        assert!(parse_telemetry_flag(Some("1")));
        assert!(parse_telemetry_flag(Some(" 1 \n")));
        assert!(parse_telemetry_flag(Some("true")));
        assert!(parse_telemetry_flag(Some("TRUE")));
        assert!(parse_telemetry_flag(Some("  True  ")));
        assert!(parse_telemetry_flag(Some("yes")));
        assert!(parse_telemetry_flag(Some("YeS")));
        assert!(!AudioCallbackTelemetry::default().is_enabled());
    }

    #[test]
    fn disabled_telemetry_is_complete_noop() {
        let telemetry = AudioCallbackTelemetry::new(false);
        assert!(!telemetry.is_enabled());

        telemetry.record_callback(10_000, 250, 3, 4_096);
        telemetry.record_callback(30_000, 500, 2, 8_192);
        telemetry.record_channel_full_drop();
        telemetry.record_underrun(1_920);
        telemetry.record_overflow_drop(3_840);

        let snap = telemetry.snapshot(500);
        assert_eq!(
            snap,
            AudioCallbackSnapshot {
                elapsed_ms: 500,
                ..AudioCallbackSnapshot::default()
            }
        );
    }

    #[test]
    fn telemetry_records_intervals_durations_peaks_and_drops() {
        let telemetry = AudioCallbackTelemetry::new(true);
        assert!(telemetry.is_enabled());

        // Callback 1: no previous callback so interval_samples remains 0.
        telemetry.record_callback(10_000, 100, 2, 3_840);
        let after_one = telemetry.snapshot(10);
        assert_eq!(after_one.callbacks, 1);
        assert_eq!(after_one.interval_samples, 0);
        assert_eq!(after_one.min_interval_us, 0);
        assert_eq!(after_one.max_interval_us, 0);
        assert_eq!(after_one.avg_interval_us, 0);
        assert_eq!(after_one.max_duration_us, 100);
        assert_eq!(after_one.avg_duration_us, 100);

        // Callback 2: +20_000 us interval, duration 300 us, higher pending peak.
        telemetry.record_callback(30_000, 300, 3, 11_520);
        // Callback 3: +10_000 us interval, duration 200 us, lower pending bytes.
        telemetry.record_callback(40_000, 200, 1, 7_680);
        // Callback 4: +30_000 us interval, duration 400 us, zero allocs.
        telemetry.record_callback(70_000, 400, 0, 1_920);

        telemetry.record_channel_full_drop();
        telemetry.record_channel_full_drop();
        telemetry.record_underrun(960);
        telemetry.record_underrun(1_920);
        telemetry.record_underrun(0);
        telemetry.record_overflow_drop(3_840);
        telemetry.record_overflow_drop(0);
        telemetry.record_overflow_drop(1_280);

        let snap = telemetry.snapshot(75);
        assert_eq!(snap.elapsed_ms, 75);
        assert_eq!(snap.callbacks, 4);
        assert_eq!(snap.interval_samples, 3);
        assert_eq!(snap.min_interval_us, 10_000);
        assert_eq!(snap.max_interval_us, 30_000);
        assert_eq!(snap.avg_interval_us, 20_000);
        assert_eq!(snap.max_duration_us, 400);
        assert_eq!(snap.avg_duration_us, 250);
        assert_eq!(snap.alloc_events, 6);
        assert_eq!(snap.pending_pcm_peak_bytes, 11_520);
        assert_eq!(snap.channel_full_drops, 2);
        assert_eq!(snap.underrun_callbacks, 3);
        assert_eq!(snap.underrun_silence_bytes, 2_880);
        assert_eq!(snap.overflow_drop_bytes, 5_120);
    }

    #[test]
    fn telemetry_concurrent_atomic_updates_preserve_exact_totals_and_peak() {
        use std::sync::Arc;

        let telemetry = Arc::new(AudioCallbackTelemetry::new(true));
        let threads = 4u64;
        let iters = 250u64;
        let mut handles = Vec::new();

        for t in 0..threads {
            let tel = Arc::clone(&telemetry);
            handles.push(std::thread::spawn(move || {
                for i in 0..iters {
                    let ts = (t * iters + i + 1) * 1_000;
                    let duration = 50 + ((t + i) % 25);
                    let pending = (t + 1) * 1_000 + i;
                    tel.record_callback(ts, duration, 2, pending);
                    tel.record_channel_full_drop();
                    tel.record_underrun(128);
                    tel.record_overflow_drop(256);
                }
            }));
        }

        for h in handles {
            h.join().expect("worker thread panicked");
        }

        let total_calls = threads * iters;
        let snap = telemetry.snapshot(1_000);
        assert_eq!(snap.callbacks, total_calls);
        assert_eq!(snap.alloc_events, total_calls * 2);
        assert_eq!(snap.pending_pcm_peak_bytes, threads * 1_000 + (iters - 1));
        assert_eq!(snap.max_duration_us, 50 + 24);
        assert_eq!(snap.channel_full_drops, total_calls);
        assert_eq!(snap.underrun_callbacks, total_calls);
        assert_eq!(snap.underrun_silence_bytes, total_calls * 128);
        assert_eq!(snap.overflow_drop_bytes, total_calls * 256);
    }

    #[test]
    fn spsc_ring_capacity_is_power_of_two_and_meets_minimum() {
        let (tx, rx) = spsc_byte_ring(AUDIO_CHUNK_BYTES * 10);
        assert!(tx.capacity().is_power_of_two());
        assert!(tx.capacity() >= AUDIO_CHUNK_BYTES * 10);
        assert_eq!(tx.capacity(), rx.capacity());
        assert!(tx.is_empty());
        assert!(rx.is_empty());
        assert_eq!(rx.len(), 0);
    }

    #[test]
    fn spsc_ring_wrap_around_preserves_byte_order() {
        let (mut tx, mut rx) = spsc_byte_ring(64);
        assert_eq!(tx.capacity(), 64);

        let first: Vec<u8> = (0..48u8).collect();
        assert_eq!(tx.push(&first), 48);
        assert_eq!(rx.len(), 48);

        let mut out1 = vec![0u8; 40];
        assert_eq!(rx.pop(&mut out1), 40);
        assert_eq!(out1, &first[..40]);
        assert_eq!(rx.len(), 8);

        // Next write wraps across the end of the 64-byte slice.
        let second: Vec<u8> = (100..150u8).collect();
        assert_eq!(tx.push(&second), 50);
        assert_eq!(rx.len(), 58);

        let mut out2 = vec![0u8; 58];
        assert_eq!(rx.pop(&mut out2), 58);
        assert_eq!(&out2[..8], &first[40..48]);
        assert_eq!(&out2[8..], &second[..]);
        assert!(rx.is_empty());
    }

    #[test]
    fn spsc_ring_full_drop_bounds_buffer_and_keeps_existing_data() {
        let (mut tx, mut rx) = spsc_byte_ring(16);
        assert_eq!(tx.capacity(), 16);

        let init: Vec<u8> = (1..=12u8).collect();
        assert!(tx.push_exact(&init));
        // Only 4 bytes free: push_exact drops the 8-byte frame cleanly without splitting.
        let oversized = [99u8; 8];
        assert!(!tx.push_exact(&oversized));
        assert_eq!(rx.len(), 12);

        // Partial `push` writes up to remaining capacity (4 bytes) and drops the rest.
        let tail = [20u8, 21, 22, 23, 24, 25];
        assert_eq!(tx.push(&tail), 4);
        assert_eq!(tx.len(), 16);
        assert_eq!(tx.push(&[77u8; 4]), 0);

        let mut out = [0u8; 16];
        assert_eq!(rx.pop(&mut out), 16);
        assert_eq!(&out[..12], &init[..]);
        assert_eq!(&out[12..], &[20u8, 21, 22, 23]);
        assert!(rx.is_empty());
    }

    #[test]
    fn spsc_ring_underflow_silence_zero_fills_missing_tail() {
        let (mut tx, mut rx) = spsc_byte_ring(32);

        let mut empty_buf = [0xFFu8; 16];
        assert_eq!(rx.pop_or_zero(&mut empty_buf), 0);
        assert_eq!(empty_buf, [0u8; 16]);

        let data = [1u8, 2, 3, 4, 5, 6];
        assert_eq!(tx.push(&data), 6);
        let mut partial_buf = [0xAAu8; 16];
        assert_eq!(rx.pop_or_zero(&mut partial_buf), 6);
        assert_eq!(&partial_buf[..6], &data);
        assert_eq!(&partial_buf[6..], &[0u8; 10]);
    }

    #[test]
    fn spsc_ring_concurrent_producer_consumer_preserves_stream() {
        let (mut tx, mut rx) = spsc_byte_ring(AUDIO_CHUNK_BYTES * 10);
        let total_bytes = 512 * 1024usize;

        let producer = std::thread::spawn(move || {
            let mut sent = 0usize;
            let mut chunk = [0u8; 1_536];
            while sent < total_bytes {
                let n = chunk.len().min(total_bytes - sent);
                for (i, slot) in chunk[..n].iter_mut().enumerate() {
                    *slot = ((sent + i).wrapping_mul(31) ^ ((sent + i) >> 8)) as u8;
                }
                let wrote = tx.push(&chunk[..n]);
                if wrote == 0 {
                    std::thread::yield_now();
                } else {
                    sent += wrote;
                }
            }
        });

        let mut received = 0usize;
        let mut scratch = [0u8; 1_024];
        while received < total_bytes {
            let n = rx.pop(&mut scratch);
            if n == 0 {
                std::thread::yield_now();
                continue;
            }
            for (i, &b) in scratch[..n].iter().enumerate() {
                let idx = received + i;
                let expected = (idx.wrapping_mul(31) ^ (idx >> 8)) as u8;
                assert_eq!(b, expected, "mismatch at byte {idx}");
            }
            received += n;
        }
        producer.join().expect("producer panicked");
        assert!(rx.is_empty());
    }

    #[test]
    fn zero_alloc_coreaudio_converter_matches_allocating_converter() {
        let mut l_plane = Vec::new();
        let mut r_plane = Vec::new();
        for i in 0..480 {
            let v = ((i as f32) / 480.0) - 0.5;
            l_plane.extend_from_slice(&v.to_le_bytes());
            r_plane.extend_from_slice(&(-v).to_le_bytes());
        }
        let expected_planar = convert_coreaudio_buffers_to_48k_stereo_s16le(
            &[&l_plane, &r_plane],
            48_000,
            2,
            true,
            true,
        );
        let mut out_planar = vec![0u8; expected_planar.len() + 64];
        let written_planar = convert_coreaudio_buffers_to_48k_stereo_s16le_into(
            &[&l_plane, &r_plane],
            48_000,
            2,
            true,
            true,
            &mut out_planar,
        );
        assert_eq!(written_planar, expected_planar.len());
        assert_eq!(&out_planar[..written_planar], &expected_planar[..]);

        let mut mono = Vec::with_capacity(441 * 2);
        for i in 0..441i16 {
            mono.extend_from_slice(&(i * 25).to_le_bytes());
        }
        let expected_mono =
            convert_coreaudio_buffers_to_48k_stereo_s16le(&[&mono], 44_100, 1, false, false);
        let mut out_mono = vec![0u8; expected_mono.len() + 64];
        let written_mono = convert_coreaudio_buffers_to_48k_stereo_s16le_into(
            &[&mono],
            44_100,
            1,
            false,
            false,
            &mut out_mono,
        );
        assert_eq!(written_mono, expected_mono.len());
        assert_eq!(&out_mono[..written_mono], &expected_mono[..]);
    }

    #[test]
    fn stateful_linear_resampler_keeps_44100_sine_wave_continuous_across_packets() {
        // 440 Hz sine wave split into 10 ms packets (441 frames @ 44.1 kHz) resampled to 48 kHz.
        let mut resampler = LinearResampler::new();
        let src_rate = 44_100u32;
        let freq_hz = 440.0f64;
        let amp = 0.7f64;
        let packet_frames = 441usize;
        let num_packets = 12usize;
        let mut all_pcm = Vec::new();

        for pkt in 0..num_packets {
            let mut input = Vec::with_capacity(packet_frames * 4);
            for i in 0..packet_frames {
                let global_n = pkt * packet_frames + i;
                let s = (amp
                    * (2.0 * std::f64::consts::PI * freq_hz * (global_n as f64)
                        / (src_rate as f64))
                        .sin()) as f32;
                input.extend_from_slice(&s.to_le_bytes());
            }
            let out = resampler.convert_mix_samples_to_48k_stereo_s16le(&input, src_rate, 1, true);
            assert!(!out.is_empty());
            all_pcm.extend_from_slice(&out);
        }

        // Convert emitted 48 kHz stereo left-channel samples back to normalized f64 and verify no
        // adjacent-sample discontinuity exceeds theoretical max slope of 440 Hz @ 48 kHz.
        let samples: Vec<f64> = all_pcm
            .chunks_exact(4)
            .map(|c| i16::from_le_bytes([c[0], c[1]]) as f64 / 32767.0)
            .collect();
        let max_theoretical_step =
            amp * (2.0 * std::f64::consts::PI * freq_hz / (TARGET_AUDIO_SAMPLE_RATE as f64));
        let mut max_observed_step = 0.0f64;
        for w in samples.windows(2) {
            let diff = (w[1] - w[0]).abs();
            if diff > max_observed_step {
                max_observed_step = diff;
            }
        }
        assert!(
            max_observed_step <= max_theoretical_step * 1.15,
            "boundary discontinuity detected: max_observed={max_observed_step:.5}, theoretical_step={max_theoretical_step:.5}"
        );
    }
}
