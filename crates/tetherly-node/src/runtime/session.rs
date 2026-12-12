// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Session accept path and the low-level frame send helper.

use super::*;
use crate::store::remember_route;
use std::net::SocketAddr;
use tetherly_core::frame::InnerFrame;
use tetherly_core::{CoreError, DeviceId};
use tetherly_net::session::{accept_session, SessionIo};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tracing::warn;

impl Node {
    pub async fn send_to(&self, peer: &DeviceId, frame: InnerFrame) -> Result<(), CoreError> {
        let tx = {
            let map = self.shared.sessions.lock().await;
            map.get(peer).cloned()
        };
        match tx {
            Some(tx) => match tx.try_send(frame) {
                Ok(()) => Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    Err(CoreError::Json("peer busy; send queue full".into()))
                }
                Err(mpsc::error::TrySendError::Closed(_)) => {
                    Err(CoreError::Json("peer gone".into()))
                }
            },
            None => Err(CoreError::Json("not connected".into())),
        }
    }

    pub(super) async fn accept_one(
        &self,
        stream: TcpStream,
        addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        self.accept_one_inner(stream, addr, None, true).await
    }

    pub(super) async fn accept_one_relayed<S: SessionIo>(
        &self,
        stream: S,
        addr: SocketAddr,
    ) -> Result<(), tetherly_net::NetError> {
        self.accept_one_inner(stream, addr, Some(tetherly_core::PathKind::Relay), false)
            .await
    }

    async fn accept_one_inner<S: SessionIo>(
        &self,
        stream: S,
        addr: SocketAddr,
        path_override: Option<tetherly_core::PathKind>,
        update_route: bool,
    ) -> Result<(), tetherly_net::NetError> {
        let cfg = self.session_config();
        let used_pin = cfg.pin.map(|p| (p, cfg.pin_created_ms));
        let sess = match accept_session(stream, addr, &cfg).await {
            Ok(s) => s,
            Err(e) => {
                self.shared.telemetry.record_handshake_failed();
                return Err(e);
            }
        };
        if self.is_blocked(sess.peer_id.as_str()) {
            warn!(peer = %sess.peer_id, "incoming session rejected: peer is blocked");
            self.shared.telemetry.record_handshake_failed();
            return Err(CoreError::PeerBlocked(sess.peer_id.to_string()).into());
        }
        let peer_id_str = sess.peer_id.to_string();
        self.persist_trust();
        if sess.freshly_paired {
            self.record_peer_paired(&sess, super::SessionDirection::Inbound, addr, used_pin);
        }
        if self
            .attach_with_direction_and_path(sess, super::SessionDirection::Inbound, path_override)
            .await
            && update_route
        {
            let existing = super::route_addr(
                &crate::store::load_routes(&self.shared.cfg.data_dir),
                peer_id_str.as_str(),
            );
            if let Some(route) = super::inbound_route_update(existing, addr) {
                let _ = remember_route(
                    &self.shared.cfg.data_dir,
                    peer_id_str.as_str(),
                    &route.to_string(),
                );
            }
        }
        Ok(())
    }
}
