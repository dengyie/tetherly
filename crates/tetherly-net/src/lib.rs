// SPDX-License-Identifier: Apache-2.0 OR MIT
//! TCP Hello / SPAKE2 / Noise. Optional LAN mDNS. No EasyTier crate.

#![forbid(unsafe_code)]

pub mod codec;
pub mod dispatch;
pub mod error;
pub mod filechan;
pub mod mdns;
pub mod relay;
pub mod session;

pub use codec::TaggedReader;
pub use dispatch::SessionEvent;
pub use error::NetError;
pub use filechan::{
    read_header as read_file_header, recv_chunks_after_header, recv_chunks_into,
    recv_chunks_to_sink, send_chunks_from, send_stream_from, CHUNK as FILE_CHUNK_NET,
    FILE_MAGIC_V2,
};
pub use mdns::SERVICE_TYPE;
pub use relay::{
    connect_relay_tls, default_tls_client_config, load_tls_server_config, relay_accept, relay_dial,
    relay_register, run_relay_server, run_relay_server_with_tls, tls_client_config_with_roots,
    RelayChannel, RelayEndpoint, RelayHostControl, RelayServerConfig, RelayStream,
    DEFAULT_RELAY_PORT, DEFAULT_RELAY_TLS_PORT, RELAY_HANDSHAKE_TIMEOUT, RELAY_MAX_LINE_BYTES,
};
pub use session::{
    accept_session, configure_low_latency_tcp, dial_session, serve_pong_once, ActiveSession,
    SessionConfig, CONTROL_PORT, FILE_PORT, HANDSHAKE_TIMEOUT, INPUT_PORT, SCREEN_PORT,
    SESSION_WRITE_TIMEOUT,
};
