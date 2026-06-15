// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Property tests for the envelope / AEAD layer.
//!
//! Over randomly generated plaintexts and keys we assert the three core AEAD
//! security properties from the design's Testing Strategy:
//! - **decrypt inverts encrypt** for the right key;
//! - **wrong key always fails**;
//! - **any single tampered byte always fails** (tamper detection), including the
//!   header bytes (algorithm id, nonce, commitment tag).

use ah_vault_crypto::aead::{AeadAlg, open, seal};
use ah_vault_crypto::key::{KEY_LEN, SymmetricKey};
use proptest::prelude::*;

fn key_strategy() -> impl Strategy<Value = [u8; KEY_LEN]> {
    prop::array::uniform32(any::<u8>())
}

fn alg_strategy() -> impl Strategy<Value = AeadAlg> {
    prop_oneof![Just(AeadAlg::XChaCha20Poly1305), Just(AeadAlg::Aes256Gcm),]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    #[test]
    fn proptest_envelope_roundtrip_and_wrong_key_fails(
        plaintext in prop::collection::vec(any::<u8>(), 0..512),
        aad in prop::collection::vec(any::<u8>(), 0..64),
        key_bytes in key_strategy(),
        other_key_bytes in key_strategy(),
        alg in alg_strategy(),
        tamper_idx in any::<usize>(),
        tamper_xor in 1u8..=255u8,
    ) {
        let key = SymmetricKey::from_bytes(key_bytes);
        let blob = seal(alg, &key, &plaintext, &aad).unwrap();

        // 1. Decrypt inverts encrypt for the right key + aad.
        let opened = open(&key, &blob, &aad).unwrap();
        prop_assert_eq!(opened, plaintext.clone());

        // 2. A wrong key always fails — unless the random keys happen to collide
        //    (astronomically unlikely, but we guard to keep the property total).
        if key_bytes != other_key_bytes {
            let wrong = SymmetricKey::from_bytes(other_key_bytes);
            prop_assert!(open(&wrong, &blob, &aad).is_err());
        }

        // 3. Any single tampered byte fails (covers header: magic/format/alg/
        //    nonce/commitment, and the AEAD ciphertext+tag).
        let idx = tamper_idx % blob.len();
        let mut tampered = blob.clone();
        tampered[idx] ^= tamper_xor;
        prop_assert!(open(&key, &tampered, &aad).is_err());

        // Bonus: changing the aad always fails.
        let mut other_aad = aad.clone();
        other_aad.push(0xFF);
        prop_assert!(open(&key, &blob, &other_aad).is_err());
    }
}
