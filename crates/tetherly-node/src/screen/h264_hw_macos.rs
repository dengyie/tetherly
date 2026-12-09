// SPDX-License-Identifier: Apache-2.0 OR MIT
//! macOS VideoToolbox hardware H.264 encoder.
//!
//! Pure C FFI against `VideoToolbox`, `CoreMedia`, `CoreVideo`, and
//! `CoreFoundation` frameworks (zero extra Rust crates). Encodes tightly packed
//! BGRA8 frames via `CVPixelBuffer` and converts AVCC NALUs + `CMFormatDescription`
//! SPS/PPS parameter sets to Annex-B via [`super::avcc_to_annex_b`].

use std::ffi::c_void;
use std::sync::Mutex;

use tetherly_core::CoreError;

type OSStatus = i32;
type CVReturn = i32;
type CFIndex = isize;
type Boolean = u8;

type CFAllocatorRef = *const c_void;
type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type CFNumberRef = *const c_void;
type CFBooleanRef = *const c_void;

type VTCompressionSessionRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;
type CVImageBufferRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type CMFormatDescriptionRef = *const c_void;
type CMBlockBufferRef = *mut c_void;

type VTCompressionOutputCallback = unsafe extern "C" fn(
    output_callback_refcon: *mut c_void,
    source_frame_refcon: *mut c_void,
    status: OSStatus,
    info_flags: u32,
    sample_buffer: CMSampleBufferRef,
);

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const CM_TIME_INVALID: CMTime = CMTime {
    value: 0,
    timescale: 0,
    flags: 0,
    epoch: 0,
};

const K_CM_TIME_FLAGS_VALID: u32 = 1;
const K_CM_VIDEO_CODEC_TYPE_H264: u32 = u32::from_be_bytes(*b"avc1");
const K_CV_PIXEL_FORMAT_TYPE_32BGRA: u32 = u32::from_be_bytes(*b"BGRA");
const K_CF_NUMBER_SINT32_TYPE: CFIndex = 3;
const K_CF_NUMBER_FLOAT64_TYPE: CFIndex = 6;

#[link(name = "CoreFoundation", kind = "framework")]
extern "C" {
    static kCFAllocatorDefault: CFAllocatorRef;
    static kCFBooleanTrue: CFBooleanRef;
    static kCFBooleanFalse: CFBooleanRef;
    static kCFTypeDictionaryKeyCallBacks: u8;
    static kCFTypeDictionaryValueCallBacks: u8;

    fn CFRelease(cf: CFTypeRef);
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: CFIndex,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(the_dict: CFDictionaryRef, key: *const c_void) -> *const c_void;
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: CFIndex,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFArrayGetCount(the_array: CFArrayRef) -> CFIndex;
    fn CFArrayGetValueAtIndex(the_array: CFArrayRef, idx: CFIndex) -> *const c_void;
    fn CFBooleanGetValue(boolean: CFBooleanRef) -> Boolean;
}

#[link(name = "CoreVideo", kind = "framework")]
extern "C" {
    fn CVPixelBufferCreate(
        allocator: CFAllocatorRef,
        width: usize,
        height: usize,
        pixel_format_type: u32,
        pixel_buffer_attributes: CFDictionaryRef,
        pixel_buffer_out: *mut CVPixelBufferRef,
    ) -> CVReturn;
    fn CVPixelBufferLockBaseAddress(pixel_buffer: CVPixelBufferRef, lock_flags: u64) -> CVReturn;
    fn CVPixelBufferUnlockBaseAddress(
        pixel_buffer: CVPixelBufferRef,
        unlock_flags: u64,
    ) -> CVReturn;
    fn CVPixelBufferGetBaseAddress(pixel_buffer: CVPixelBufferRef) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferRelease(pixel_buffer: CVPixelBufferRef);
}

