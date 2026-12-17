// SPDX-License-Identifier: Apache-2.0 OR MIT
//! AirPlay 2 sidecar manager & RFC 6184 H.264 RTP depacketizer.
//!
//! License isolation: AirPlay 2 sidecar binaries (`uxplay-mini` / `uxplay`,
//! GPL-3.0) are NEVER linked into `tetherly-node` or any workspace crate.
//! They run strictly as an optional, user-installed external OS process sending
//! unencrypted decoded H.264 RTP packets over loopback UDP (`127.0.0.1`).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tetherly_core::CoreError;
use tokio::io::AsyncReadExt;
use tokio::net::UdpSocket;
use tokio::process::Command;
use tokio::sync::watch;

const MAX_SPS_DIMENSION: u64 = 16_384;
const MAX_POC_CYCLE_LEN: u32 = 255;
const MAX_AU_BYTES: usize = 8 * 1024 * 1024;
const MAX_FU_BYTES: usize = 4 * 1024 * 1024;

/// Strip RBSP `0x00 0x00 0x03` emulation prevention bytes from a NAL payload
/// (excluding the 1-byte NAL header).
fn unescape_rbsp(nal_body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal_body.len());
    let mut zeros = 0u8;
    for &b in nal_body {
        if zeros >= 2 && b == 0x03 {
            zeros = 0;
            continue;
        }
        out.push(b);
        if b == 0x00 {
            zeros = zeros.saturating_add(1);
        } else {
            zeros = 0;
        }
    }
    out
}

/// MSB-first bit reader with unsigned/signed Exp-Golomb decoding.
struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> BitReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            byte_pos: 0,
            bit_pos: 0,
        }
    }

    fn read_bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.byte_pos)?;
        let bit = u32::from((byte >> (7 - self.bit_pos)) & 1);
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Some(bit)
    }

    fn read_bits(&mut self, n: u8) -> Option<u32> {
        if n == 0 {
            return Some(0);
        }
        if n > 32 {
            return None;
        }
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | self.read_bit()?;
        }
        Some(val)
    }

    fn skip_bits(&mut self, n: usize) -> Option<()> {
        let cur = self
            .byte_pos
            .checked_mul(8)?
            .checked_add(usize::from(self.bit_pos))?;
        let next = cur.checked_add(n)?;
        let total = self.data.len().checked_mul(8)?;
        if next > total {
            return None;
        }
        self.byte_pos = next / 8;
        self.bit_pos = (next % 8) as u8;
        Some(())
    }

    fn read_ue(&mut self) -> Option<u32> {
        let mut zeros = 0u32;
        while self.read_bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        if zeros == 0 {
            return Some(0);
        }
        let suffix = self.read_bits(zeros as u8)?;
        let val = ((1u64 << zeros) - 1) + u64::from(suffix);
        u32::try_from(val).ok()
    }

    fn read_se(&mut self) -> Option<i32> {
        let code = u64::from(self.read_ue()?);
        let mag = code.div_ceil(2);
        let signed = if code % 2 == 1 {
            mag as i64
        } else {
            -(mag as i64)
        };
        i32::try_from(signed).ok()
    }
}

fn skip_scaling_list(r: &mut BitReader<'_>, size: usize) -> Option<()> {
    let mut last_scale = 8i32;
    let mut next_scale = 8i32;
    for _ in 0..size {
        if next_scale != 0 {
            let delta_scale = r.read_se()?;
            next_scale = (last_scale + delta_scale + 256).rem_euclid(256);
        }
        if next_scale != 0 {
            last_scale = next_scale;
        }
    }
    Some(())
}

/// Parse cropped pixel `(width, height)` from a raw H.264 SPS NAL unit
/// (including the 1-byte NAL header, without Annex-B start code).
pub fn parse_sps_dimensions(sps_nal: &[u8]) -> Option<(u16, u16)> {
    let &nal_header = sps_nal.first()?;
    if (nal_header & 0x1F) != 7 {
        return None;
    }
    let rbsp = unescape_rbsp(&sps_nal[1..]);
    let mut r = BitReader::new(&rbsp);

    let profile_idc = r.read_bits(8)?;
    r.skip_bits(8)?; // constraint_set0..5_flag + reserved_zero_2bits
    let _level_idc = r.read_bits(8)?;
    let _seq_parameter_set_id = r.read_ue()?;

    let mut chroma_format_idc = 1u32;
    let mut separate_colour_plane_flag = 0u32;

    if matches!(
        profile_idc,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma_format_idc = r.read_ue()?;
        if chroma_format_idc == 3 {
            separate_colour_plane_flag = r.read_bit()?;
        }
        let _bit_depth_luma_minus8 = r.read_ue()?;
        let _bit_depth_chroma_minus8 = r.read_ue()?;
        let _qpprime_y_zero_transform_bypass_flag = r.read_bit()?;
        let seq_scaling_matrix_present_flag = r.read_bit()?;
        if seq_scaling_matrix_present_flag == 1 {
            let count = if chroma_format_idc != 3 { 8 } else { 12 };
            for i in 0..count {
                let present = r.read_bit()?;
                if present == 1 {
                    let size = if i < 6 { 16 } else { 64 };
                    skip_scaling_list(&mut r, size)?;
                }
            }
        }
    }

    let _log2_max_frame_num_minus4 = r.read_ue()?;
    let pic_order_cnt_type = r.read_ue()?;
    if pic_order_cnt_type == 0 {
        let _log2_max_pic_order_cnt_lsb_minus4 = r.read_ue()?;
    } else if pic_order_cnt_type == 1 {
        let _delta_pic_order_always_zero_flag = r.read_bit()?;
        let _offset_for_non_ref_pic = r.read_se()?;
        let _offset_for_top_to_bottom_field = r.read_se()?;
        let num_ref = r.read_ue()?;
        if num_ref > MAX_POC_CYCLE_LEN {
            return None;
        }
        for _ in 0..num_ref {
            let _offset_for_ref_frame = r.read_se()?;
        }
    }

    let _max_num_ref_frames = r.read_ue()?;
    let _gaps_in_frame_num_value_allowed_flag = r.read_bit()?;
    let pic_width_in_mbs_minus1 = r.read_ue()?;
    let pic_height_in_map_units_minus1 = r.read_ue()?;
    let frame_mbs_only_flag = r.read_bit()?;
    if frame_mbs_only_flag == 0 {
        let _mb_adaptive_frame_field_flag = r.read_bit()?;
    }
    let _direct_8x8_inference_flag = r.read_bit()?;
    let frame_cropping_flag = r.read_bit()?;

    let mut width = u64::from(pic_width_in_mbs_minus1)
        .checked_add(1)?
        .checked_mul(16)?;
    let mut height = u64::from(pic_height_in_map_units_minus1)
        .checked_add(1)?
        .checked_mul(16)?
        .checked_mul(2 - u64::from(frame_mbs_only_flag))?;

    if frame_cropping_flag == 1 {
        let crop_left = u64::from(r.read_ue()?);
        let crop_right = u64::from(r.read_ue()?);
        let crop_top = u64::from(r.read_ue()?);
        let crop_bottom = u64::from(r.read_ue()?);

        let chroma_array_type = if separate_colour_plane_flag == 0 {
            chroma_format_idc
        } else {
            0
        };
        let (crop_unit_x, crop_unit_y) = if chroma_array_type == 0 {
            (1u64, 2 - u64::from(frame_mbs_only_flag))
        } else {
            let sub_width_c = if chroma_format_idc == 3 { 1u64 } else { 2u64 };
            let sub_height_c = if chroma_format_idc == 1 { 2u64 } else { 1u64 };
            (
                sub_width_c,
                sub_height_c * (2 - u64::from(frame_mbs_only_flag)),
            )
        };

        let crop_h = crop_left
            .checked_add(crop_right)?
            .checked_mul(crop_unit_x)?;
        let crop_v = crop_top
            .checked_add(crop_bottom)?
            .checked_mul(crop_unit_y)?;
        width = width.checked_sub(crop_h)?;
        height = height.checked_sub(crop_v)?;
    }

    if width == 0 || height == 0 || width > MAX_SPS_DIMENSION || height > MAX_SPS_DIMENSION {
        return None;
    }

    Some((width as u16, height as u16))
}

