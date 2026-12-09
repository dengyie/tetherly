// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Bidirectional screen audio: WASAPI loopback capture & render player on
//! Windows, plus pure-Rust sample rate / channel conversion helpers.

#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(windows)]
use std::sync::Arc;
use tetherly_core::ScreenAudioFrame;
#[cfg(windows)]
use tetherly_core::AUDIO_CODEC_PCM_S16LE;

pub const TARGET_AUDIO_SAMPLE_RATE: u32 = 48_000;
pub const TARGET_AUDIO_CHANNELS: u8 = 2;

/// 20 ms chunk at 48 kHz stereo S16LE = 960 frames * 4 bytes = 3,840 bytes.
pub const AUDIO_CHUNK_BYTES: usize =
    (TARGET_AUDIO_SAMPLE_RATE as usize / 50) * (TARGET_AUDIO_CHANNELS as usize) * 2;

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
            self.stop.store(true, Ordering::Relaxed);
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

        // SAFETY: COM MTA initialized above; enumerating default render endpoint.
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(%e, "wasapi loopback: IMMDeviceEnumerator unavailable");
                    return;
                }
            };
        let device = match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) } {
            Ok(d) => d,
            Err(e) => {
                tracing::info!(%e, "wasapi loopback: no default render endpoint; audio capture disabled");
                return;
            }
        };
        let audio_client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: Activate(IAudioClient) failed");
                return;
            }
        };
        let mix_ptr = match unsafe { audio_client.GetMixFormat() } {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: GetMixFormat failed");
                return;
            }
        };
        let _mix_guard = MixFormatGuard(mix_ptr);
        let Some(mix) = (unsafe { parse_mix_format(mix_ptr) }) else {
            tracing::warn!("wasapi loopback: unsupported mix format; audio capture disabled");
            return;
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
            return;
        }
        let capture_client: IAudioCaptureClient = match unsafe { audio_client.GetService() } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi loopback: GetService(IAudioCaptureClient) failed");
                return;
            }
        };
        if let Err(e) = unsafe { audio_client.Start() } {
            tracing::warn!(%e, "wasapi loopback: Start failed");
            return;
        }

        let started = Instant::now();
        let mut seq: u64 = 1;
        let mut pending_pcm: Vec<u8> = Vec::with_capacity(AUDIO_CHUNK_BYTES * 2);

        while !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(10));
            if stop.load(Ordering::Relaxed) {
                break;
            }
            loop {
                let packet_frames = match unsafe { capture_client.GetNextPacketSize() } {
                    Ok(n) => n,
                    Err(e) => {
                        tracing::info!(%e, "wasapi loopback: capture stream ended");
                        return;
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
                    tracing::info!(%e, "wasapi loopback: GetBuffer ended");
                    return;
                }
                if num_frames > 0 && !data_ptr.is_null() {
                    let silent = (flags & (AUDCLNT_BUFFERFLAGS_SILENT.0 as u32)) != 0;
                    if !silent {
                        let byte_len = (num_frames as usize).saturating_mul(mix.frame_bytes);
                        // SAFETY: WASAPI guarantees `data_ptr` is valid for `byte_len` bytes until ReleaseBuffer.
                        let slice = unsafe { std::slice::from_raw_parts(data_ptr, byte_len) };
                        let converted = convert_mix_samples_to_48k_stereo_s16le(
                            slice,
                            mix.sample_rate,
                            mix.channels,
                            mix.is_float,
                        );
                        pending_pcm.extend_from_slice(&converted);
                    }
                }
                if let Err(e) = unsafe { capture_client.ReleaseBuffer(num_frames) } {
                    tracing::info!(%e, "wasapi loopback: ReleaseBuffer ended");
                    return;
                }

                while pending_pcm.len() >= AUDIO_CHUNK_BYTES {
                    let chunk: Vec<u8> = pending_pcm.drain(..AUDIO_CHUNK_BYTES).collect();
                    let pts_us = started.elapsed().as_micros() as u64;
                    let frame = ScreenAudioFrame {
                        seq,
                        pts_us,
                        sample_rate: TARGET_AUDIO_SAMPLE_RATE,
                        channels: TARGET_AUDIO_CHANNELS,
                        codec: AUDIO_CODEC_PCM_S16LE,
                        pcm: chunk,
                    };
                    seq = seq.saturating_add(1);
                    if let Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) =
                        tx.try_send(frame)
                    {
                        return;
                    }
                }
            }
        }
        let _ = unsafe { audio_client.Stop() };
    }

    /// Windows WASAPI shared-mode audio render player on a dedicated OS thread.
    pub struct WasapiAudioPlayer {
        tx: Option<mpsc::SyncSender<ScreenAudioFrame>>,
        handle: Option<std::thread::JoinHandle<()>>,
    }

    impl WasapiAudioPlayer {
        pub fn start() -> Self {
            let (tx, rx) = mpsc::sync_channel::<ScreenAudioFrame>(32);
            let handle = std::thread::Builder::new()
                .name("tetherly-wasapi-player".into())
                .spawn(move || {
                    run_audio_player(rx);
                })
                .ok();
            Self {
                tx: Some(tx),
                handle,
            }
        }

        pub fn push(&self, frame: ScreenAudioFrame) {
            if let Some(tx) = &self.tx {
                let _ = tx.try_send(frame);
            }
        }
    }

    impl Drop for WasapiAudioPlayer {
        fn drop(&mut self) {
            self.tx.take();
            if let Some(h) = self.handle.take() {
                let _ = h.join();
            }
        }
    }

    fn drain_only(rx: mpsc::Receiver<ScreenAudioFrame>) {
        while rx.recv().is_ok() {}
    }

    fn run_audio_player(rx: mpsc::Receiver<ScreenAudioFrame>) {
        let _com = match ComInitGuard::init_mta() {
            Ok(g) => g,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: CoInitializeEx failed; audio playback disabled");
                drain_only(rx);
                return;
            }
        };
        let enumerator: IMMDeviceEnumerator =
            match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
                Ok(e) => e,
                Err(e) => {
                    tracing::warn!(%e, "wasapi player: IMMDeviceEnumerator unavailable");
                    drain_only(rx);
                    return;
                }
            };
        let device = match unsafe { enumerator.GetDefaultAudioEndpoint(eRender, eConsole) } {
            Ok(d) => d,
            Err(e) => {
                tracing::info!(%e, "wasapi player: no default render endpoint; dropping inbound audio");
                drain_only(rx);
                return;
            }
        };
        let audio_client: IAudioClient = match unsafe { device.Activate(CLSCTX_ALL, None) } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: Activate(IAudioClient) failed");
                drain_only(rx);
                return;
            }
        };
        let mix_ptr = match unsafe { audio_client.GetMixFormat() } {
            Ok(p) => p,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: GetMixFormat failed");
                drain_only(rx);
                return;
            }
        };
        let _mix_guard = MixFormatGuard(mix_ptr);
        let Some(mix) = (unsafe { parse_mix_format(mix_ptr) }) else {
            tracing::warn!("wasapi player: unsupported mix format; dropping inbound audio");
            drain_only(rx);
            return;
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
            drain_only(rx);
            return;
        }
        let buffer_frames = match unsafe { audio_client.GetBufferSize() } {
            Ok(n) => n,
            Err(_) => {
                drain_only(rx);
                return;
            }
        };
        let render_client: IAudioRenderClient = match unsafe { audio_client.GetService() } {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(%e, "wasapi player: GetService(IAudioRenderClient) failed");
                drain_only(rx);
                return;
            }
        };
        if let Err(e) = unsafe { audio_client.Start() } {
            tracing::warn!(%e, "wasapi player: Start failed");
            drain_only(rx);
            return;
        }
        tracing::info!(
            rate = mix.sample_rate,
            channels = mix.channels,
            is_float = mix.is_float,
            buffer_frames,
            "wasapi player started"
        );

        'play_loop: while let Ok(frame) = rx.recv() {
            let rendered = convert_s16le_to_render_format(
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
                let padding = match unsafe { audio_client.GetCurrentPadding() } {
                    Ok(p) => p,
                    Err(_) => break 'play_loop,
                };
                let avail = buffer_frames.saturating_sub(padding) as usize;
                let remaining = total_frames - offset_frames;
                let write_frames = remaining.min(avail);
                if write_frames == 0 {
                    retries = retries.saturating_add(1);
                    if retries >= 8 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                }
                retries = 0;
                let src_off = offset_frames * mix.frame_bytes;
                let write_bytes = write_frames * mix.frame_bytes;
                match unsafe { render_client.GetBuffer(write_frames as u32) } {
                    Ok(dst_ptr) => {
                        if !dst_ptr.is_null() {
                            // SAFETY: `GetBuffer(write_frames)` returns writable buffer of `write_bytes`.
                            unsafe {
                                std::ptr::copy_nonoverlapping(
                                    rendered[src_off..].as_ptr(),
                                    dst_ptr,
                                    write_bytes,
                                );
                            }
                        }
                        if unsafe { render_client.ReleaseBuffer(write_frames as u32, 0) }.is_err() {
                            break 'play_loop;
                        }
                        offset_frames += write_frames;
                    }
                    Err(_) => break 'play_loop,
                }
            }
        }
        let _ = unsafe { audio_client.Stop() };
    }
}

#[cfg(not(windows))]
mod non_win_stub {
    use super::*;

    pub struct WasapiLoopbackCapture;

    impl WasapiLoopbackCapture {
        pub fn is_supported() -> bool {
            false
        }

        pub fn start(_tx: tokio::sync::mpsc::Sender<ScreenAudioFrame>) -> Self {
            Self
        }

        pub fn stop(&mut self) {}
    }

    pub struct WasapiAudioPlayer;

    impl WasapiAudioPlayer {
        pub fn start() -> Self {
            Self
        }

        pub fn push(&self, _frame: ScreenAudioFrame) {}
    }
}

#[cfg(windows)]
pub use win_wasapi::{WasapiAudioPlayer, WasapiLoopbackCapture};

#[cfg(not(windows))]
pub use non_win_stub::{WasapiAudioPlayer, WasapiLoopbackCapture};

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
}