#[link(name = "CoreMedia", kind = "framework")]
extern "C" {
    static kCMSampleAttachmentKey_NotSync: CFStringRef;

    fn CMSampleBufferGetFormatDescription(sbuf: CMSampleBufferRef) -> CMFormatDescriptionRef;
    fn CMSampleBufferGetDataBuffer(sbuf: CMSampleBufferRef) -> CMBlockBufferRef;
    fn CMSampleBufferGetSampleAttachmentsArray(
        sbuf: CMSampleBufferRef,
        create_if_necessary: Boolean,
    ) -> CFArrayRef;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        video_desc: CMFormatDescriptionRef,
        parameter_set_index: usize,
        parameter_set_pointer_out: *mut *const u8,
        parameter_set_size_out: *mut usize,
        parameter_set_count_out: *mut usize,
        nal_unit_header_length_out: *mut i32,
    ) -> OSStatus;
    fn CMBlockBufferGetDataLength(the_buffer: CMBlockBufferRef) -> usize;
    fn CMBlockBufferCopyDataBytes(
        the_source_buffer: CMBlockBufferRef,
        offset_to_data: usize,
        data_length: usize,
        destination: *mut u8,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
extern "C" {
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTProfileLevel_H264_Baseline_AutoLevel: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CFStringRef;

    fn VTCompressionSessionCreate(
        allocator: CFAllocatorRef,
        width: i32,
        height: i32,
        codec_type: u32,
        encoder_specification: CFDictionaryRef,
        source_image_buffer_attributes: CFDictionaryRef,
        compressed_data_allocator: CFAllocatorRef,
        output_callback: VTCompressionOutputCallback,
        output_callback_refcon: *mut c_void,
        compression_session_out: *mut VTCompressionSessionRef,
    ) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: VTCompressionSessionRef) -> OSStatus;
    fn VTCompressionSessionEncodeFrame(
        session: VTCompressionSessionRef,
        image_buffer: CVImageBufferRef,
        presentation_timestamp: CMTime,
        duration: CMTime,
        frame_properties: CFDictionaryRef,
        source_frame_refcon: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(
        session: VTCompressionSessionRef,
        complete_until_pts: CMTime,
    ) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: VTCompressionSessionRef);
    fn VTSessionSetProperty(
        session: VTCompressionSessionRef,
        property_key: CFStringRef,
        property_value: CFTypeRef,
    ) -> OSStatus;
}

struct CfOwned(CFTypeRef);

impl Drop for CfOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `CfOwned` owns one retain count from a `Create`/`Retain` call.
            unsafe { CFRelease(self.0) };
        }
    }
}

struct PixelBufferOwned(CVPixelBufferRef);

impl Drop for PixelBufferOwned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: Releases the `CVPixelBufferCreate` reference.
            unsafe { CVPixelBufferRelease(self.0) };
        }
    }
}

struct CallbackState {
    result: Mutex<Option<Result<Vec<u8>, CoreError>>>,
}

unsafe extern "C" fn vt_output_callback(
    output_callback_refcon: *mut c_void,
    _source_frame_refcon: *mut c_void,
    status: OSStatus,
    _info_flags: u32,
    sample_buffer: CMSampleBufferRef,
) {
    if output_callback_refcon.is_null() {
        return;
    }
    // SAFETY: `output_callback_refcon` points to the heap-allocated `CallbackState`
    // owned by `VtH264Encoder`, which invalidates and releases the session before
    // dropping `CallbackState`.
    let state = unsafe { &*(output_callback_refcon as *const CallbackState) };

    if status != 0 {
        *state.result.lock().expect("vt callback lock") = Some(Err(CoreError::ScreenCodec(
            format!("VideoToolbox encode callback status {status}"),
        )));
        return;
    }
    if sample_buffer.is_null() {
        *state.result.lock().expect("vt callback lock") = Some(Err(CoreError::ScreenCodec(
            "VideoToolbox callback returned null CMSampleBuffer".into(),
        )));
        return;
    }

    // SAFETY: `sample_buffer` is a valid non-null `CMSampleBufferRef` for the duration
    // of this synchronous/flushed callback.
    let encoded = unsafe { extract_annex_b_from_sample_buffer(sample_buffer) };
    *state.result.lock().expect("vt callback lock") = Some(encoded);
}

