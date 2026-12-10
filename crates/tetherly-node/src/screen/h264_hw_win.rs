// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Windows Media Foundation hardware H.264 encoder (MFT).
//!
//! Self-contained backend for [`super::H264Codec`] on Windows. Enumerates
//! hardware H.264 video encoder MFTs (`MFT_CATEGORY_VIDEO_ENCODER` with
//! `MFT_ENUM_FLAG_HARDWARE`), handles both asynchronous (`MF_TRANSFORM_ASYNC_UNLOCK` +
//! `IMFMediaEventGenerator`) and synchronous MFTs, configures low-latency
//! CBR/VBR encoding with zero B-frames, and emits Annex-B NALUs with cached
//! SPS/PPS guaranteed inline before IDR frames.

use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use tetherly_core::CoreError;
use windows::core::Interface;
use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Media::MediaFoundation::{
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_LowDelayVBR,
    eAVEncCommonRateControlMode_PeakConstrainedVBR, eAVEncH264VProfile_Base,
    CODECAPI_AVEncCommonLowLatency, CODECAPI_AVEncCommonMeanBitRate,
    CODECAPI_AVEncCommonRateControlMode, CODECAPI_AVEncH264CABACEnable,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI, IMFActivate, IMFAttributes, IMFMediaBuffer,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformHaveOutput,
    METransformNeedInput, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFShutdown, MFStartup, MFTEnumEx, MFVideoFormat_H264, MFVideoFormat_NV12,
    MFVideoInterlace_Progressive, MFSTARTUP_LITE, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFT_REGISTER_TYPE_INFO, MF_EVENT_FLAG_NO_WAIT, MF_E_NO_EVENTS_AVAILABLE,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_AVG_BITRATE,
    MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};
use windows::Win32::System::Variant::{
    VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_BOOL, VT_UI4,
};

const ASYNC_EVENT_TIMEOUT: Duration = Duration::from_millis(500);

/// RAII guard for `MFStartup`/`MFShutdown` during `WmfH264Encoder::new`.
struct MfStartupGuard {
    active: bool,
}

impl Drop for MfStartupGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Matches the successful `MFStartup` call on construction.
            unsafe {
                let _ = MFShutdown();
            }
        }
    }
}

/// RAII guard for the COM-allocated `IMFActivate` array returned by `MFTEnumEx`.
struct ActivateList {
    ptr: *mut Option<IMFActivate>,
    count: usize,
}

impl Drop for ActivateList {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            // SAFETY: `MFTEnumEx` allocates `self.count` `Option<IMFActivate>` slots
            // via `CoTaskMemAlloc`. Dropping each slot before `CoTaskMemFree` releases
            // every COM reference without leaking.
            unsafe {
                for i in 0..self.count {
                    std::ptr::drop_in_place(self.ptr.add(i));
                }
                CoTaskMemFree(Some(self.ptr.cast()));
            }
        }
    }
}

fn variant_u32(val: u32) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_UI4,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 { ulVal: val },
            }),
        },
    }
}

fn variant_bool(val: bool) -> VARIANT {
    VARIANT {
        Anonymous: VARIANT_0 {
            Anonymous: ManuallyDrop::new(VARIANT_0_0 {
                vt: VT_BOOL,
                wReserved1: 0,
                wReserved2: 0,
                wReserved3: 0,
                Anonymous: VARIANT_0_0_0 {
                    boolVal: if val { VARIANT_TRUE } else { VARIANT_FALSE },
                },
            }),
        },
    }
}

fn pack_u32_pair(hi: u32, lo: u32) -> u64 {
    ((hi as u64) << 32) | (lo as u64)
}

fn frame_duration_100ns(fps: u32) -> i64 {
    10_000_000i64 / (fps.max(1) as i64)
}

pub(crate) struct WmfH264Encoder {
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    event_gen: Option<IMFMediaEventGenerator>,
    in_stream_id: u32,
    out_stream_id: u32,
    out_provides_samples: bool,
    out_buf_size: u32,
    width: usize,
    height: usize,
    fps: u32,
    bitrate_bps: u32,
    pts_100ns: i64,
    pending_need_input: u32,
    cached_sps: Vec<u8>,
    cached_pps: Vec<u8>,
    mf_started: bool,
}

