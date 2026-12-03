// SPDX-License-Identifier: Apache-2.0 OR MIT
//! ChaCha20-Poly1305 helpers for the file data channel.

use crate::error::CryptoError;
use chacha20poly1305::aead::{Aead, AeadInPlace, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};

/// Reusable ChaCha20-Poly1305 key schedule for bulk file transfers so key setup
/// and output heap buffers can be reused across every 64 KiB chunk.
pub struct FileCipher(ChaCha20Poly1305);

impl FileCipher {
    pub fn new(key: &[u8; 32]) -> Self {
        Self(ChaCha20Poly1305::new(Key::from_slice(key)))
    }

    /// Encrypt `plaintext` and append ciphertext+tag onto `out`.
    pub fn seal_append(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        plaintext: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), CryptoError> {
        let base = out.len();
        out.extend_from_slice(plaintext);
        let tag = self
            .0
            .encrypt_in_place_detached(Nonce::from_slice(nonce), aad, &mut out[base..])
            .map_err(|_| CryptoError::PairBind)?;
        out.extend_from_slice(tag.as_slice());
        Ok(())
    }

    /// Decrypt `ciphertext` (ciphertext + 16-byte tag) into `out` (clearing `out` first).
    pub fn open_into(
        &self,
        nonce: &[u8; 12],
        aad: &[u8],
        ciphertext: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<(), CryptoError> {
        const TAG_LEN: usize = 16;
        if ciphertext.len() < TAG_LEN {
            return Err(CryptoError::PairBind);
        }
        let split = ciphertext.len() - TAG_LEN;
        out.clear();
        out.extend_from_slice(&ciphertext[..split]);
        let tag = chacha20poly1305::Tag::from_slice(&ciphertext[split..]);
        self.0
            .decrypt_in_place_detached(Nonce::from_slice(nonce), aad, out, tag)
            .map_err(|_| {
                out.clear();
                CryptoError::PairBind
            })
    }
}

pub fn aead_seal(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| CryptoError::PairBind)
}

pub fn aead_open(
    key: &[u8; 32],
    nonce: &[u8; 12],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let cipher = ChaCha20Poly1305::new(Key::from_slice(key));
    cipher
        .decrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map_err(|_| CryptoError::PairBind)
}

pub fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let key = [9u8; 32];
        let n = counter_nonce(1);
        let ct = aead_seal(&key, &n, b"tid", b"hello").unwrap();
        assert_eq!(aead_open(&key, &n, b"tid", &ct).unwrap(), b"hello");
        assert!(aead_open(&key, &n, b"no", &ct).is_err());
    }

    #[test]
    fn file_cipher_reuses_buffers_and_rejects_tamper() {
        let key = [7u8; 32];
        let cipher = FileCipher::new(&key);
        let nonce = counter_nonce(5);
        let mut frame = Vec::from([0u8; 4]);
        cipher
            .seal_append(&nonce, b"aad", b"chunk-payload", &mut frame)
            .unwrap();
        let mut pt = Vec::new();
        cipher
            .open_into(&nonce, b"aad", &frame[4..], &mut pt)
            .unwrap();
        assert_eq!(pt, b"chunk-payload");
        assert!(cipher
            .open_into(&nonce, b"bad", &frame[4..], &mut pt)
            .is_err());
        assert!(pt.is_empty());
    }
}