unsafe fn extract_annex_b_from_sample_buffer(
    sample_buffer: CMSampleBufferRef,
) -> Result<Vec<u8>, CoreError> {
    // SAFETY: Caller guarantees `sample_buffer` is valid.
    let attachments = unsafe { CMSampleBufferGetSampleAttachmentsArray(sample_buffer, 0) };
    let is_keyframe = if !attachments.is_null() && unsafe { CFArrayGetCount(attachments) } > 0 {
        let dict = unsafe { CFArrayGetValueAtIndex(attachments, 0) } as CFDictionaryRef;
        if dict.is_null() {
            true
        } else {
            let not_sync = unsafe { CFDictionaryGetValue(dict, kCMSampleAttachmentKey_NotSync) }
                as CFBooleanRef;
            not_sync.is_null() || unsafe { CFBooleanGetValue(not_sync) } == 0
        }
    } else {
        true
    };

    let mut nal_len_size: usize = 4;
    let mut param_sets: Vec<&[u8]> = Vec::new();
    let fmt = unsafe { CMSampleBufferGetFormatDescription(sample_buffer) };
    if !fmt.is_null() {
        let mut ptr: *const u8 = std::ptr::null();
        let mut size: usize = 0;
        let mut count: usize = 0;
        let mut hdr_len: i32 = 4;
        let st = unsafe {
            CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                fmt,
                0,
                &mut ptr,
                &mut size,
                &mut count,
                &mut hdr_len,
            )
        };
        if st == 0 {
            if hdr_len > 0 && hdr_len <= 4 {
                nal_len_size = hdr_len as usize;
            }
            if !ptr.is_null() && size > 0 {
                param_sets.push(unsafe { std::slice::from_raw_parts(ptr, size) });
            }
            for idx in 1..count {
                let mut p_ptr: *const u8 = std::ptr::null();
                let mut p_size: usize = 0;
                let st_i = unsafe {
                    CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
                        fmt,
                        idx,
                        &mut p_ptr,
                        &mut p_size,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if st_i == 0 && !p_ptr.is_null() && p_size > 0 {
                    param_sets.push(unsafe { std::slice::from_raw_parts(p_ptr, p_size) });
                }
            }
        }
    }

    let block = unsafe { CMSampleBufferGetDataBuffer(sample_buffer) };
    if block.is_null() {
        return Err(CoreError::ScreenCodec(
            "VideoToolbox sample buffer has null CMBlockBuffer".into(),
        ));
    }
    let avcc_len = unsafe { CMBlockBufferGetDataLength(block) };
    if avcc_len == 0 {
        return Err(CoreError::ScreenCodec(
            "VideoToolbox emitted empty CMBlockBuffer".into(),
        ));
    }
    let mut avcc = vec![0u8; avcc_len];
    let copy_st = unsafe { CMBlockBufferCopyDataBytes(block, 0, avcc_len, avcc.as_mut_ptr()) };
    if copy_st != 0 {
        return Err(CoreError::ScreenCodec(format!(
            "CMBlockBufferCopyDataBytes failed: {copy_st}"
        )));
    }

    let annex_b = super::avcc_to_annex_b(&avcc, nal_len_size, &param_sets, is_keyframe);
    if annex_b.is_empty() {
        return Err(CoreError::ScreenCodec(
            "VideoToolbox avcc_to_annex_b produced empty packet".into(),
        ));
    }
    Ok(annex_b)
}

fn cf_number_i32(val: i32) -> Result<CfOwned, CoreError> {
    // SAFETY: `val` is a valid stack `i32` for `CFNumberCreate`.
    let num = unsafe {
        CFNumberCreate(
            kCFAllocatorDefault,
            K_CF_NUMBER_SINT32_TYPE,
            (&val as *const i32).cast(),
        )
    };
    if num.is_null() {
        return Err(CoreError::ScreenCodec("CFNumberCreate(i32) failed".into()));
    }
    Ok(CfOwned(num))
}

fn cf_number_f64(val: f64) -> Result<CfOwned, CoreError> {
    // SAFETY: `val` is a valid stack `f64` for `CFNumberCreate`.
    let num = unsafe {
        CFNumberCreate(
            kCFAllocatorDefault,
            K_CF_NUMBER_FLOAT64_TYPE,
            (&val as *const f64).cast(),
        )
    };
    if num.is_null() {
        return Err(CoreError::ScreenCodec("CFNumberCreate(f64) failed".into()));
    }
    Ok(CfOwned(num))
}

fn cf_single_entry_dict(key: CFStringRef, val: CFTypeRef) -> Result<CfOwned, CoreError> {
    let keys = [key];
    let vals = [val];
    // SAFETY: `keys` and `vals` have length 1; standard CF type dictionary callbacks.
    let dict = unsafe {
        CFDictionaryCreate(
            kCFAllocatorDefault,
            keys.as_ptr(),
            vals.as_ptr(),
            1,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast(),
        )
    };
    if dict.is_null() {
        return Err(CoreError::ScreenCodec("CFDictionaryCreate failed".into()));
    }
    Ok(CfOwned(dict))
}

pub(crate) struct VtH264Encoder {
    session: VTCompressionSessionRef,
    callback_state: Box<CallbackState>,
    width: usize,
    height: usize,
    fps: u32,
    frame_idx: i64,
}