// SAFETY: `WmfH264Encoder` is owned exclusively inside `H264Codec`'s `Mutex`, so only
// one thread invokes it at a time, and COM MTA objects (`COINIT_MULTITHREADED`) are
// valid across threads.
unsafe impl Send for WmfH264Encoder {}

impl WmfH264Encoder {
    pub(crate) fn new(
        width: usize,
        height: usize,
        bitrate_bps: u32,
        fps: u32,
    ) -> Result<Self, CoreError> {
        if width == 0 || height == 0 || width % 2 != 0 || height % 2 != 0 {
            return Err(CoreError::ScreenCodec(format!(
                "wmf h264 requires even non-zero dimensions, got {width}x{height}"
            )));
        }

        // SAFETY: Initialize COM MTA on the caller thread; `RPC_E_CHANGED_MODE` means
        // the thread already entered another apartment, which MF handles cleanly.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_err() && hr != RPC_E_CHANGED_MODE {
            return Err(CoreError::ScreenCodec(format!(
                "CoInitializeEx failed: 0x{:08x}",
                hr.0 as u32
            )));
        }

        // SAFETY: `MFStartup` initializes Media Foundation process-wide (refcounted).
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }
            .map_err(|e| CoreError::ScreenCodec(format!("MFStartup: {e}")))?;
        let mut mf_guard = MfStartupGuard { active: true };

        let input_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output_info = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };

        let mut activates_ptr: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count: u32 = 0;
        // SAFETY: Output pointers are valid stack locals; `ActivateList` frees the
        // returned array via `CoTaskMemFree`.
        unsafe {
            MFTEnumEx(
                MFT_CATEGORY_VIDEO_ENCODER,
                MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
                Some(&input_info),
                Some(&output_info),
                &mut activates_ptr,
                &mut count,
            )
        }
        .map_err(|e| CoreError::ScreenCodec(format!("MFTEnumEx: {e}")))?;

        let activates = ActivateList {
            ptr: activates_ptr,
            count: count as usize,
        };

        if activates.count == 0 || activates.ptr.is_null() {
            return Err(CoreError::ScreenCodec(
                "no hardware H.264 MFT available".into(),
            ));
        }

        let mut last_err = CoreError::ScreenCodec("hardware H.264 MFT activation failed".into());
        for i in 0..activates.count {
            // SAFETY: `i < activates.count` is within the `MFTEnumEx` allocation.
            let slot = unsafe { &*activates.ptr.add(i) };
            let Some(activate) = slot.as_ref() else {
                continue;
            };
            match Self::try_init_activate(activate, width, height, bitrate_bps, fps) {
                Ok(mut enc) => {
                    mf_guard.active = false;
                    enc.mf_started = true;
                    return Ok(enc);
                }
                Err(e) => {
                    last_err = e;
                }
            }
        }

        Err(last_err)
    }

    fn try_init_activate(
        activate: &IMFActivate,
        width: usize,
        height: usize,
        bitrate_bps: u32,
        fps: u32,
    ) -> Result<Self, CoreError> {
        // SAFETY: `ActivateObject` instantiates the enumerated MFT COM object.
        let transform: IMFTransform = unsafe { activate.ActivateObject() }
            .map_err(|e| CoreError::ScreenCodec(format!("MFT ActivateObject: {e}")))?;

        let is_async = Self::unlock_if_async(&transform)?;
        let event_gen = if is_async {
            Some(
                transform
                    .cast::<IMFMediaEventGenerator>()
                    .map_err(|e| CoreError::ScreenCodec(format!("MFT event generator: {e}")))?,
            )
        } else {
            None
        };

        let (in_stream_id, out_stream_id) = Self::query_stream_ids(&transform);
        let codec_api = transform.cast::<ICodecAPI>().ok();
        if let Some(api) = codec_api.as_ref() {
            Self::configure_codec_api(api, bitrate_bps, fps);
        }

        Self::negotiate_types(
            &transform,
            in_stream_id,
            out_stream_id,
            width,
            height,
            bitrate_bps,
            fps,
        )?;

        // SAFETY: `out_stream_id` was negotiated above.
        let out_info = unsafe { transform.GetOutputStreamInfo(out_stream_id) }
            .map_err(|e| CoreError::ScreenCodec(format!("GetOutputStreamInfo: {e}")))?;
        let out_provides_samples =
            (out_info.dwFlags & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32)) != 0;
        let default_buf = (width * height * 3 / 2).max(64 * 1024) as u32;
        let out_buf_size = out_info.cbSize.max(default_buf);

        // SAFETY: Transition the MFT to streaming state.
        unsafe {
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(|e| CoreError::ScreenCodec(format!("MFT begin streaming: {e}")))?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(|e| CoreError::ScreenCodec(format!("MFT start stream: {e}")))?;
        }

        Ok(Self {
            transform,
            codec_api,
            event_gen,
            in_stream_id,
            out_stream_id,
            out_provides_samples,
            out_buf_size,
            width,
            height,
            fps: fps.max(1),
            bitrate_bps,
            pts_100ns: 0,
            pending_need_input: 0,
            cached_sps: Vec::new(),
            cached_pps: Vec::new(),
            mf_started: false,
        })
    }

    fn unlock_if_async(transform: &IMFTransform) -> Result<bool, CoreError> {
        // SAFETY: `GetAttributes` returns the MFT's attribute store if supported.
        let Ok(attrs) = (unsafe { transform.GetAttributes() }) else {
            return Ok(false);
        };
        // SAFETY: Reading `MF_TRANSFORM_ASYNC` from a valid `IMFAttributes`.
        let async_flag = unsafe { attrs.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0);
        if async_flag != 0 {
            // SAFETY: Setting `MF_TRANSFORM_ASYNC_UNLOCK` enables async MFT calls.
            unsafe { attrs.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }
                .map_err(|e| CoreError::ScreenCodec(format!("MF_TRANSFORM_ASYNC_UNLOCK: {e}")))?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn query_stream_ids(transform: &IMFTransform) -> (u32, u32) {
        let mut in_ids = [0u32; 1];
        let mut out_ids = [0u32; 1];
        // SAFETY: Single-element stack slices for single-stream encoder MFTs;
        // `E_NOTIMPL` means fixed stream IDs (0, 0).
        match unsafe { transform.GetStreamIDs(&mut in_ids, &mut out_ids) } {
            Ok(()) => (in_ids[0], out_ids[0]),
            Err(_) => (0, 0),
        }
    }

    fn configure_codec_api(api: &ICodecAPI, bitrate_bps: u32, fps: u32) {
        let gop = fps.saturating_mul(10).max(120);
        for mode in [
            eAVEncCommonRateControlMode_LowDelayVBR.0 as u32,
            eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32,
            eAVEncCommonRateControlMode_CBR.0 as u32,
        ] {
            let var = variant_u32(mode);
            // SAFETY: `CODECAPI_AVEncCommonRateControlMode` and stack `VARIANT` are valid.
            if unsafe { api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &var) }.is_ok() {
                break;
            }
        }
        let settings = [
            (&CODECAPI_AVEncCommonMeanBitRate, variant_u32(bitrate_bps)),
            (&CODECAPI_AVEncCommonLowLatency, variant_bool(true)),
            (&CODECAPI_AVEncH264CABACEnable, variant_bool(false)),
            (&CODECAPI_AVEncMPVDefaultBPictureCount, variant_u32(0)),
            (&CODECAPI_AVEncMPVGOPSize, variant_u32(gop)),
        ];
        for (guid, var) in settings {
            // SAFETY: `guid` and `var` point to valid stack locals for the call duration.
            let _ = unsafe { api.SetValue(guid, &var) };
        }
    }

    fn build_h264_output_type(
        width: usize,
        height: usize,
        bitrate_bps: u32,
        fps: u32,
        with_baseline_profile: bool,
    ) -> Result<IMFMediaType, CoreError> {
        // SAFETY: `MFCreateMediaType` allocates a fresh COM `IMFMediaType`.
        let mt = unsafe { MFCreateMediaType() }
            .map_err(|e| CoreError::ScreenCodec(format!("MFCreateMediaType out: {e}")))?;
        let attrs: &IMFAttributes = &mt;
        // SAFETY: Valid pointers to static GUIDs and scalar values.
        unsafe {
            attrs
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| CoreError::ScreenCodec(format!("out major type: {e}")))?;
            attrs
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .map_err(|e| CoreError::ScreenCodec(format!("out subtype: {e}")))?;
            attrs
                .SetUINT32(&MF_MT_AVG_BITRATE, bitrate_bps)
                .map_err(|e| CoreError::ScreenCodec(format!("out bitrate: {e}")))?;
            attrs
                .SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    pack_u32_pair(width as u32, height as u32),
                )
                .map_err(|e| CoreError::ScreenCodec(format!("out frame size: {e}")))?;
            attrs
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))
                .map_err(|e| CoreError::ScreenCodec(format!("out frame rate: {e}")))?;
            attrs
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                .map_err(|e| CoreError::ScreenCodec(format!("out par: {e}")))?;
            attrs
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| CoreError::ScreenCodec(format!("out interlace: {e}")))?;
            if with_baseline_profile {
                let _ = attrs.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Base.0 as u32);
            }
        }
        Ok(mt)
    }

    fn build_nv12_input_type(
        width: usize,
        height: usize,
        fps: u32,
    ) -> Result<IMFMediaType, CoreError> {
        // SAFETY: `MFCreateMediaType` allocates a fresh COM `IMFMediaType`.
        let mt = unsafe { MFCreateMediaType() }
            .map_err(|e| CoreError::ScreenCodec(format!("MFCreateMediaType in: {e}")))?;
        let attrs: &IMFAttributes = &mt;
        // SAFETY: Valid pointers to static GUIDs and scalar values.
        unsafe {
            attrs
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(|e| CoreError::ScreenCodec(format!("in major type: {e}")))?;
            attrs
                .SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)
                .map_err(|e| CoreError::ScreenCodec(format!("in subtype: {e}")))?;
            attrs
                .SetUINT64(
                    &MF_MT_FRAME_SIZE,
                    pack_u32_pair(width as u32, height as u32),
                )
                .map_err(|e| CoreError::ScreenCodec(format!("in frame size: {e}")))?;
            attrs
                .SetUINT64(&MF_MT_FRAME_RATE, pack_u32_pair(fps.max(1), 1))
                .map_err(|e| CoreError::ScreenCodec(format!("in frame rate: {e}")))?;
            attrs
                .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack_u32_pair(1, 1))
                .map_err(|e| CoreError::ScreenCodec(format!("in par: {e}")))?;
            attrs
                .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .map_err(|e| CoreError::ScreenCodec(format!("in interlace: {e}")))?;
        }
        Ok(mt)
    }

    fn negotiate_types(
        transform: &IMFTransform,
        in_stream_id: u32,
        out_stream_id: u32,
        width: usize,
        height: usize,
        bitrate_bps: u32,
        fps: u32,
    ) -> Result<(), CoreError> {
        // Video encoders require output type to be set before input type.
        let out_base = Self::build_h264_output_type(width, height, bitrate_bps, fps, true)?;
        // SAFETY: Setting negotiated output media type on valid `IMFTransform`.
        let out_res = unsafe { transform.SetOutputType(out_stream_id, &out_base, 0) };
        if let Err(first_err) = out_res {
            let out_any = Self::build_h264_output_type(width, height, bitrate_bps, fps, false)?;
            // SAFETY: Fallback attempt without explicit profile constraint.
            unsafe { transform.SetOutputType(out_stream_id, &out_any, 0) }.map_err(|e| {
                CoreError::ScreenCodec(format!("SetOutputType H264: {first_err}; retry: {e}"))
            })?;
        }

        let in_nv12 = Self::build_nv12_input_type(width, height, fps)?;
        // SAFETY: Setting NV12 input media type on valid `IMFTransform`.
        unsafe { transform.SetInputType(in_stream_id, &in_nv12, 0) }
            .map_err(|e| CoreError::ScreenCodec(format!("SetInputType NV12: {e}")))?;
        Ok(())
    }

    pub(crate) fn reconfigure(&mut self, bitrate_bps: u32, fps: u32) {
        self.bitrate_bps = bitrate_bps;
        self.fps = fps.max(1);
        if let Some(api) = self.codec_api.as_ref() {
            let mean = variant_u32(bitrate_bps);
            let gop = variant_u32(self.fps.saturating_mul(10).max(120));
            // SAFETY: `CODECAPI_*` GUIDs and stack `VARIANT` values are valid.
            unsafe {
                let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &mean);
                let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &gop);
            }
        }
    }

    pub(crate) fn encode(&mut self, nv12: &[u8], force_idr: bool) -> Result<Vec<u8>, CoreError> {
        let expected_nv12 = self.width * self.height * 3 / 2;
        if nv12.len() != expected_nv12 {
            return Err(CoreError::ScreenCodec(format!(
                "wmf nv12 len {} != expected {expected_nv12}",
                nv12.len()
            )));
        }

        let in_sample = self.create_input_sample(nv12)?;

        if force_idr {
            if let Some(api) = self.codec_api.as_ref() {
                let var = variant_u32(1);
                // SAFETY: Valid GUID and stack `VARIANT`.
                let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &var) };
            }
        }

        if self.event_gen.is_some() {
            self.encode_async(&in_sample)
        } else {
            self.encode_sync(&in_sample)
        }
    }

    fn create_input_sample(&mut self, nv12: &[u8]) -> Result<IMFSample, CoreError> {
        // SAFETY: Allocate MF memory buffer of exact NV12 byte length.
        let buf: IMFMediaBuffer = unsafe { MFCreateMemoryBuffer(nv12.len() as u32) }
            .map_err(|e| CoreError::ScreenCodec(format!("MFCreateMemoryBuffer: {e}")))?;

        let mut dst_ptr: *mut u8 = std::ptr::null_mut();
        let mut max_len: u32 = 0;
        // SAFETY: Lock buffer, copy NV12 bytes into valid slice up to `max_len`, unlock.
        unsafe {
            buf.Lock(&mut dst_ptr, Some(&mut max_len), None)
                .map_err(|e| CoreError::ScreenCodec(format!("IMFMediaBuffer::Lock: {e}")))?;
            let copy_len = nv12.len().min(max_len as usize);
            std::ptr::copy_nonoverlapping(nv12.as_ptr(), dst_ptr, copy_len);
            let unlock_res = buf.Unlock();
            if let Err(e) = unlock_res {
                return Err(CoreError::ScreenCodec(format!(
                    "IMFMediaBuffer::Unlock: {e}"
                )));
            }
            buf.SetCurrentLength(copy_len as u32)
                .map_err(|e| CoreError::ScreenCodec(format!("SetCurrentLength: {e}")))?;
        }

        // SAFETY: Create sample, attach buffer, and stamp monotonic PTS + duration.
        let sample = unsafe { MFCreateSample() }
            .map_err(|e| CoreError::ScreenCodec(format!("MFCreateSample: {e}")))?;
        let dur = frame_duration_100ns(self.fps);
        unsafe {
            sample
                .AddBuffer(&buf)
                .map_err(|e| CoreError::ScreenCodec(format!("AddBuffer: {e}")))?;
            sample
                .SetSampleTime(self.pts_100ns)
                .map_err(|e| CoreError::ScreenCodec(format!("SetSampleTime: {e}")))?;
            sample
                .SetSampleDuration(dur)
                .map_err(|e| CoreError::ScreenCodec(format!("SetSampleDuration: {e}")))?;
        }
        self.pts_100ns = self.pts_100ns.saturating_add(dur);
        Ok(sample)
    }

    fn encode_sync(&mut self, in_sample: &IMFSample) -> Result<Vec<u8>, CoreError> {
        // SAFETY: Feed input sample to synchronous MFT.
        unsafe { self.transform.ProcessInput(self.in_stream_id, in_sample, 0) }
            .map_err(|e| CoreError::ScreenCodec(format!("MFT ProcessInput: {e}")))?;

        let mut out_bytes = Vec::new();
        while let Some(chunk) = self.pull_one_output()? {
            out_bytes.extend_from_slice(&chunk);
        }
        if out_bytes.is_empty() {
            return Err(CoreError::ScreenCodec(
                "wmf sync MFT produced no output bytes".into(),
            ));
        }
        Ok(self.normalize_annex_b_and_cache_params(&out_bytes))
    }

    fn encode_async(&mut self, in_sample: &IMFSample) -> Result<Vec<u8>, CoreError> {
        let deadline = Instant::now() + ASYNC_EVENT_TIMEOUT;
        let mut pre_output = Vec::new();

        while self.pending_need_input == 0 {
            match self.poll_event_nonblocking()? {
                Some(ty) if ty == METransformNeedInput.0 as u32 => {
                    self.pending_need_input += 1;
                }
                Some(ty) if ty == METransformHaveOutput.0 as u32 => {
                    if let Some(chunk) = self.pull_one_output()? {
                        pre_output.extend_from_slice(&chunk);
                    }
                }
                Some(_) => {}
                None => {
                    if Instant::now() >= deadline {
                        return Err(CoreError::ScreenCodec(
                            "wmf async MFT timed out waiting for METransformNeedInput".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        // SAFETY: `METransformNeedInput` token acquired above.
        unsafe { self.transform.ProcessInput(self.in_stream_id, in_sample, 0) }
            .map_err(|e| CoreError::ScreenCodec(format!("async MFT ProcessInput: {e}")))?;
        self.pending_need_input = self.pending_need_input.saturating_sub(1);

        let mut out_bytes = pre_output;
        let out_deadline = Instant::now() + ASYNC_EVENT_TIMEOUT;
        loop {
            match self.poll_event_nonblocking()? {
                Some(ty) if ty == METransformHaveOutput.0 as u32 => {
                    if let Some(chunk) = self.pull_one_output()? {
                        out_bytes.extend_from_slice(&chunk);
                    }
                    // Drain any immediately queued additional output events without waiting.
                    while let Some(next_ty) = self.poll_event_nonblocking()? {
                        if next_ty == METransformHaveOutput.0 as u32 {
                            if let Some(chunk) = self.pull_one_output()? {
                                out_bytes.extend_from_slice(&chunk);
                            }
                        } else if next_ty == METransformNeedInput.0 as u32 {
                            self.pending_need_input += 1;
                        }
                    }
                    if !out_bytes.is_empty() {
                        break;
                    }
                }
                Some(ty) if ty == METransformNeedInput.0 as u32 => {
                    self.pending_need_input += 1;
                }
                Some(_) => {}
                None => {
                    if !out_bytes.is_empty() {
                        break;
                    }
                    if Instant::now() >= out_deadline {
                        return Err(CoreError::ScreenCodec(
                            "wmf async MFT timed out waiting for METransformHaveOutput".into(),
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }

        Ok(self.normalize_annex_b_and_cache_params(&out_bytes))
    }

    fn poll_event_nonblocking(&self) -> Result<Option<u32>, CoreError> {
        let Some(gen) = self.event_gen.as_ref() else {
            return Ok(None);
        };
        // SAFETY: Non-blocking `GetEvent(MF_EVENT_FLAG_NO_WAIT)` on async MFT.
        match unsafe { gen.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(ev) => {
                // SAFETY: Reading event type from valid `IMFMediaEvent`.
                let ty = unsafe { ev.GetType() }
                    .map_err(|e| CoreError::ScreenCodec(format!("IMFMediaEvent::GetType: {e}")))?;
                Ok(Some(ty))
            }
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => Ok(None),
            Err(e) => Err(CoreError::ScreenCodec(format!("MFT GetEvent: {e}"))),
        }
    }

    fn pull_one_output(&self) -> Result<Option<Vec<u8>>, CoreError> {
        loop {
            let mut out_buf = MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: self.out_stream_id,
                pSample: ManuallyDrop::new(None),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            };
            if !self.out_provides_samples {
                // SAFETY: Create caller-owned sample when MFT doesn't provide output samples.
                let sample = unsafe { MFCreateSample() }
                    .map_err(|e| CoreError::ScreenCodec(format!("MFCreateSample out: {e}")))?;
                let buf = unsafe { MFCreateMemoryBuffer(self.out_buf_size) }.map_err(|e| {
                    CoreError::ScreenCodec(format!("MFCreateMemoryBuffer out: {e}"))
                })?;
                unsafe { sample.AddBuffer(&buf) }
                    .map_err(|e| CoreError::ScreenCodec(format!("AddBuffer out: {e}")))?;
                out_buf.pSample = ManuallyDrop::new(Some(sample));
            }

            let mut status: u32 = 0;
            // SAFETY: Single output buffer for single output stream; `ManuallyDrop` fields
            // are always taken below so COM references cannot leak.
            let res = unsafe {
                self.transform
                    .ProcessOutput(0, std::slice::from_mut(&mut out_buf), &mut status)
            };
            let sample = unsafe { ManuallyDrop::take(&mut out_buf.pSample) };
            let _events = unsafe { ManuallyDrop::take(&mut out_buf.pEvents) };

            match res {
                Ok(()) => {
                    let Some(sample) = sample else {
                        return Ok(None);
                    };
                    let bytes = Self::read_sample_bytes(&sample)?;
                    return Ok(Some(bytes));
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => {
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // Re-negotiate output format on stream change and retry.
                    // SAFETY: Output stream type index 0 is the driver's preferred H.264 type.
                    let new_out =
                        unsafe { self.transform.GetOutputAvailableType(self.out_stream_id, 0) }
                            .map_err(|err| {
                                CoreError::ScreenCodec(format!(
                                    "GetOutputAvailableType on change: {err}"
                                ))
                            })?;
                    unsafe {
                        self.transform
                            .SetOutputType(self.out_stream_id, &new_out, 0)
                    }
                    .map_err(|err| {
                        CoreError::ScreenCodec(format!("SetOutputType on change: {err}"))
                    })?;
                    continue;
                }
                Err(e) => {
                    return Err(CoreError::ScreenCodec(format!("MFT ProcessOutput: {e}")));
                }
            }
        }
    }

    fn read_sample_bytes(sample: &IMFSample) -> Result<Vec<u8>, CoreError> {
        // SAFETY: `ConvertToContiguousBuffer` returns a single `IMFMediaBuffer` holding
        // the full encoded access unit.
        let buf = unsafe { sample.ConvertToContiguousBuffer() }
            .map_err(|e| CoreError::ScreenCodec(format!("ConvertToContiguousBuffer: {e}")))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        let mut cur_len: u32 = 0;
        // SAFETY: Lock output buffer, copy `cur_len` bytes, then unlock.
        unsafe {
            buf.Lock(&mut ptr, None, Some(&mut cur_len))
                .map_err(|e| CoreError::ScreenCodec(format!("out buffer Lock: {e}")))?;
            let slice = if cur_len == 0 || ptr.is_null() {
                &[][..]
            } else {
                std::slice::from_raw_parts(ptr, cur_len as usize)
            };
            let out = slice.to_vec();
            let _ = buf.Unlock();
            Ok(out)
        }
    }

    fn normalize_annex_b_and_cache_params(&mut self, data: &[u8]) -> Vec<u8> {
        let mut has_sps = false;
        let mut has_pps = false;
        let mut has_idr = false;

        let mut i = 0usize;
        while i + 3 <= data.len() {
            let start = if i + 4 <= data.len() && data[i..i + 4] == [0, 0, 0, 1] {
                i + 4
            } else if data[i..i + 3] == [0, 0, 1] {
                i + 3
            } else {
                i += 1;
                continue;
            };
            if start >= data.len() {
                break;
            }
            let mut end = start + 1;
            while end + 3 <= data.len() {
                if data[end..end + 3] == [0, 0, 1]
                    || (end + 4 <= data.len() && data[end..end + 4] == [0, 0, 0, 1])
                {
                    break;
                }
                end += 1;
            }
            if end + 3 > data.len() {
                end = data.len();
            }
            let nalu = &data[start..end];
            if !nalu.is_empty() {
                match nalu[0] & 0x1F {
                    7 => {
                        has_sps = true;
                        self.cached_sps.clear();
                        self.cached_sps.extend_from_slice(nalu);
                    }
                    8 => {
                        has_pps = true;
                        self.cached_pps.clear();
                        self.cached_pps.extend_from_slice(nalu);
                    }
                    5 => {
                        has_idr = true;
                    }
                    _ => {}
                }
            }
            i = end;
        }

        if has_idr
            && (!has_sps || !has_pps)
            && !self.cached_sps.is_empty()
            && !self.cached_pps.is_empty()
        {
            let mut out =
                Vec::with_capacity(8 + self.cached_sps.len() + self.cached_pps.len() + data.len());
            if !has_sps {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(&self.cached_sps);
            }
            if !has_pps {
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(&self.cached_pps);
            }
            out.extend_from_slice(data);
            out
        } else {
            data.to_vec()
        }
    }
}

impl Drop for WmfH264Encoder {
    fn drop(&mut self) {
        // SAFETY: Best-effort flush/EOS before releasing the COM `IMFTransform` and
        // matching `MFShutdown` for the `MFStartup` called in `new`.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if self.mf_started {
                let _ = MFShutdown();
            }
        }
    }
}