/// Complete Annex-B H.264 access unit emitted by [`RtpH264Depacketizer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepacketizedAu {
    pub seq: u64,
    pub width: u16,
    pub height: u16,
    pub is_idr: bool,
    pub ts_us: u64,
    pub annex_b: Vec<u8>,
}

/// RFC 6184 H.264 RTP depacketizer supporting Single NAL (1..=23), STAP-A (24),
/// and FU-A (28) with automatic SPS/PPS caching and IDR parameter-set injection.
#[derive(Debug, Clone)]
pub struct RtpH264Depacketizer {
    seq: u64,
    width: u16,
    height: u16,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    current_ts: Option<u32>,
    last_ts: Option<u32>,
    accumulated_ticks: u64,
    au_buf: Vec<u8>,
    au_is_idr: bool,
    au_has_sps: bool,
    fu_active: bool,
    fu_last_seq: Option<u16>,
    fu_buf: Vec<u8>,
    pending: VecDeque<DepacketizedAu>,
}

impl Default for RtpH264Depacketizer {
    fn default() -> Self {
        Self::new()
    }
}

impl RtpH264Depacketizer {
    pub fn new() -> Self {
        Self {
            seq: 0,
            width: 0,
            height: 0,
            sps: None,
            pps: None,
            current_ts: None,
            last_ts: None,
            accumulated_ticks: 0,
            au_buf: Vec::new(),
            au_is_idr: false,
            au_has_sps: false,
            fu_active: false,
            fu_last_seq: None,
            fu_buf: Vec::new(),
            pending: VecDeque::new(),
        }
    }

    fn reset_fu(&mut self) {
        self.fu_active = false;
        self.fu_last_seq = None;
        self.fu_buf.clear();
    }

    fn push_complete_nal(&mut self, nal: &[u8]) {
        if nal.is_empty() {
            return;
        }
        if self
            .au_buf
            .len()
            .saturating_add(4)
            .saturating_add(nal.len())
            > MAX_AU_BYTES
        {
            self.au_buf.clear();
            self.au_is_idr = false;
            self.au_has_sps = false;
            return;
        }
        let nal_type = nal[0] & 0x1F;
        match nal_type {
            7 => {
                self.sps = Some(nal.to_vec());
                if let Some((w, h)) = parse_sps_dimensions(nal) {
                    self.width = w;
                    self.height = h;
                }
                self.au_has_sps = true;
            }
            8 => {
                self.pps = Some(nal.to_vec());
            }
            5 => {
                self.au_is_idr = true;
            }
            _ => {}
        }
        self.au_buf.extend_from_slice(&[0, 0, 0, 1]);
        self.au_buf.extend_from_slice(nal);
    }

    fn ts_us_for(&mut self, rtp_ts: u32) -> u64 {
        match self.last_ts {
            None => {
                self.last_ts = Some(rtp_ts);
                self.accumulated_ticks = 0;
            }
            Some(prev) => {
                let delta = rtp_ts.wrapping_sub(prev) as i32;
                if delta > 0 {
                    self.accumulated_ticks = self.accumulated_ticks.saturating_add(delta as u64);
                    self.last_ts = Some(rtp_ts);
                }
            }
        }
        self.accumulated_ticks.saturating_mul(100) / 9
    }

    fn take_au(&mut self, rtp_ts: u32) -> Option<DepacketizedAu> {
        if self.au_buf.is_empty() {
            self.au_is_idr = false;
            self.au_has_sps = false;
            return None;
        }
        let body = std::mem::take(&mut self.au_buf);
        let is_idr = self.au_is_idr;
        let has_sps = self.au_has_sps;
        self.au_is_idr = false;
        self.au_has_sps = false;

        let annex_b = if is_idr && !has_sps {
            if let (Some(sps), Some(pps)) = (&self.sps, &self.pps) {
                let mut out = Vec::with_capacity(8 + sps.len() + pps.len() + body.len());
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(sps);
                out.extend_from_slice(&[0, 0, 0, 1]);
                out.extend_from_slice(pps);
                out.extend_from_slice(&body);
                out
            } else {
                body
            }
        } else {
            body
        };

        self.seq = self.seq.saturating_add(1);
        let ts_us = self.ts_us_for(rtp_ts);

        Some(DepacketizedAu {
            seq: self.seq,
            width: self.width,
            height: self.height,
            is_idr,
            ts_us,
            annex_b,
        })
    }

