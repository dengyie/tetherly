// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Android client for Tetherly. Builds `libtetherly_android.so` for the phone
//! (`cargo ndk -t arm64-v8a build --release`) and compiles on the host for the
//! integration test that drives the real pairing path. All OS-independent: the
//! phone's TCP + the shared core/crypto/net stack. The only platform-specific
//! code is the JNI shim, gated to `target_os = "android"`.

#![deny(unsafe_code)]

#[allow(unsafe_code)]
pub mod c_ffi;
pub mod client;
pub mod mirror_host;
pub mod qr;
pub mod rd_viewer;
pub mod store;

#[cfg(target_os = "android")]
mod jni;

pub use c_ffi::TetherlyBytes;
pub use client::{
    load_or_create_device_id, rtt_bench, ActiveRoute, AndroidClient, ClientError,
    FileTransferStatus, PeerPorts, ReceivedFile, RelayTarget, SessionHandle, STATE_CONNECTED,
    STATE_CONNECTING, STATE_ERROR, STATE_IDLE,
};
pub use mirror_host::{
    EncoderDirective, InboundControlEvent, MirrorHostConfig, MirrorHostHandle, MIRROR_CONNECTING,
    MIRROR_ERROR, MIRROR_IDLE, MIRROR_STREAMING,
};
pub use qr::{parse_pair_uri, PairUri};
pub use rd_viewer::{
    RemoteViewerHandle, RD_CONNECTING, RD_CONTROLLING, RD_ERROR, RD_IDLE, RD_STREAMING,
};
pub use store::{
    delete_host, load_hosts, save_hosts, update_host_connection, upsert_host, SavedHost,
    StoreError, HOSTS_FILE,
};

/// Percentile (nearest-rank, `p` in 0.0..=1.0) of a sample set, in the sample
/// unit. Returns `None` for an empty slice. Used by the M1.1 latency harness.
pub fn percentile(samples: &[u64], p: f64) -> Option<u64> {
    if samples.is_empty() {
        return None;
    }
    let mut s = samples.to_vec();
    s.sort_unstable();
    let rank = ((p * s.len() as f64).ceil() as usize).clamp(1, s.len());
    Some(s[rank - 1])
}
