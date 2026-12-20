// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Noise_IK_25519_ChaChaPoly_BLAKE2s.
//!
//! `snow` 0.9 `TransportState` has no `rekey()`. After 2^24 transport messages
//! or 3600s, rebuild a fresh IK handshake (same static keys). Do not invent a
//! custom rekey.

use crate::error::CryptoError;
use crate::identity::Identity;
use sha2::{Digest, Sha256};
use snow::{Builder, HandshakeState, TransportState};
use tetherly_core::hello::Hello;

pub const NOISE_PATTERN: &str = "Noise_IK_25519_ChaChaPoly_BLAKE2s";
pub const REKEY_AFTER_MSGS: u64 = 1 << 24;
pub const REKEY_AFTER_SECS: u64 = 3600;

pub fn prologue(hello_a: &Hello, hello_b: &Hello) -> Result<[u8; 32], CryptoError> {
    let (first, second) = if hello_a.device_id.as_str() <= hello_b.device_id.as_str() {
        (hello_a, hello_b)
    } else {
        (hello_b, hello_a)
    };
    let mut h = Sha256::new();
    h.update(&first.to_canonical_bytes()?);
    h.update(&second.to_canonical_bytes()?);
    Ok(h.finalize().into())
}

/// Derive a domain-bound prologue for an in-band `TAG_REKEY` handshake by
/// binding `base_prologue` to the active transport's `handshake_hash`:
/// `SHA256(base_prologue || handshake_hash)`.
///
/// Prevents an initial or prior handshake's `m1` from being replayed as a
/// `TAG_REKEY` message on an active session.
pub fn rekey_prologue(base_prologue: &[u8; 32], handshake_hash: &[u8; 32]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(base_prologue);
    h.update(handshake_hash);
    h.finalize().into()
}

fn builder(prologue: &[u8]) -> Result<Builder<'_>, CryptoError> {
    let params = NOISE_PATTERN.parse()?;
    Ok(Builder::new(params).prologue(prologue))
}

pub struct NoiseHandshake {
    state: HandshakeState,
}

impl NoiseHandshake {
    pub fn initiator(
        local: &Identity,
        remote_n_pk: &[u8; 32],
        prologue: &[u8; 32],
    ) -> Result<Self, CryptoError> {
        let state = builder(prologue)?
            .local_private_key(local.n_sk())
            .remote_public_key(remote_n_pk)
            .build_initiator()?;
        Ok(Self { state })
    }

    pub fn responder(local: &Identity, prologue: &[u8; 32]) -> Result<Self, CryptoError> {
        let state = builder(prologue)?
            .local_private_key(local.n_sk())
            .build_responder()?;
        Ok(Self { state })
    }