    /// Feed a raw RFC 3550 / RFC 6184 RTP packet and return all completed
    /// Annex-B access units (e.g. both a timestamp-boundary `prior_au` and a
    /// marker-completed current AU).
    pub fn push_rtp_packet_many(&mut self, pkt: &[u8]) -> Vec<DepacketizedAu> {
        let mut out: Vec<DepacketizedAu> = self.pending.drain(..).collect();
        if pkt.len() < 12 || (pkt[0] >> 6) != 2 {
            return out;
        }

        let padding = (pkt[0] & 0x20) != 0;
        let extension = (pkt[0] & 0x10) != 0;
        let csrc_count = usize::from(pkt[0] & 0x0F);

        let marker = (pkt[1] & 0x80) != 0;
        let rtp_seq = u16::from_be_bytes([pkt[2], pkt[3]]);
        let rtp_ts = u32::from_be_bytes([pkt[4], pkt[5], pkt[6], pkt[7]]);

        let mut start = 12 + csrc_count * 4;
        if start > pkt.len() {
            return out;
        }
        if extension {
            if start + 4 > pkt.len() {
                return out;
            }
            let ext_words = usize::from(u16::from_be_bytes([pkt[start + 2], pkt[start + 3]]));
            let Some(next_start) = start.checked_add(4 + ext_words * 4) else {
                return out;
            };
            start = next_start;
            if start > pkt.len() {
                return out;
            }
        }

        let mut end = pkt.len();
        if padding {
            if end <= start {
                return out;
            }
            let pad_len = usize::from(pkt[end - 1]);
            if pad_len == 0 || pad_len > end - start {
                return out;
            }
            end -= pad_len;
        }

        let payload = &pkt[start..end];
        if payload.is_empty() {
            return out;
        }

        let mut prior_au = None;
        if let Some(prev_ts) = self.current_ts {
            if prev_ts != rtp_ts {
                self.reset_fu();
                prior_au = self.take_au(prev_ts);
                self.current_ts = Some(rtp_ts);
            }
        } else {
            self.current_ts = Some(rtp_ts);
        }

        let nal_type = payload[0] & 0x1F;
        match nal_type {
            1..=23 => {
                self.reset_fu();
                self.push_complete_nal(payload);
            }
            24 => {
                self.reset_fu();
                let mut off = 1usize;
                while off + 2 <= payload.len() {
                    let size = usize::from(u16::from_be_bytes([payload[off], payload[off + 1]]));
                    off += 2;
                    if size == 0 || off + size > payload.len() {
                        break;
                    }
                    self.push_complete_nal(&payload[off..off + size]);
                    off += size;
                }
            }
            28 if payload.len() >= 2 => {
                let fu_indicator = payload[0];
                let fu_header = payload[1];
                let s = (fu_header & 0x80) != 0;
                let e = (fu_header & 0x40) != 0;
                let orig_header = (fu_indicator & 0xE0) | (fu_header & 0x1F);
                let frag = &payload[2..];

                if s {
                    self.reset_fu();
                    if 1usize.saturating_add(frag.len()) > MAX_FU_BYTES {
                        return out;
                    }
                    self.fu_active = true;
                    self.fu_last_seq = Some(rtp_seq);
                    self.fu_buf.push(orig_header);
                    self.fu_buf.extend_from_slice(frag);
                    if e {
                        let nal = std::mem::take(&mut self.fu_buf);
                        self.reset_fu();
                        self.push_complete_nal(&nal);
                    }
                } else if self.fu_active
                    && self
                        .fu_last_seq
                        .is_some_and(|prev| prev.wrapping_add(1) == rtp_seq)
                {
                    if self.fu_buf.len().saturating_add(frag.len()) > MAX_FU_BYTES {
                        self.reset_fu();
                        return out;
                    }
                    self.fu_last_seq = Some(rtp_seq);
                    self.fu_buf.extend_from_slice(frag);
                    if e {
                        let nal = std::mem::take(&mut self.fu_buf);
                        self.reset_fu();
                        self.push_complete_nal(&nal);
                    }
                } else {
                    self.reset_fu();
                }
            }
            _ => {}
        }

        if let Some(au) = prior_au {
            out.push(au);
        }
        if marker {
            if let Some(au) = self.take_au(rtp_ts) {
                out.push(au);
            }
        }
        out
    }

    /// Feed a raw RFC 3550 / RFC 6184 RTP packet and return the next completed
    /// Annex-B access unit, buffering any second AU produced on a simultaneous
    /// timestamp change + marker boundary for [`Self::next_pending_au`].
    pub fn push_rtp_packet(&mut self, pkt: &[u8]) -> Option<DepacketizedAu> {
        let batch = self.push_rtp_packet_many(pkt);
        self.pending.extend(batch);
        self.pending.pop_front()
    }

    /// Drain any buffered access unit produced alongside a timestamp-change
    /// boundary on an earlier [`Self::push_rtp_packet`] call.
    pub fn next_pending_au(&mut self) -> Option<DepacketizedAu> {
        self.pending.pop_front()
    }
}

fn candidate_binary_names() -> &'static [&'static str] {
    #[cfg(windows)]
    {
        &["uxplay-mini.exe", "uxplay.exe", "uxplay-mini", "uxplay"]
    }
    #[cfg(not(windows))]
    {
        &["uxplay-mini", "uxplay"]
    }
}

