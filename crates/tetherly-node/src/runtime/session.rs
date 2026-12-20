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
        let (mut cfg, used_pin) = self.session_config_snapshot_trust(false, None);
        cfg.is_relayed = path_override == Some(tetherly_core::PathKind::Relay)
            || Self::is_relay_synth_addr(addr);
        let sess = match accept_session(stream, addr, &cfg).await {
            Ok(s) => s,
            Err(e) => {
                self.shared.telemetry.record_handshake_failed();
                return Err(e);
            }
        };
        if let Err(e) = self.commit_inbound_session(&sess, addr, used_pin) {
            self.shared.telemetry.record_handshake_failed();
            return Err(e);
        }
        let peer_id_str = sess.peer_id.to_string();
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

#[cfg(test)]
mod tests {
    use tetherly_core::CoreError;
    use tetherly_net::session::dial_session;
    use tokio::net::{TcpListener, TcpStream};

    #[tokio::test(flavor = "multi_thread")]
    async fn blocked_peer_inbound_pairing_rejected_without_persisting_or_consuming_pin() {
        let (host, dir_host) =
            crate::runtime::clipboard_policy_tests::temp_test_node("sess-blocked-host");
        let (client, dir_client) =
            crate::runtime::clipboard_policy_tests::temp_test_node("sess-blocked-client");

        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        host.set_pin(pin);
        host.block_peer(client.identity().device_id().as_str(), Some("blocked"))
            .await
            .unwrap();

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (client_cfg, _) = client.session_config_snapshot_trust(false, Some(pin));

        let (c_res, a_res) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let client_stream = c_res.unwrap();
        let (server_stream, peer_addr) = a_res.unwrap();

        let (accept_res, _dial_res) = tokio::join!(
            host.accept_one(server_stream, peer_addr),
            dial_session(client_stream, addr, &client_cfg)
        );

        assert!(
            matches!(
                accept_res,
                Err(tetherly_net::NetError::Core(CoreError::PeerBlocked(_)))
            ),
            "expected PeerBlocked, got {accept_res:?}"
        );
        assert!(!host.is_trusted(client.identity().device_id()));
        assert!(crate::store::load_trust(&dir_host)
            .unwrap()
            .peers
            .is_empty());
        assert!(host.live_peers().is_empty());
        assert!(
            host.pin_if_fresh().is_some(),
            "blocked peer must not consume active pairing PIN"
        );

        host.shutdown();
        client.shutdown();
        let _ = std::fs::remove_dir_all(dir_host);
        let _ = std::fs::remove_dir_all(dir_client);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn concurrent_inbound_pin_is_one_shot_and_resume_preserves_new_pin() {
        let (host, dir_host) =
            crate::runtime::clipboard_policy_tests::temp_test_node("sess-race-host");
        let (c1, dir_c1) = crate::runtime::clipboard_policy_tests::temp_test_node("sess-race-c1");
        let (c2, dir_c2) = crate::runtime::clipboard_policy_tests::temp_test_node("sess-race-c2");

        let pin = tetherly_core::pin::parse_pin("25170394").unwrap();
        host.set_pin(pin);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (c1_cfg, _) = c1.session_config_snapshot_trust(false, Some(pin));
        let (c2_cfg, _) = c2.session_config_snapshot_trust(false, Some(pin));

        let (conn1, acc1) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let (conn2, acc2) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let s_c1 = conn1.unwrap();
        let (s_h1, a1) = acc1.unwrap();
        let s_c2 = conn2.unwrap();
        let (s_h2, a2) = acc2.unwrap();

        let (r_a1, r_a2, r_d1, r_d2) = tokio::join!(
            host.accept_one(s_h1, a1),
            host.accept_one(s_h2, a2),
            dial_session(s_c1, addr, &c1_cfg),
            dial_session(s_c2, addr, &c2_cfg),
        );
        // Keep dialed sessions alive while asserting `live_peers().len() == 1`
        // so the winning socket does not close and trigger `PeerDown` prematurely.
        let held_sessions = (r_d1, r_d2);

        let winner_cfg = match (&r_a1, &r_a2) {
            (Ok(()), Err(tetherly_net::NetError::WrongPin)) => {
                assert!(host.is_trusted(c1.identity().device_id()));
                assert!(!host.is_trusted(c2.identity().device_id()));
                (c1.identity().device_id().clone(), c1_cfg)
            }
            (Err(tetherly_net::NetError::WrongPin), Ok(())) => {
                assert!(host.is_trusted(c2.identity().device_id()));
                assert!(!host.is_trusted(c1.identity().device_id()));
                (c2.identity().device_id().clone(), c2_cfg)
            }
            other => panic!("expected exactly one Ok and one WrongPin, got {other:?}"),
        };

        assert!(host.pin_if_fresh().is_none(), "PIN must be consumed once");
        assert_eq!(
            host.trusted().iter().filter(|p| !p.revoked).count(),
            1,
            "only one peer must be trusted in memory"
        );
        assert_eq!(
            crate::store::load_trust(&dir_host)
                .unwrap()
                .peers
                .values()
                .filter(|p| !p.revoked)
                .count(),
            1,
            "only one peer must be persisted to trusted.json"
        );
        assert_eq!(host.live_peers().len(), 1);
        drop(held_sessions);

        // Already-trusted peer resuming must succeed without consuming a newly armed PIN.
        let (winner_id, mut resume_cfg) = winner_cfg;
        resume_cfg.pin = None;
        host.disconnect_peer(winner_id.as_str()).await.unwrap();
        let pin2 = tetherly_core::pin::parse_pin("49307152").unwrap();
        host.set_pin(pin2);

        let (r_conn, r_acc) = tokio::join!(TcpStream::connect(addr), listener.accept());
        let s_resume_c = r_conn.unwrap();
        let (s_resume_h, a_resume) = r_acc.unwrap();
        let (res_acc, res_dial) = tokio::join!(
            host.accept_one(s_resume_h, a_resume),
            dial_session(s_resume_c, addr, &resume_cfg),
        );
        assert!(res_acc.is_ok(), "trusted resume must succeed: {res_acc:?}");
        assert!(res_dial.is_ok(), "trusted resume dial must succeed");
        assert!(
            host.pin_if_fresh().is_some(),
            "trusted resume must not consume new armed PIN"
        );

        host.shutdown();
        c1.shutdown();
        c2.shutdown();
        let _ = std::fs::remove_dir_all(dir_host);
        let _ = std::fs::remove_dir_all(dir_c1);
        let _ = std::fs::remove_dir_all(dir_c2);
    }
}