// SAFETY: `VtH264Encoder` is exclusively guarded by `H264Codec`'s `Mutex`, and
// `VTCompressionSessionRef` supports synchronized cross-thread calls.
unsafe impl Send for VtH264Encoder {}

impl VtH264Encoder {
    pub(crate) fn new(
        width: usize,
        height: usize,
        bitrate_bps: u32,
        fps: u32,
    ) -> Result<Self, CoreError> {
        if width == 0 || height == 0 {
            return Err(CoreError::ScreenCodec(format!(
                "videotoolbox requires non-zero dimensions, got {width}x{height}"
            )));
        }

        let mut callback_state = Box::new(CallbackState {
            result: Mutex::new(None),
        });
        let refcon: *mut c_void = (&mut *callback_state as *mut CallbackState).cast();

        // SAFETY: `kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder`
        // and `kCFBooleanTrue` are valid framework constants.
        let encoder_spec = unsafe {
            cf_single_entry_dict(
                kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
                kCFBooleanTrue,
            )?
        };

        let mut session: VTCompressionSessionRef = std::ptr::null_mut();
        // SAFETY: Creates a VideoToolbox H.264 compression session with `callback_state`
        // pinned in a `Box` and invalidated before `Box` drops.
        let st = unsafe {
            VTCompressionSessionCreate(
                kCFAllocatorDefault,
                width as i32,
                height as i32,
                K_CM_VIDEO_CODEC_TYPE_H264,
                encoder_spec.0,
                std::ptr::null(),
                kCFAllocatorDefault,
                vt_output_callback,
                refcon,
                &mut session,
            )
        };
        if st != 0 || session.is_null() {
            return Err(CoreError::ScreenCodec(format!(
                "VTCompressionSessionCreate failed: {st}"
            )));
        }

        let enc = Self {
            session,
            callback_state,
            width,
            height,
            fps: fps.max(1),
            frame_idx: 0,
        };

        enc.configure_session(bitrate_bps, fps.max(1))?;

        // SAFETY: `enc.session` is valid.
        let prep_st = unsafe { VTCompressionSessionPrepareToEncodeFrames(enc.session) };
        if prep_st != 0 {
            return Err(CoreError::ScreenCodec(format!(
                "VTCompressionSessionPrepareToEncodeFrames failed: {prep_st}"
            )));
        }

        Ok(enc)
    }

    fn configure_session(&self, bitrate_bps: u32, fps: u32) -> Result<(), CoreError> {
        let bitrate_num = cf_number_i32(bitrate_bps.clamp(100_000, 50_000_000) as i32)?;
        let fps_num = cf_number_f64(fps.max(1) as f64)?;
        let gop_num = cf_number_i32(fps.saturating_mul(10).max(120) as i32)?;

        // SAFETY: `self.session` is valid and all CF keys/values are non-null retained objects.
        unsafe {
            let _ = VTSessionSetProperty(
                self.session,
                kVTCompressionPropertyKey_RealTime,
                kCFBooleanTrue,
            );
            let _ = VTSessionSetProperty(
                self.session,
                kVTCompressionPropertyKey_AllowFrameReordering,
                kCFBooleanFalse,
            );
            let _ = VTSessionSetProperty(
                self.session,
                kVTCompressionPropertyKey_ProfileLevel,
                kVTProfileLevel_H264_Baseline_AutoLevel,
            );
            let st_br = VTSessionSetProperty(
                self.session,
                kVTCompressionPropertyKey_AverageBitRate,
                bitrate_num.0,
            );
            if st_br != 0 {
                return Err(CoreError::ScreenCodec(format!(
                    "VTSessionSetProperty(AverageBitRate) failed: {st_br}"
                )));
            }
            let _ = VTSessionSetProperty(
                self.session,
                kVTCompressionPropertyKey_ExpectedFrameRate,
                fps_num.0,
            );
            let _ = VTSessionSetProperty(
                self.session,
                kVTCompressionPropertyKey_MaxKeyFrameInterval,
                gop_num.0,
            );
        }
        Ok(())
    }

    pub(crate) fn reconfigure(&mut self, bitrate_bps: u32, fps: u32) -> Result<(), CoreError> {
        self.fps = fps.max(1);
        self.configure_session(bitrate_bps, self.fps)
    }