fn running_as_local_system() -> bool {
    #[cfg(windows)]
    {
        crate::cred::process_runs_as_local_system()
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn is_symlink_or_reparse(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return true;
    };
    #[cfg(windows)]
    {
        if meta.file_type().is_symlink() {
            return true;
        }
        crate::store::is_windows_reparse_point(path).unwrap_or(true)
    }
    #[cfg(not(windows))]
    {
        meta.file_type().is_symlink()
    }
}

fn find_in_dir(dir: &Path) -> Option<PathBuf> {
    if is_symlink_or_reparse(dir) {
        return None;
    }
    for name in candidate_binary_names() {
        let p = dir.join(name);
        if is_valid_airplay_binary_path(&p) && !is_symlink_or_reparse(&p) && p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Validate that an AirPlay sidecar path has a basename of `uxplay` or
/// `uxplay-mini` (case-insensitive, ignoring optional `.exe` suffix) so
/// arbitrary executables cannot be launched via override settings.
pub fn is_valid_airplay_binary_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let lower = name.to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(&lower);
    matches!(stem, "uxplay" | "uxplay-mini")
}

#[derive(Debug, Clone, Default)]
struct TrustedAirPlayRoots {
    program_files_roots: Vec<PathBuf>,
    program_data_tetherly: Option<PathBuf>,
    exe_dir: Option<PathBuf>,
}

impl TrustedAirPlayRoots {
    fn from_env() -> Self {
        let env_dir = |key: &str| {
            std::env::var_os(key)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        let mut pf = Vec::new();
        for key in ["ProgramFiles", "ProgramFiles(x86)", "ProgramW6432"] {
            if let Some(p) = env_dir(key) {
                if !pf.iter().any(|existing| existing == &p) {
                    pf.push(p);
                }
            }
        }
        let pd = env_dir("ProgramData")
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"))
            .join("Tetherly");
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        Self {
            program_files_roots: pf,
            program_data_tetherly: Some(pd),
            exe_dir,
        }
    }

    fn all_roots(&self) -> Vec<PathBuf> {
        let mut out = self.program_files_roots.clone();
        if let Some(pd) = &self.program_data_tetherly {
            if !out.iter().any(|p| p == pd) {
                out.push(pd.clone());
            }
        }
        if let Some(ed) = &self.exe_dir {
            if !out.iter().any(|p| p == ed) {
                out.push(ed.clone());
            }
        }
        out
    }

    fn candidate_scan_dirs(&self) -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        let mut push_unique = |p: PathBuf| {
            if !dirs.iter().any(|existing| existing == &p) {
                dirs.push(p);
            }
        };
        if let Some(ed) = &self.exe_dir {
            push_unique(ed.clone());
        }
        for pf in &self.program_files_roots {
            push_unique(pf.join("Tetherly"));
            push_unique(pf.join("Tetherly").join("bin"));
            push_unique(pf.join("uxplay"));
            push_unique(pf.join("uxplay-mini"));
            push_unique(pf.clone());
        }
        if let Some(pd) = &self.program_data_tetherly {
            push_unique(pd.join("bin"));
            push_unique(pd.clone());
        }
        dirs
    }
}

fn canonical_or_raw(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_under_any_trusted_root(candidate_canon: &Path, roots: &TrustedAirPlayRoots) -> bool {
    roots.all_roots().into_iter().any(|root| {
        let root_canon = canonical_or_raw(&root);
        candidate_canon.starts_with(&root_canon) && candidate_canon != root_canon
    })
}

fn verify_airplay_binary_with_policy(
    path: &Path,
    as_local_system: bool,
    verify_ntfs: bool,
    roots: &TrustedAirPlayRoots,
) -> Result<PathBuf, String> {
    if !is_valid_airplay_binary_path(path) {
        return Err(
            "invalid AirPlay binary override: basename must be uxplay or uxplay-mini".to_string(),
        );
    }
    if path
        .components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("invalid AirPlay binary path: '..' components are not permitted".to_string());
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| "AirPlay sidecar binary (uxplay-mini or uxplay) not found".to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(
            "AirPlay binary must be a regular non-symlink executable (uxplay or uxplay-mini)"
                .to_string(),
        );
    }

    if !as_local_system {
        return Ok(path.to_path_buf());
    }

    #[cfg(windows)]
    crate::store::verify_windows_no_reparse_ancestors(path)
        .map_err(|e| format!("refusing reparse-point AirPlay binary path: {e}"))?;

    let canon = std::fs::canonicalize(path)
        .map_err(|e| format!("cannot resolve AirPlay binary path: {e}"))?;
    if !is_under_any_trusted_root(&canon, roots) {
        return Err(
            "refusing AirPlay binary outside trusted SYSTEM/Administrator directories".to_string(),
        );
    }

    if verify_ntfs {
        #[cfg(windows)]
        {
            crate::store::verify_windows_system_security(&canon)
                .map_err(|e| format!("refusing untrusted AirPlay binary ownership/ACL: {e}"))?;
            let matched_root = roots
                .all_roots()
                .into_iter()
                .map(|r| canonical_or_raw(&r))
                .find(|rc| canon.starts_with(rc) && canon != *rc);
            if let Some(root_canon) = matched_root {
                let mut cur = canon.parent();
                while let Some(dir) = cur {
                    let is_pf_root = roots
                        .program_files_roots
                        .iter()
                        .any(|pf| canonical_or_raw(pf) == dir);
                    if is_pf_root {
                        crate::store::verify_windows_trusted_root_security(dir).map_err(|e| {
                            format!("refusing untrusted ProgramFiles AirPlay root ACL: {e}")
                        })?;
                    } else {
                        crate::store::verify_windows_system_security(dir).map_err(|e| {
                            format!("refusing untrusted AirPlay binary parent directory: {e}")
                        })?;
                    }
                    if dir == root_canon {
                        break;
                    }
                    cur = dir.parent();
                }
            }
        }
    }

    Ok(canon)
}

fn detect_airplay_binary_with_policy(
    override_path: Option<&str>,
    data_dir: &Path,
    as_local_system: bool,
    verify_ntfs: bool,
    roots: &TrustedAirPlayRoots,
    path_env: Option<&std::ffi::OsStr>,
) -> Option<PathBuf> {
    if let Some(raw) = override_path {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return verify_airplay_binary_with_policy(
                Path::new(trimmed),
                as_local_system,
                verify_ntfs,
                roots,
            )
            .ok();
        }
    }

    if as_local_system {
        for dir in roots.candidate_scan_dirs() {
            if let Some(found) = find_in_dir(&dir) {
                if let Ok(verified) =
                    verify_airplay_binary_with_policy(&found, true, verify_ntfs, roots)
                {
                    return Some(verified);
                }
            }
        }
        if let Some(path_var) = path_env {
            for dir in std::env::split_paths(path_var) {
                if let Some(found) = find_in_dir(&dir) {
                    if let Ok(verified) =
                        verify_airplay_binary_with_policy(&found, true, verify_ntfs, roots)
                    {
                        return Some(verified);
                    }
                }
            }
        }
        return None;
    }

    let bin_dir = data_dir.join("bin");
    if let Some(found) = find_in_dir(&bin_dir) {
        return Some(found);
    }

    if let Some(path_var) = path_env {
        for dir in std::env::split_paths(path_var) {
            if let Some(found) = find_in_dir(&dir) {
                return Some(found);
            }
        }
    }

    None
}

/// Locate a user-installed external AirPlay 2 sidecar binary (`uxplay-mini`
/// or `uxplay`). Never auto-downloads or embeds GPL-3.0 binaries.
///
/// When running on Windows as `NT AUTHORITY\SYSTEM` (`LocalSystem`), skips
/// user-writable `<data_dir>/bin` and untrusted `PATH` directories and requires
/// binaries/overrides to live inside trusted SYSTEM/Administrator-owned
/// locations without reparse points.
pub fn detect_airplay_binary(override_path: Option<&str>, data_dir: &Path) -> Option<PathBuf> {
    let roots = TrustedAirPlayRoots::from_env();
    let path_env = std::env::var_os("PATH");
    let as_system = running_as_local_system();
    detect_airplay_binary_with_policy(
        override_path,
        data_dir,
        as_system,
        cfg!(windows),
        &roots,
        path_env.as_deref(),
    )
}

/// Snapshot of the AirPlay 2 sidecar availability and runtime status.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AirPlayRuntimeStatus {
    pub available: bool,
    pub binary_path: Option<String>,
    pub running: bool,
    pub service_name: String,
    pub rtp_port: Option<u16>,
    pub frames_rx: u64,
    pub width: u16,
    pub height: u16,
    pub last_error: Option<String>,
}

struct ManagerState {
    session_id: u64,
    running: bool,
    binary_path: Option<String>,
    service_name: String,
    rtp_port: Option<u16>,
    last_error: Option<String>,
    shutdown_tx: Option<watch::Sender<bool>>,
}

/// Lifecycle manager for the optional external AirPlay 2 sidecar process and
/// its loopback H.264 RTP receiver task.
pub struct AirPlayManager {
    next_session_id: AtomicU64,
    frames_rx: Arc<AtomicU64>,
    width: Arc<AtomicU16>,
    height: Arc<AtomicU16>,
    state: Arc<Mutex<ManagerState>>,
}

impl Default for AirPlayManager {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for AirPlayManager {
    fn drop(&mut self) {
        self.stop();
    }
}

impl AirPlayManager {
    pub fn new() -> Self {
        Self {
            next_session_id: AtomicU64::new(0),
            frames_rx: Arc::new(AtomicU64::new(0)),
            width: Arc::new(AtomicU16::new(0)),
            height: Arc::new(AtomicU16::new(0)),
            state: Arc::new(Mutex::new(ManagerState {
                session_id: 0,
                running: false,
                binary_path: None,
                service_name: String::new(),
                rtp_port: None,
                last_error: None,
                shutdown_tx: None,
            })),
        }
    }

    /// Return current AirPlay sidecar availability and runtime status.
    pub fn status(&self, data_dir: &Path, override_bin: Option<&str>) -> AirPlayRuntimeStatus {
        let detected = detect_airplay_binary(override_bin, data_dir);
        let st = self.state.lock().expect("airplay state");
        let binary_path = if st.running {
            st.binary_path
                .clone()
                .or_else(|| detected.as_ref().map(|p| p.display().to_string()))
        } else {
            detected.as_ref().map(|p| p.display().to_string())
        };
        AirPlayRuntimeStatus {
            available: detected.is_some() || st.running,
            binary_path,
            running: st.running,
            service_name: st.service_name.clone(),
            rtp_port: st.rtp_port,
            frames_rx: self.frames_rx.load(Ordering::Relaxed),
            width: self.width.load(Ordering::Relaxed),
            height: self.height.load(Ordering::Relaxed),
            last_error: st.last_error.clone(),
        }
    }

