// SPDX-License-Identifier: Apache-2.0 OR MIT

use crate::error::CryptoError;
use crate::identity::pairing_salt;
use argon2::{Algorithm, Argon2, Params, Version};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

pub const ARGON2_M_KIB: u32 = 64 * 1024;
pub const ARGON2_T: u32 = 3;
pub const ARGON2_P: u32 = 1;
pub const ARGON2_OUT: usize = 32;

pub fn argon2id_pin(pin_ascii: &[u8], salt: &[u8; 32]) -> Result<[u8; 32], CryptoError> {
    let params = Params::new(ARGON2_M_KIB, ARGON2_T, ARGON2_P, Some(ARGON2_OUT))
        .map_err(|e| CryptoError::Argon2(e.to_string()))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut out = [0u8; 32];
    argon.hash_password_into(pin_ascii, salt, &mut out)?;
    Ok(out)
}

pub fn derive_pair_password(
    pin_ascii: &[u8],
    id_pk_a: &[u8; 32],
    id_pk_b: &[u8; 32],
) -> Result<[u8; 32], CryptoError> {
    let salt = pairing_salt(id_pk_a, id_pk_b);
    argon2id_pin(pin_ascii, &salt)
}

/// Fill `dest` with cryptographically secure random bytes from the OS CSPRNG.
pub fn fill_random(dest: &mut [u8]) -> Result<(), CryptoError> {
    getrandom::getrandom(dest).map_err(|_| CryptoError::Rng)
}

/// Generate a fresh 32-byte per-transfer secret `file_key` from the OS CSPRNG.
///
/// Transported exclusively inside a Noise-encrypted `FileOffer` frame when the
/// peer advertises `filekey=1`, then fed into [`file_token_v2`] so the file
/// data channel key is secret and independent of the public Noise transcript
/// hash (surviving in-band `TAG_REKEY` rotations).
pub fn random_file_key() -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0u8; 32]);
    getrandom::getrandom(&mut *key).expect("OS CSPRNG unavailable");
    key
}

/// Derive a 32-byte ChaCha20-Poly1305 file-channel key from a secret
/// per-transfer `file_key` and `transfer_id`.
///
/// Uses `HKDF-SHA256(salt = "tetherly-file-v2", ikm = file_key)` expanded with
/// `info = "tetherly-file-v2" || transfer_id`.
pub fn file_token_v2(file_key: &[u8; 32], transfer_id: &[u8]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(Some(b"tetherly-file-v2"), file_key);
    let mut out = [0u8; 32];
    let mut info = Vec::with_capacity(b"tetherly-file-v2".len() + transfer_id.len());
    info.extend_from_slice(b"tetherly-file-v2");
    info.extend_from_slice(transfer_id);
    hk.expand(&info, &mut out).expect("hkdf 32");
    out
}

/// Legacy v1 file-channel key derivation from the Noise handshake hash.
///
/// DEPRECATED: kept strictly for rolling-upgrade compatibility with legacy
/// peers that do not advertise `filekey=1`. The Noise handshake hash `h` is a
/// transcript hash rather than a fresh per-transfer secret and changes across
/// in-band `TAG_REKEY` rotations. Upgraded peers MUST negotiate `filekey=1`,
/// generate a secret per-transfer key via [`random_file_key`], and derive the
/// channel key with [`file_token_v2`].
pub fn file_token(ck: &[u8], transfer_id: &[u8]) -> [u8; 32] {
    let hk = Hkdf::<Sha256>::new(None, ck);
    let mut out = [0u8; 32];
    let mut info = Vec::from(b"tetherly-file-v1".as_slice());
    info.extend_from_slice(transfer_id);
    hk.expand(&info, &mut out).expect("hkdf 32");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn salt_is_order_invariant() {
        let a = [1u8; 32];
        let b = [9u8; 32];
        assert_eq!(pairing_salt(&a, &b), pairing_salt(&b, &a));
        assert_ne!(pairing_salt(&a, &b), pairing_salt(&a, &a));
    }

    #[test]
    fn file_token_v2_is_secret_and_domain_separated_from_handshake_hash() {
        let handshake_hash = [0x42u8; 32];
        let tid = b"tr_0123456789abcdef";
        let key1 = random_file_key();
        let key2 = random_file_key();
        assert_ne!(&*key1, &[0u8; 32]);
        assert_ne!(
            &*key1, &*key2,
            "CSPRNG must produce distinct per-transfer keys"
        );

        let legacy = file_token(&handshake_hash, tid);
        let v2_from_hh = file_token_v2(&handshake_hash, tid);
        let v2_k1 = file_token_v2(&key1, tid);
        let v2_k2 = file_token_v2(&key2, tid);
        let v2_other_tid = file_token_v2(&key1, b"tr_fedcba9876543210");

        // Domain separation even if inputs happened to coincide:
        assert_ne!(legacy, v2_from_hh);
        // Secret key makes token independent of public handshake_hash:
        assert_ne!(legacy, v2_k1);
        assert_ne!(v2_from_hh, v2_k1);
        // Distinct keys and distinct transfer IDs produce distinct tokens:
        assert_ne!(v2_k1, v2_k2);
        assert_ne!(v2_k1, v2_other_tid);
        // Deterministic for identical (file_key, transfer_id):
        assert_eq!(v2_k1, file_token_v2(&key1, tid));
    }
}