    pub(crate) fn encode(&mut self, bgra: &[u8], force_idr: bool) -> Result<Vec<u8>, CoreError> {
        let expected = self.width * self.height * 4;
        if bgra.len() != expected {
            return Err(CoreError::ScreenCodec(format!(
                "videotoolbox bgra len {} != expected {expected}",
                bgra.len()
            )));
        }

        let mut pb: CVPixelBufferRef = std::ptr::null_mut();
        // SAFETY: Allocates a `CVPixelBuffer` of `kCVPixelFormatType_32BGRA`.
        let pb_st = unsafe {
            CVPixelBufferCreate(
                kCFAllocatorDefault,
                self.width,
                self.height,
                K_CV_PIXEL_FORMAT_TYPE_32BGRA,
                std::ptr::null(),
                &mut pb,
            )
        };
        if pb_st != 0 || pb.is_null() {
            return Err(CoreError::ScreenCodec(format!(
                "CVPixelBufferCreate failed: {pb_st}"
            )));
        }
        let pb_guard = PixelBufferOwned(pb);

        // SAFETY: Lock pixel buffer, copy tightly-packed BGRA rows respecting stride, unlock.
        unsafe {
            let lock_st = CVPixelBufferLockBaseAddress(pb_guard.0, 0);
            if lock_st != 0 {
                return Err(CoreError::ScreenCodec(format!(
                    "CVPixelBufferLockBaseAddress failed: {lock_st}"
                )));
            }
            let base = CVPixelBufferGetBaseAddress(pb_guard.0);
            let stride = CVPixelBufferGetBytesPerRow(pb_guard.0);
            let row_bytes = self.width * 4;
            if base.is_null() || stride < row_bytes {
                let _ = CVPixelBufferUnlockBaseAddress(pb_guard.0, 0);
                return Err(CoreError::ScreenCodec(
                    "invalid CVPixelBuffer base address or stride".into(),
                ));
            }
            for row in 0..self.height {
                std::ptr::copy_nonoverlapping(
                    bgra.as_ptr().add(row * row_bytes),
                    base.add(row * stride),
                    row_bytes,
                );
            }
            let _ = CVPixelBufferUnlockBaseAddress(pb_guard.0, 0);
        }

        let frame_props = if force_idr {
            // SAFETY: Valid VideoToolbox key and `kCFBooleanTrue`.
            Some(unsafe {
                cf_single_entry_dict(kVTEncodeFrameOptionKey_ForceKeyFrame, kCFBooleanTrue)?
            })
        } else {
            None
        };

        *self.callback_state.result.lock().expect("vt result lock") = None;

        let pts = CMTime {
            value: self.frame_idx,
            timescale: self.fps.max(1) as i32,
            flags: K_CM_TIME_FLAGS_VALID,
            epoch: 0,
        };
        let dur = CMTime {
            value: 1,
            timescale: self.fps.max(1) as i32,
            flags: K_CM_TIME_FLAGS_VALID,
            epoch: 0,
        };
        self.frame_idx += 1;

        let props_ref = frame_props
            .as_ref()
            .map_or(std::ptr::null(), |owned| owned.0);

        // SAFETY: `self.session` and `pb_guard.0` are valid; `CompleteFrames` flushes the
        // frame synchronously so `vt_output_callback` completes before this returns.
        let enc_st = unsafe {
            VTCompressionSessionEncodeFrame(
                self.session,
                pb_guard.0,
                pts,
                dur,
                props_ref,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if enc_st != 0 {
            return Err(CoreError::ScreenCodec(format!(
                "VTCompressionSessionEncodeFrame failed: {enc_st}"
            )));
        }

        let comp_st = unsafe { VTCompressionSessionCompleteFrames(self.session, CM_TIME_INVALID) };
        if comp_st != 0 {
            return Err(CoreError::ScreenCodec(format!(
                "VTCompressionSessionCompleteFrames failed: {comp_st}"
            )));
        }

        self.callback_state
            .result
            .lock()
            .expect("vt result lock")
            .take()
            .unwrap_or_else(|| {
                Err(CoreError::ScreenCodec(
                    "VideoToolbox produced no output frame".into(),
                ))
            })
    }
}

impl Drop for VtH264Encoder {
    fn drop(&mut self) {
        if !self.session.is_null() {
            // SAFETY: Invalidate and release the session before `callback_state` drops.
            unsafe {
                VTCompressionSessionInvalidate(self.session);
                CFRelease(self.session.cast());
            }
            self.session = std::ptr::null_mut();
        }
    }
}