    /// Start the external AirPlay sidecar process and stream depacketized H.264
    /// Annex-B access units to `on_frame`.
    pub async fn start_with_callback(
        &self,
        data_dir: &Path,
        service_name: Option<String>,
        binary_override: Option<String>,
        on_frame: Arc<dyn Fn(DepacketizedAu) + Send + Sync>,
    ) -> Result<AirPlayRuntimeStatus, CoreError> {
        self.start_with_callbacks(data_dir, service_name, binary_override, on_frame, None)
            .await
    }

    /// Start the external AirPlay sidecar process with optional exit callback
    /// invoked when the active session's monitor task exits.
    pub async fn start_with_callbacks(
        &self,
        data_dir: &Path,
        service_name: Option<String>,
        binary_override: Option<String>,
        on_frame: Arc<dyn Fn(DepacketizedAu) + Send + Sync>,
        on_exit: Option<Arc<dyn Fn(Option<String>) + Send + Sync>>,
    ) -> Result<AirPlayRuntimeStatus, CoreError> {
        let as_system = running_as_local_system();
        let roots = TrustedAirPlayRoots::from_env();
        if let Some(raw) = binary_override
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Err(msg) =
                verify_airplay_binary_with_policy(Path::new(raw), as_system, cfg!(windows), &roots)
            {
                if let Ok(mut st) = self.state.lock() {
                    st.last_error = Some(msg.clone());
                }
                return Err(CoreError::InvalidConfig(msg));
            }
        }

        let bin = detect_airplay_binary(binary_override.as_deref(), data_dir).ok_or_else(|| {
            let msg = "AirPlay sidecar binary (uxplay-mini or uxplay) not found".to_string();
            if let Ok(mut st) = self.state.lock() {
                st.last_error = Some(msg.clone());
            }
            CoreError::InvalidConfig(msg)
        })?;
        if as_system {
            if let Err(msg) = verify_airplay_binary_with_policy(&bin, true, cfg!(windows), &roots) {
                if let Ok(mut st) = self.state.lock() {
                    st.last_error = Some(msg.clone());
                }
                return Err(CoreError::InvalidConfig(msg));
            }
        }

        self.stop();

        let udp = UdpSocket::bind("127.0.0.1:0").await.map_err(|e| {
            let msg = format!("airplay loopback udp bind failed: {e}");
            if let Ok(mut st) = self.state.lock() {
                st.last_error = Some(msg.clone());
            }
            CoreError::ScreenRefused(msg)
        })?;
        let port = udp
            .local_addr()
            .map_err(|e| {
                let msg = format!("airplay loopback local_addr failed: {e}");
                if let Ok(mut st) = self.state.lock() {
                    st.last_error = Some(msg.clone());
                }
                CoreError::ScreenRefused(msg)
            })?
            .port();

        let svc_name = validate_airplay_service_name(service_name).map_err(|msg| {
            if let Ok(mut st) = self.state.lock() {
                st.last_error = Some(msg.clone());
            }
            CoreError::InvalidConfig(msg)
        })?;

        let is_mini = bin
            .file_stem()
            .and_then(|s| s.to_str())
            .is_some_and(|s| s.eq_ignore_ascii_case("uxplay-mini"));

        let mut cmd = Command::new(&bin);
        cmd.kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        if is_mini {
            cmd.args(["-n", &svc_name, "-vrtp", &format!("127.0.0.1:{port}")]);
        } else {
            let pipeline = format!(
                "h264parse config-interval=1 ! rtph264pay config-interval=1 ! udpsink host=127.0.0.1 port={port}"
            );
            cmd.args(["-n", &svc_name, "-nh", "-vrtp", &pipeline]);
        }

        let mut child = cmd.spawn().map_err(|e| {
            let msg = format!("failed to spawn {}: {e}", bin.display());
            if let Ok(mut st) = self.state.lock() {
                st.last_error = Some(msg.clone());
            }
            CoreError::ScreenRefused(msg)
        })?;

        let last_stderr_line: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
        let stderr_task = child.stderr.take().map(|stderr| {
            let slot = Arc::clone(&last_stderr_line);
            tokio::spawn(async move {
                drain_stderr_last_line(stderr, slot).await;
            })
        });

        self.frames_rx.store(0, Ordering::Release);
        self.width.store(0, Ordering::Release);
        self.height.store(0, Ordering::Release);

        let (shutdown_tx, mut shutdown_rx) = watch::channel(false);
        let session_id = self.next_session_id.fetch_add(1, Ordering::AcqRel) + 1;
        let bin_display = bin.display().to_string();

        {
            let mut st = self.state.lock().expect("airplay state");
            st.session_id = session_id;
            st.running = true;
            st.binary_path = Some(bin_display.clone());
            st.service_name = svc_name.clone();
            st.rtp_port = Some(port);
            st.last_error = None;
            st.shutdown_tx = Some(shutdown_tx);
        }

        let state = Arc::clone(&self.state);
        let frames_rx = Arc::clone(&self.frames_rx);
        let width_atom = Arc::clone(&self.width);
        let height_atom = Arc::clone(&self.height);

