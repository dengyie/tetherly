// SPDX-License-Identifier: Apache-2.0 OR MIT
//! Identity, Argon2id, SPAKE2, encrypted PairBind, Noise IK. No sockets.

#![forbid(unsafe_code)]

pub mod aead;
pub mod error;
pub mod identity;
pub mod kdf;
pub mod noise;
pub mod pairbind;
pub mod spake;
// Frozen Phase 0 test vectors carry fixed secret seeds; keep them out of the
// shipped library and available only to tests.
#[cfg(test)]
pub mod vectors;

pub use aead::{aead_open, aead_seal, counter_nonce, FileCipher};
pub use error::CryptoError;
pub use identity::Identity;
pub use kdf::{
    argon2id_pin, derive_pair_password, file_token, file_token_v2, fill_random, random_file_key,
};
pub use noise::{prologue, rekey_prologue, NoiseHandshake, NoiseTransport, NOISE_PATTERN};
pub use pairbind::{decrypt_pairbind, encrypt_pairbind, PairBind, PairBindRole};
pub use spake::SpakeRole;
pub use zeroize::Zeroizing;