    pub fn write_message(&mut self, payload: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut buf = vec![0u8; 65535];
        let n = self.state.write_message(payload, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn read_message(&mut self, msg: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut buf = vec![0u8; 65535];
        let n = self.state.read_message(msg, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn is_handshake_finished(&self) -> bool {
        self.state.is_handshake_finished()
    }

    /// The peer's static public key, once it has been received. In `Noise_IK`
    /// the **responder** learns the initiator's static from message 1; the
    /// caller MUST compare it to the key it trusts, or a peer that replays a
    /// trusted `Hello` (public) while running IK with its own static would be
    /// accepted as that trusted peer.
    pub fn remote_static(&self) -> Option<&[u8]> {
        self.state.get_remote_static()
    }

    pub fn into_transport(self) -> Result<NoiseTransport, CryptoError> {
        let mut hash = [0u8; 32];
        let raw = self.state.get_handshake_hash();
        let n = raw.len().min(32);
        hash[..n].copy_from_slice(&raw[..n]);
        Ok(NoiseTransport {
            state: self.state.into_transport_mode()?,
            msgs: 0,
            started_unix: 0,
            handshake_hash: hash,
        })
    }
}

pub struct NoiseTransport {
    state: TransportState,
    msgs: u64,
    started_unix: u64,
    handshake_hash: [u8; 32],
}

impl NoiseTransport {
    pub fn set_started(&mut self, unix: u64) {
        self.started_unix = unix;
    }

    pub fn encrypt(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut buf = vec![0u8; plaintext.len() + 16 + 32];
        let n = self.state.write_message(plaintext, &mut buf)?;
        buf.truncate(n);
        self.msgs = self.msgs.saturating_add(1);
        Ok(buf)
    }

    pub fn decrypt(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let mut buf = vec![0u8; ciphertext.len()];
        let n = self.state.read_message(ciphertext, &mut buf)?;
        buf.truncate(n);
        self.msgs = self.msgs.saturating_add(1);
        Ok(buf)
    }

    pub fn needs_rekey(&self, now_unix: u64) -> bool {
        self.msgs >= REKEY_AFTER_MSGS
            || (self.started_unix > 0
                && now_unix.saturating_sub(self.started_unix) >= REKEY_AFTER_SECS)
    }

    /// Test-only: mark the transport as having hit the message limit so a
    /// rekey is due on the next send/recv. Production never calls this; it
    /// exists so the rekey path can be exercised without 2^16 real frames.
    #[doc(hidden)]
    pub fn debug_force_rekey_due(&mut self) {
        self.msgs = REKEY_AFTER_MSGS;
    }

    /// Noise chaining key / handshake hash. Used to HKDF the file-channel token.
    pub fn handshake_hash(&self) -> &[u8; 32] {
        &self.handshake_hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::Identity;

    #[test]
    fn ik_roundtrip() {
        let a = Identity::from_secrets([11u8; 32], [12u8; 32]);
        let b = Identity::from_secrets([21u8; 32], [22u8; 32]);
        let ha = a.hello("a", "linux", &["notify"]);
        let hb = b.hello("b", "linux", &["notify"]);
        let p = prologue(&ha, &hb).unwrap();
        let mut init = NoiseHandshake::initiator(&a, b.n_pk(), &p).unwrap();
        let mut resp = NoiseHandshake::responder(&b, &p).unwrap();
        let m1 = init.write_message(b"").unwrap();
        resp.read_message(&m1).unwrap();
        let m2 = resp.write_message(b"").unwrap();
        init.read_message(&m2).unwrap();
        assert!(init.is_handshake_finished());
        assert!(resp.is_handshake_finished());
        let mut ta = init.into_transport().unwrap();
        let mut tb = resp.into_transport().unwrap();
        let ct = ta.encrypt(b"ping").unwrap();
        assert_eq!(tb.decrypt(&ct).unwrap(), b"ping");
        ta.set_started(1_000);
        assert!(!ta.needs_rekey(1_000 + 3_599));
        assert!(ta.needs_rekey(1_000 + 3_600));
    }

    #[test]
    fn prologue_covers_hello_name() {
        let a = Identity::from_secrets([11u8; 32], [12u8; 32]);
        let b = Identity::from_secrets([21u8; 32], [22u8; 32]);
        let ha = a.hello("a", "linux", &["notify"]);
        let hb = b.hello("b", "linux", &["notify"]);
        let mut hb_mitm = hb.clone();
        hb_mitm.name = "evil-alias".into();
        assert_ne!(
            prologue(&ha, &hb).unwrap(),
            prologue(&ha, &hb_mitm).unwrap()
        );
    }

    #[test]
    fn wrong_static_fails() {
        let a = Identity::from_secrets([11u8; 32], [12u8; 32]);
        let b = Identity::from_secrets([21u8; 32], [22u8; 32]);
        let c = Identity::from_secrets([31u8; 32], [32u8; 32]);
        let ha = a.hello("a", "linux", &["notify"]);
        let hb = b.hello("b", "linux", &["notify"]);
        let p = prologue(&ha, &hb).unwrap();
        let mut init = NoiseHandshake::initiator(&a, c.n_pk(), &p).unwrap();
        let mut resp = NoiseHandshake::responder(&b, &p).unwrap();
        let m1 = init.write_message(b"").unwrap();
        assert!(resp.read_message(&m1).is_err());
    }

    #[test]
    fn responder_learns_the_initiator_static() {
        // In IK the responder must be able to read the initiator's static key
        // from message 1 and compare it to the key it trusts. Without this the
        // responder would accept ANY initiator that replayed a trusted Hello,
        // even one running IK with an unrelated static key.
        let a = Identity::from_secrets([11u8; 32], [12u8; 32]);
        let b = Identity::from_secrets([21u8; 32], [22u8; 32]);
        let c = Identity::from_secrets([31u8; 32], [32u8; 32]);
        let ha = a.hello("a", "linux", &["notify"]);
        let hb = b.hello("b", "linux", &["notify"]);
        let p = prologue(&ha, &hb).unwrap();

        // Attacker C replays A's public Hello (same prologue) but uses its own
        // static.The responder must see C's static, not A's, after message 1.
        let mut atk = NoiseHandshake::initiator(&c, b.n_pk(), &p).unwrap();
        let mut resp = NoiseHandshake::responder(&b, &p).unwrap();
        let m1 = atk.write_message(b"").unwrap();
        resp.read_message(&m1).unwrap();
        assert_eq!(resp.remote_static(), Some(c.n_pk().as_slice()));
        assert_ne!(resp.remote_static(), Some(a.n_pk().as_slice()));

        // And for the honest initiator it exposes A's key.
        let mut good = NoiseHandshake::initiator(&a, b.n_pk(), &p).unwrap();
        let mut resp2 = NoiseHandshake::responder(&b, &p).unwrap();
        resp2
            .read_message(&good.write_message(b"").unwrap())
            .unwrap();
        assert_eq!(resp2.remote_static(), Some(a.n_pk().as_slice()));
    }

    #[test]
    fn rekey_prologue_binds_active_handshake_hash() {
        let base = [0x11u8; 32];
        let hh1 = [0x22u8; 32];
        let hh2 = [0x33u8; 32];
        let rp1 = rekey_prologue(&base, &hh1);
        let rp2 = rekey_prologue(&base, &hh2);
        assert_ne!(rp1, base);
        assert_ne!(rp1, rp2);
        assert_eq!(rp1, rekey_prologue(&base, &hh1));
    }
}