        tokio::spawn(async move {
            let mut depkt = RtpH264Depacketizer::new();
            let mut buf = vec![0u8; 65_536];
            let mut exit_err: Option<String> = None;

            loop {
                tokio::select! {
                    biased;
                    res = shutdown_rx.changed() => {
                        if res.is_err() || *shutdown_rx.borrow() {
                            break;
                        }
                    }
                    status = child.wait() => {
                        if let Some(handle) = stderr_task {
                            let _ = tokio::time::timeout(
                                std::time::Duration::from_millis(50),
                                handle,
                            )
                            .await;
                        }
                        let stderr_line = last_stderr_line.lock().ok().and_then(|g| g.clone());
                        match status {
                            Ok(s) if s.success() => {}
                            Ok(s) => {
                                exit_err = Some(match stderr_line {
                                    Some(line) => format!("airplay sidecar exited with {s}: {line}"),
                                    None => format!("airplay sidecar exited with {s}"),
                                });
                            }
                            Err(e) => {
                                exit_err = Some(match stderr_line {
                                    Some(line) => format!("airplay sidecar wait failed: {e}: {line}"),
                                    None => format!("airplay sidecar wait failed: {e}"),
                                });
                            }
                        }
                        break;
                    }
                    recv = udp.recv(&mut buf) => {
                        match recv {
                            Ok(n) => {
                                for au in depkt.push_rtp_packet_many(&buf[..n]) {
                                    frames_rx.fetch_add(1, Ordering::Relaxed);
                                    if au.width > 0 {
                                        width_atom.store(au.width, Ordering::Relaxed);
                                    }
                                    if au.height > 0 {
                                        height_atom.store(au.height, Ordering::Relaxed);
                                    }
                                    on_frame(au);
                                }
                            }
                            Err(e) => {
                                exit_err = Some(format!("airplay udp recv failed: {e}"));
                                break;
                            }
                        }
                    }
                }
            }

            let _ = child.kill().await;
            let _ = child.wait().await;

            let is_current = if let Ok(mut st) = state.lock() {
                if st.session_id == session_id {
                    st.running = false;
                    st.rtp_port = None;
                    st.shutdown_tx = None;
                    if let Some(err) = exit_err.clone() {
                        st.last_error = Some(err);
                    }
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if is_current {
                if let Some(cb) = on_exit {
                    cb(exit_err);
                }
            }
        });

        Ok(AirPlayRuntimeStatus {
            available: true,
            binary_path: Some(bin_display),
            running: true,
            service_name: svc_name,
            rtp_port: Some(port),
            frames_rx: 0,
            width: 0,
            height: 0,
            last_error: None,
        })
    }

    /// Return true while the sidecar process is currently running.
    pub fn is_running(&self) -> bool {
        self.state.lock().map(|st| st.running).unwrap_or(false)
    }

    /// Stop any running AirPlay sidecar process and clear running state.
    pub fn stop(&self) {
        if let Ok(mut st) = self.state.lock() {
            if let Some(tx) = st.shutdown_tx.take() {
                let _ = tx.send(true);
            }
            st.running = false;
            st.rtp_port = None;
        }
    }

    #[cfg(test)]
    pub(crate) fn simulate_running_for_test(&self) -> watch::Receiver<bool> {
        let (tx, rx) = watch::channel(false);
        let mut st = self.state.lock().expect("airplay state");
        st.running = true;
        st.rtp_port = Some(49152);
        st.shutdown_tx = Some(tx);
        rx
    }
}

async fn drain_stderr_last_line<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    slot: Arc<Mutex<Option<String>>>,
) {
    const MAX_LINE_BYTES: usize = 512;
    let mut buf = [0u8; 2048];
    let mut cur_line = Vec::<u8>::with_capacity(MAX_LINE_BYTES);
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => {
                if !cur_line.is_empty() {
                    let s = String::from_utf8_lossy(&cur_line).trim().to_string();
                    if !s.is_empty() {
                        if let Ok(mut g) = slot.lock() {
                            *g = Some(s);
                        }
                    }
                }
                break;
            }
            Ok(n) => {
                for &b in &buf[..n] {
                    if b == b'\n' || b == b'\r' {
                        if !cur_line.is_empty() {
                            let s = String::from_utf8_lossy(&cur_line).trim().to_string();
                            cur_line.clear();
                            if !s.is_empty() {
                                if let Ok(mut g) = slot.lock() {
                                    *g = Some(s);
                                }
                            }
                        }
                    } else if cur_line.len() < MAX_LINE_BYTES {
                        cur_line.push(b);
                    }
                }
            }
        }
    }
}

fn validate_airplay_service_name(service_name: Option<String>) -> Result<String, String> {
    let name = service_name
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Tetherly AirPlay".to_string());
    if name.starts_with('-') || name.chars().any(|c| c.is_control()) {
        return Err("AirPlay service_name must not start with '-' or contain control chars".into());
    }
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS_1920X1080_HIGH: &[u8] = &[
        0x67, 0x64, 0x00, 0x28, 0xAC, 0xE8, 0x07, 0x80, 0x22, 0x7E, 0x54,
    ];
    const SPS_1080X1920_BASELINE: &[u8] =
        &[0x67, 0x42, 0xC0, 0x28, 0xF4, 0x02, 0x20, 0x1E, 0x3C, 0xBA];
    const PPS_SAMPLE: &[u8] = &[0x68, 0xEE, 0x3C, 0x80];

    fn make_rtp_packet(seq: u16, ts: u32, marker: bool, payload: &[u8]) -> Vec<u8> {
        let mut pkt = Vec::with_capacity(12 + payload.len());
        pkt.push(0x80); // V=2, P=0, X=0, CC=0
        pkt.push(if marker { 0x80 | 96 } else { 96 });
        pkt.extend_from_slice(&seq.to_be_bytes());
        pkt.extend_from_slice(&ts.to_be_bytes());
        pkt.extend_from_slice(&0x1234_5678u32.to_be_bytes());
        pkt.extend_from_slice(payload);
        pkt
    }

    #[test]
    fn parse_sps_1920x1080_and_1080x1920() {
        assert_eq!(parse_sps_dimensions(SPS_1920X1080_HIGH), Some((1920, 1080)));
        assert_eq!(
            parse_sps_dimensions(SPS_1080X1920_BASELINE),
            Some((1080, 1920))
        );
        // Non-SPS NAL rejected
        assert_eq!(parse_sps_dimensions(PPS_SAMPLE), None);
        assert_eq!(parse_sps_dimensions(&[]), None);
    }

    #[test]
    fn parse_sps_unescapes_emulation_prevention() {
        // Insert 0x00 0x00 0x03 in front of 0x00? No, verify unescape_rbsp directly
        // and verify SPS with a 0x00 0x00 0x03 sequence (e.g. constraint=0x00, level=0x00 -> 0x03 inserted).
        let raw = [0x00, 0x00, 0x03, 0x01, 0x00, 0x00, 0x03, 0x00, 0x03];
        assert_eq!(
            unescape_rbsp(&raw),
            vec![0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x03]
        );
    }

    #[test]
    fn depacketizer_stap_a_single_idr_and_fu_a() {
        let mut depkt = RtpH264Depacketizer::new();

        // 1. STAP-A containing SPS (1920x1080) + PPS
        let mut stap_a = vec![0x78]; // F=0, NRI=3, Type=24 (STAP-A)
        stap_a.extend_from_slice(&(SPS_1920X1080_HIGH.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(SPS_1920X1080_HIGH);
        stap_a.extend_from_slice(&(PPS_SAMPLE.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(PPS_SAMPLE);

        let au1 = depkt
            .push_rtp_packet(&make_rtp_packet(1, 90_000, true, &stap_a))
            .expect("STAP-A AU");
        assert_eq!(au1.width, 1920);
        assert_eq!(au1.height, 1080);
        assert!(
            !au1.is_idr,
            "slice-less SPS/PPS marker must not be marked IDR"
        );
        assert_eq!(au1.ts_us, 0);

        // 2. Single NAL IDR (without inline SPS -> cached SPS+PPS auto-prepended)
        let idr_nal = [0x65, 0x88, 0x84, 0x21];
        let au2 = depkt
            .push_rtp_packet(&make_rtp_packet(2, 93_000, true, &idr_nal))
            .expect("Single IDR AU");
        assert_eq!(au2.width, 1920);
        assert_eq!(au2.height, 1080);
        assert!(au2.is_idr);
        assert_eq!(au2.ts_us, 33_333);
        // Starts with Annex-B SPS + PPS + IDR
        let mut expected = Vec::new();
        expected.extend_from_slice(&[0, 0, 0, 1]);
        expected.extend_from_slice(SPS_1920X1080_HIGH);
        expected.extend_from_slice(&[0, 0, 0, 1]);
        expected.extend_from_slice(PPS_SAMPLE);
        expected.extend_from_slice(&[0, 0, 0, 1]);
        expected.extend_from_slice(&idr_nal);
        assert_eq!(au2.annex_b, expected);

        // 3. FU-A 3-part fragmented IDR (seq 3, 4, 5)
        let fu_ind = 0x7C; // F=0, NRI=3, Type=28
        let p1 = [fu_ind, 0x85, 0xAA, 0xBB]; // S=1, E=0, type=5
        let p2 = [fu_ind, 0x05, 0xCC, 0xDD]; // S=0, E=0, type=5
        let p3 = [fu_ind, 0x45, 0xEE, 0xFF]; // S=0, E=1, type=5

        assert!(depkt
            .push_rtp_packet(&make_rtp_packet(3, 96_000, false, &p1))
            .is_none());
        assert!(depkt
            .push_rtp_packet(&make_rtp_packet(4, 96_000, false, &p2))
            .is_none());
        let au3 = depkt
            .push_rtp_packet(&make_rtp_packet(5, 96_000, true, &p3))
            .expect("FU-A IDR AU");
        assert!(au3.is_idr);
        assert_eq!(au3.width, 1920);
        assert_eq!(au3.height, 1080);
        assert_eq!(au3.ts_us, 66_666);

        let mut expected_fu = Vec::new();
        expected_fu.extend_from_slice(&[0, 0, 0, 1]);
        expected_fu.extend_from_slice(SPS_1920X1080_HIGH);
        expected_fu.extend_from_slice(&[0, 0, 0, 1]);
        expected_fu.extend_from_slice(PPS_SAMPLE);
        expected_fu.extend_from_slice(&[0, 0, 0, 1, 0x65, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]);
        assert_eq!(au3.annex_b, expected_fu);
    }

    #[test]
    fn depacketizer_drops_incomplete_fu_a_on_packet_loss_and_recovers() {
        let mut depkt = RtpH264Depacketizer::new();
        let fu_ind = 0x5C; // NRI=2, Type=28
        let p1 = [fu_ind, 0x81, 0x11, 0x22]; // S=1, type=1 (non-IDR)
        let p3 = [fu_ind, 0x41, 0x55, 0x66]; // E=1, type=1 (seq 11 skipped!)

        assert!(depkt
            .push_rtp_packet(&make_rtp_packet(10, 180_000, false, &p1))
            .is_none());
        // Seq 12 arrives after 10 -> gap drops incomplete fragment cleanly, no AU emitted
        assert!(depkt
            .push_rtp_packet(&make_rtp_packet(12, 180_000, true, &p3))
            .is_none());

        // Recovery on next complete Single NAL P-frame
        let p_nal = [0x41, 0x9A, 0x01];
        let au = depkt
            .push_rtp_packet(&make_rtp_packet(13, 183_000, true, &p_nal))
            .expect("Recovered P-frame");
        assert!(!au.is_idr);
        assert_eq!(au.annex_b, vec![0, 0, 0, 1, 0x41, 0x9A, 0x01]);
    }

    #[tokio::test]
    async fn loopback_udp_rtp_roundtrip() {
        let rx_sock = UdpSocket::bind("127.0.0.1:0").await.expect("bind rx");
        let addr = rx_sock.local_addr().expect("local_addr");
        let tx_sock = UdpSocket::bind("127.0.0.1:0").await.expect("bind tx");

        let mut stap_a = vec![0x78];
        stap_a.extend_from_slice(&(SPS_1080X1920_BASELINE.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(SPS_1080X1920_BASELINE);
        stap_a.extend_from_slice(&(PPS_SAMPLE.len() as u16).to_be_bytes());
        stap_a.extend_from_slice(PPS_SAMPLE);

        let pkt1 = make_rtp_packet(1, 0, true, &stap_a);
        let pkt2 = make_rtp_packet(2, 3000, true, &[0x65, 0x01, 0x02]);

        tx_sock.send_to(&pkt1, addr).await.expect("send pkt1");
        tx_sock.send_to(&pkt2, addr).await.expect("send pkt2");

        let mut depkt = RtpH264Depacketizer::new();
        let mut buf = [0u8; 2048];
        let mut received = Vec::new();
        while received.len() < 2 {
            let n = rx_sock.recv(&mut buf).await.expect("recv");
            if let Some(au) = depkt.push_rtp_packet(&buf[..n]) {
                received.push(au);
            }
        }

        assert_eq!(received.len(), 2);
        assert!(!received[0].is_idr);
        assert_eq!(received[0].width, 1080);
        assert_eq!(received[0].height, 1920);
        assert!(received[1].is_idr);
        assert_eq!(received[1].width, 1080);
        assert_eq!(received[1].height, 1920);
    }

    #[test]
    fn depacketizer_timestamp_change_plus_marker_preserves_prior_au() {
        let mut depkt = RtpH264Depacketizer::new();

        // Packet 1: ts=90000, marker=false (buffered P-frame slice without marker).
        let p1 = [0x41, 0x01, 0x02];
        assert!(depkt
            .push_rtp_packet(&make_rtp_packet(1, 90_000, false, &p1))
            .is_none());

        // Packet 2: ts=93000 (changed!), marker=true (single-packet IDR).
        // Must emit BOTH prior_au (90000, P-frame) and current AU (93000, IDR).
        let p2 = [0x65, 0x88, 0x84];
        let au1 = depkt
            .push_rtp_packet(&make_rtp_packet(2, 93_000, true, &p2))
            .expect("prior AU must not be dropped");
        assert!(!au1.is_idr);
        assert_eq!(au1.annex_b, vec![0, 0, 0, 1, 0x41, 0x01, 0x02]);

        let au2 = depkt
            .next_pending_au()
            .expect("marker-completed AU must also be preserved");
        assert!(au2.is_idr);
        assert_eq!(au2.annex_b, vec![0, 0, 0, 1, 0x65, 0x88, 0x84]);
        assert!(depkt.next_pending_au().is_none());
    }

    #[test]
    fn detect_airplay_binary_validates_override_basename() {
        let dir =
            std::env::temp_dir().join(format!("tetherly-airplay-bin-val-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let evil = dir.join("evil.exe");
        let sh_like = dir.join("uxplay.sh");
        let valid_uxplay = dir.join("uxplay");
        let valid_mini = dir.join("UxPlay-Mini.EXE");
        for p in [&evil, &sh_like, &valid_uxplay, &valid_mini] {
            std::fs::write(p, b"stub").unwrap();
        }

        assert!(!is_valid_airplay_binary_path(&evil));
        assert!(!is_valid_airplay_binary_path(&sh_like));
        assert!(!is_valid_airplay_binary_path(Path::new("/bin/sh")));
        assert!(is_valid_airplay_binary_path(&valid_uxplay));
        assert!(is_valid_airplay_binary_path(&valid_mini));

        // Even with valid binary in data_dir/bin, an invalid explicit override must return None.
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        std::fs::write(bin_dir.join("uxplay-mini.exe"), b"stub").unwrap();

        assert!(detect_airplay_binary(Some(evil.to_str().unwrap()), &dir).is_none());
        assert!(detect_airplay_binary(Some(sh_like.to_str().unwrap()), &dir).is_none());
        assert_eq!(
            detect_airplay_binary(Some(valid_uxplay.to_str().unwrap()), &dir),
            Some(valid_uxplay.clone())
        );
        assert_eq!(
            detect_airplay_binary(Some(valid_mini.to_str().unwrap()), &dir),
            Some(valid_mini.clone())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn bounded_stderr_reader_captures_last_non_empty_line() {
        use tokio::io::AsyncWriteExt;
        let (mut tx, rx) = tokio::io::duplex(2048);
        let slot = Arc::new(Mutex::new(None));
        let task = tokio::spawn(drain_stderr_last_line(rx, Arc::clone(&slot)));

        tx.write_all(b"booting sidecar...\n\nerror: mdns bind failed\n   \n")
            .await
            .unwrap();
        drop(tx);
        task.await.unwrap();

        assert_eq!(
            slot.lock().unwrap().as_deref(),
            Some("error: mdns bind failed")
        );
    }

    #[test]
    fn local_system_policy_rejects_unprivileged_overrides_data_dir_and_untrusted_path() {
        let base = std::env::temp_dir().join(format!(
            "tetherly-airplay-sys-pol-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let data_dir = base.join("user_appdata");
        let data_bin = data_dir.join("bin");
        let user_path_dir = base.join("user_path");
        let prog_files = base.join("ProgramFiles");
        let pf_tetherly = prog_files.join("Tetherly");
        let pd_tetherly = base.join("ProgramData").join("Tetherly");
        let pd_evil = base.join("ProgramData").join("Evil");

        for d in [
            &data_bin,
            &user_path_dir,
            &pf_tetherly,
            &pd_tetherly,
            &pd_evil,
        ] {
            std::fs::create_dir_all(d).unwrap();
        }
        let bin_mini = if cfg!(windows) {
            "uxplay-mini.exe"
        } else {
            "uxplay-mini"
        };
        let bin_std = if cfg!(windows) {
            "uxplay.exe"
        } else {
            "uxplay"
        };
        let user_override = data_dir.join(bin_std);
        let data_bin_exe = data_bin.join(bin_mini);
        let user_path_exe = user_path_dir.join(bin_std);
        let pd_evil_exe = pd_evil.join(bin_std);
        let pf_exe = pf_tetherly.join(bin_mini);
        let pd_tetherly_exe = pd_tetherly.join(bin_std);
        for f in [
            &user_override,
            &data_bin_exe,
            &user_path_exe,
            &pd_evil_exe,
            &pf_exe,
            &pd_tetherly_exe,
        ] {
            std::fs::write(f, b"stub").unwrap();
        }

        let roots = TrustedAirPlayRoots {
            program_files_roots: vec![prog_files.clone()],
            program_data_tetherly: Some(pd_tetherly.clone()),
            exe_dir: None,
        };
        let path_env = std::env::join_paths([&user_path_dir]).unwrap();

        // 1. User-profile override & %ProgramData%\Evil & '..' traversal are rejected under LocalSystem.
        assert!(verify_airplay_binary_with_policy(&user_override, true, false, &roots).is_err());
        assert!(verify_airplay_binary_with_policy(&pd_evil_exe, true, false, &roots).is_err());
        let traversal = pf_tetherly
            .join("..")
            .join("..")
            .join("user_appdata")
            .join(bin_std);
        assert!(verify_airplay_binary_with_policy(&traversal, true, false, &roots).is_err());
        assert!(detect_airplay_binary_with_policy(
            Some(user_override.to_str().unwrap()),
            &data_dir,
            true,
            false,
            &roots,
            Some(path_env.as_os_str()),
        )
        .is_none());

        // 2. Trusted ProgramFiles and ProgramData\Tetherly overrides are accepted by root policy.
        assert_eq!(
            verify_airplay_binary_with_policy(&pf_exe, true, false, &roots).unwrap(),
            std::fs::canonicalize(&pf_exe).unwrap()
        );
        assert_eq!(
            verify_airplay_binary_with_policy(&pd_tetherly_exe, true, false, &roots).unwrap(),
            std::fs::canonicalize(&pd_tetherly_exe).unwrap()
        );

        // 3. Under LocalSystem, <data_dir>/bin and untrusted PATH entries are skipped when no
        // trusted install exists (remove trusted binaries temporarily to isolate discovery).
        std::fs::remove_file(&pf_exe).unwrap();
        std::fs::remove_file(&pd_tetherly_exe).unwrap();
        assert_eq!(
            detect_airplay_binary_with_policy(
                None,
                &data_dir,
                true,
                false,
                &roots,
                Some(path_env.as_os_str()),
            ),
            None
        );

        // 4. Trusted binary in PATH under ProgramFiles is discovered when LocalSystem runs.
        std::fs::write(&pf_exe, b"stub").unwrap();
        let combined_path = std::env::join_paths([&user_path_dir, &pf_tetherly]).unwrap();
        assert_eq!(
            detect_airplay_binary_with_policy(
                None,
                &data_dir,
                true,
                false,
                &roots,
                Some(combined_path.as_os_str()),
            ),
            Some(std::fs::canonicalize(&pf_exe).unwrap())
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[cfg(windows)]
    #[test]
    fn local_system_ntfs_check_rejects_user_owned_file_even_if_in_trusted_root() {
        if crate::cred::process_runs_as_local_system() || crate::cred::is_process_elevated() {
            return;
        }
        let base = std::env::temp_dir().join(format!(
            "tetherly-airplay-ntfs-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&base);
        let dir = base.join("Tetherly");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("uxplay.exe");
        std::fs::write(&exe, b"stub").unwrap();

        let roots = TrustedAirPlayRoots {
            program_files_roots: vec![],
            program_data_tetherly: Some(dir.clone()),
            exe_dir: Some(dir.clone()),
        };
        let err = verify_airplay_binary_with_policy(&exe, true, true, &roots).unwrap_err();
        assert!(
            err.contains("untrusted AirPlay binary"),
            "expected NTFS owner/ACL rejection, got: {err}"
        );

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn rtp_depacketizer_caps_au_and_fu_buffers_and_validates_service_name() {
        let mut dep = RtpH264Depacketizer::new();
        dep.au_buf.resize(MAX_AU_BYTES - 10, 0xAA);
        dep.au_is_idr = true;
        dep.au_has_sps = true;
        // Pushing another NAL that pushes total past MAX_AU_BYTES resets buffer cleanly.
        dep.push_complete_nal(&[5u8; 32]);
        assert!(dep.au_buf.is_empty());
        assert!(!dep.au_is_idr);
        assert!(!dep.au_has_sps);

        // Oversized FU-A fragment chain resets cleanly without unbounded growth.
        dep.fu_active = true;
        dep.fu_last_seq = Some(10);
        dep.fu_buf.resize(MAX_FU_BYTES - 4, 0xBB);
        let mut pkt = vec![0x80, 0x60, 0x00, 11, 0, 0, 0, 1, 0, 0, 0, 1];
        pkt.push(28); // FU-A indicator
        pkt.push(0x01); // non-start, non-end
        pkt.extend_from_slice(&[0xCC; 16]);
        let _ = dep.push_rtp_packet_many(&pkt);
        assert!(!dep.fu_active);
        assert!(dep.fu_buf.is_empty());

        assert!(validate_airplay_service_name(None).unwrap() == "Tetherly AirPlay");
        assert!(validate_airplay_service_name(Some("--malicious".into())).is_err());
        assert!(validate_airplay_service_name(Some("ok\nline".into())).is_err());
    }
}
