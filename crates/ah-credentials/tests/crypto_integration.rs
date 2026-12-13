// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Integration tests for encryption & key management (M2)

use ah_credentials::{
    crypto::{
        KdfParams, cached_or_derive_key, decrypt_credential_data, encrypt_credential_data,
        rotate_account_key,
    },
    test_utils,
};
use password_hash::PasswordHash;
use serde_json::json;
use std::time::Duration;
use zeroize::Zeroizing;

/// Verifies that different KDF parameters produce different derived keys.
#[test]
fn test_kdf_parameter_variation_changes_keys() {
    let log = test_utils::setup_test_logging("crypto_kdf_variation");

    let params_a = KdfParams::secure_defaults().unwrap();
    let mut params_b = params_a.clone();
    params_b.iterations += 1;

    let key_a = ah_credentials::derive_key_from_passphrase("pass", &params_a).unwrap();
    let key_b = ah_credentials::derive_key_from_passphrase("pass", &params_b).unwrap();

    assert_ne!(
        &*key_a, &*key_b,
        "different params must yield different keys"
    );
    assert!(log.exists());
}

/// Tests key rotation re-encrypts data accessible only with new passphrase.
#[test]
fn test_rotation_reencrypts_with_new_passphrase() {
    let log = test_utils::setup_test_logging("crypto_rotation_reencrypts");

    let payload = json!({"token": "rotate-me", "meta": {"v": 1}});
    let encrypted_v1 = encrypt_credential_data(&payload, "old-pass", None).unwrap();

    // Rotate with a fresh salt/params
    let rotated = rotate_account_key("old-pass", "new-pass", &encrypted_v1, None).unwrap();

    // New passphrase should decrypt
    let decrypted = decrypt_credential_data(&rotated, "new-pass").unwrap();
    assert_eq!(payload, decrypted);

    // Old passphrase should fail on the rotated blob
    assert!(decrypt_credential_data(&rotated, "old-pass").is_err());
    assert!(log.exists());
}

/// Verifies encrypted envelope contains valid argon2id PHC string.
#[test]
fn test_phc_string_published_in_envelope() {
    let payload = json!({"token": "phc-check"});
    let encrypted = encrypt_credential_data(&payload, "super-secret", None).unwrap();

    let envelope: serde_json::Value = serde_json::from_slice(&encrypted).unwrap();
    let phc = envelope["kdf"]["phc"].as_str().unwrap();

    // Parse to ensure it is a valid PHC string with argon2id
    let parsed = PasswordHash::new(phc).unwrap();
    assert_eq!(parsed.algorithm.as_str(), "argon2id");
}

/// Tests that accessing cached key refreshes its TTL expiration.
#[test]
fn test_key_cache_refreshes_on_access() {
    let log = test_utils::setup_test_logging("crypto_cache_refresh");
    let mut cache = ah_credentials::KeyCache::with_ttl(Duration::from_secs(2));

    cache.store_key("acct".into(), Zeroizing::new(vec![7u8; 32]));

    // Access before expiry should refresh TTL
    std::thread::sleep(Duration::from_millis(100));
    assert!(cache.get_key("acct").is_some());

    // Because TTL refreshed, this should still be present
    // (250ms since refresh, well under the 2s TTL)
    std::thread::sleep(Duration::from_millis(250));
    assert!(cache.get_key("acct").is_some());

    // After a full TTL period it should expire
    std::thread::sleep(Duration::from_millis(2100));
    cache.clear_expired_keys();
    assert!(cache.get_key("acct").is_none());

    assert!(log.exists());
}

/// Verifies passphrase is prompted only once when key is cached.
#[test]
fn test_cli_prompt_not_repeated_with_cache() {
    let log = test_utils::setup_test_logging("crypto_prompt_not_repeated");
    let params = KdfParams::secure_defaults().unwrap();
    let mut cache = ah_credentials::KeyCache::with_ttl(Duration::from_secs(5));
    let mut prompts = 0;

    let mut provider = || {
        prompts += 1;
        Ok("super-secret".to_string())
    };

    let first = cached_or_derive_key("acct", &mut cache, &params, &mut provider).unwrap();
    let second = cached_or_derive_key("acct", &mut cache, &params, &mut provider).unwrap();

    assert_eq!(
        prompts, 1,
        "passphrase should be requested only once while cached"
    );
    assert_eq!(&*first, &*second);
    assert!(log.exists());
}

/// Tests that key cache respects TTL configured via CryptoTunables.
#[test]
fn test_config_driven_cache_ttl() {
    let mut cfg = ah_credentials::CredentialsConfig::default();
    cfg.crypto.cache_ttl_secs = 1; // 1 second TTL

    let mut cache = cfg.key_cache();
    assert_eq!(cache.ttl(), Duration::from_secs(1));

    cache.store_key("short".into(), Zeroizing::new(vec![1u8; 32]));
    std::thread::sleep(Duration::from_millis(1100));
    cache.clear_expired_keys();
    assert!(cache.get_key("short").is_none());
}

/// Ensures tampering with the sealed ciphertext causes decryption to fail.
///
/// M22: the v2 envelope uses a committing AEAD (XChaCha20-Poly1305) whose nonce
/// and authentication tag are embedded in the sealed `ciphertext` blob (the
/// standalone `nonce` field is empty for v2). Any mutation of that blob must be
/// rejected by `aead::open`.
#[test]
fn test_tampered_ciphertext_is_rejected() {
    let log = test_utils::setup_test_logging("crypto_tampered_ciphertext");

    let payload = json!({"token": "tamper"});
    let mut encrypted = encrypt_credential_data(&payload, "secure-pass", None).unwrap();

    // Parse to JSON and flip one byte of the base64 ciphertext to simulate
    // tampering with the sealed blob (embedded nonce + AEAD tag + body).
    let mut envelope: serde_json::Value = serde_json::from_slice(&encrypted).unwrap();
    let ciphertext = envelope["ciphertext"].as_str().unwrap();
    let mut tampered = ciphertext.as_bytes().to_vec();
    assert!(
        !tampered.is_empty(),
        "v2 envelope must carry a sealed ciphertext"
    );
    // Flip a byte near the middle so it stays valid base64 length-wise but
    // decodes to different bytes (or invalid base64) — either way `open` fails.
    let mid = tampered.len() / 2;
    tampered[mid] = if tampered[mid] == b'A' { b'B' } else { b'A' };
    envelope["ciphertext"] = serde_json::Value::String(String::from_utf8(tampered).unwrap());
    encrypted = serde_json::to_vec(&envelope).unwrap();

    let result = decrypt_credential_data(&encrypted, "secure-pass");
    assert!(result.is_err(), "tampered v2 ciphertext must be rejected");
    assert!(log.exists());
}

// ---------------------------------------------------------------------------
// Mutation-guided additions (storage and secret types follow-up pass).
// ---------------------------------------------------------------------------

/// Argon2id costs small enough for a test to derive a key in milliseconds.
/// Envelopes record their costs, so decryption derives with these too.
fn fast_kdf_params(salt: Vec<u8>) -> KdfParams {
    KdfParams {
        salt,
        memory_kib: 64,
        iterations: 1,
        parallelism: 1,
    }
}

/// A legacy (v1, pre-M22) envelope as M2-era builds wrote it: the payload
/// sealed with raw AES-256-GCM under the Argon2id key, the 96-bit nonce in
/// the envelope's own `nonce` field (module docs of `ah_credentials::crypto`).
/// `envelope_nonce` is what the envelope records; the payload itself is
/// always sealed under the first 12 bytes of it.
fn legacy_v1_envelope(
    payload: &serde_json::Value,
    passphrase: &str,
    cipher_name: &str,
    envelope_nonce: &[u8],
) -> Vec<u8> {
    use aes_gcm::aead::{Aead as _, KeyInit as _};
    use base64::Engine as _;

    let params = fast_kdf_params(vec![0x5a; 16]);
    let key = ah_credentials::derive_key_from_passphrase(passphrase, &params).unwrap();
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(&key).unwrap();
    let plaintext = serde_json::to_vec(payload).unwrap();
    let sealed = cipher
        .encrypt(
            aes_gcm::Nonce::from_slice(&envelope_nonce[..12]),
            plaintext.as_ref(),
        )
        .unwrap();
    let b64 = base64::engine::general_purpose::STANDARD;
    serde_json::to_vec(&json!({
        "version": 1,
        "cipher": cipher_name,
        "kdf": {
            "algorithm": "argon2id",
            "phc": "",
            "salt": b64.encode(&params.salt),
            "memory_kib": params.memory_kib,
            "iterations": params.iterations,
            "parallelism": params.parallelism,
        },
        "nonce": b64.encode(envelope_nonce),
        "ciphertext": b64.encode(sealed),
    }))
    .unwrap()
}

/// Rewrite one top-level field of an envelope.
fn with_envelope_field(encrypted: &[u8], field: &str, value: serde_json::Value) -> Vec<u8> {
    let mut envelope: serde_json::Value = serde_json::from_slice(encrypted).unwrap();
    envelope[field] = value;
    serde_json::to_vec(&envelope).unwrap()
}

/// Credentials written before M22 (v1 envelopes, raw AES-256-GCM) stay
/// readable: the crypto module promises "`1` (legacy, still readable)". A
/// wrong passphrase still fails, and a v1 envelope whose recorded nonce is
/// not 96 bits is refused as an encryption error rather than handed to the
/// cipher.
#[test]
fn legacy_v1_envelope_still_decrypts() {
    let log = test_utils::setup_test_logging("crypto_legacy_v1_envelope");
    let payload = json!({"token": "legacy-v1", "meta": {"written_by": "m2"}});
    let nonce = [0x11u8; 12];

    let v1 = legacy_v1_envelope(&payload, "old-build-pass", "AES-256-GCM", &nonce);
    assert_eq!(
        decrypt_credential_data(&v1, "old-build-pass").unwrap(),
        payload,
        "a v1 envelope must still decrypt to its payload; log: {}",
        log.display()
    );
    assert!(
        decrypt_credential_data(&v1, "another-pass").is_err(),
        "a v1 envelope must not open under another passphrase"
    );

    let long_nonce = [0x11u8; 16];
    let bad_nonce = legacy_v1_envelope(&payload, "old-build-pass", "AES-256-GCM", &long_nonce);
    let error = decrypt_credential_data(&bad_nonce, "old-build-pass")
        .expect_err("a v1 envelope with a 128-bit nonce must be refused");
    assert!(
        matches!(error, ah_credentials::Error::Encryption(_)),
        "a malformed v1 nonce must be an encryption error, got {error:?}"
    );
}

/// An envelope's version and cipher must agree: each version opens only
/// with its own cipher, and an unknown version is refused, so a relabelled
/// envelope is never fed to the wrong AEAD.
#[test]
fn envelope_version_and_cipher_must_agree() {
    let log = test_utils::setup_test_logging("crypto_version_cipher_agree");
    let payload = json!({"token": "labelled"});

    let v1 = legacy_v1_envelope(&payload, "pass", "AES-256-GCM", &[0x22u8; 12]);
    let v1_as_xchacha = with_envelope_field(&v1, "cipher", json!("XChaCha20-Poly1305"));
    assert!(
        decrypt_credential_data(&v1_as_xchacha, "pass").is_err(),
        "a v1 envelope labelled with the v2 cipher must be refused; log: {}",
        log.display()
    );

    let v2 =
        encrypt_credential_data(&payload, "pass", Some(fast_kdf_params(vec![3u8; 16]))).unwrap();
    assert_eq!(decrypt_credential_data(&v2, "pass").unwrap(), payload);
    let v2_as_aes = with_envelope_field(&v2, "cipher", json!("AES-256-GCM"));
    assert!(
        decrypt_credential_data(&v2_as_aes, "pass").is_err(),
        "a v2 envelope labelled with the v1 cipher must be refused"
    );
    let v3 = with_envelope_field(&v2, "version", json!(3));
    assert!(
        decrypt_credential_data(&v3, "pass").is_err(),
        "an unknown envelope version must be refused"
    );
}

/// A passphrase change re-encrypts an envelope under the new passphrase,
/// keeping its Argon2id costs with a fresh salt (CRED-AREQ12); an envelope
/// the current passphrase does not open, or bytes that are not an envelope,
/// come back as `None` for the caller to leave alone.
#[test]
fn reencrypt_keeps_costs_with_a_fresh_salt() {
    use ah_credentials::crypto::reencrypt_credential_data;

    let log = test_utils::setup_test_logging("crypto_reencrypt_costs");
    let payload = json!({"token": "reencrypt-me"});
    let original =
        encrypt_credential_data(&payload, "current", Some(fast_kdf_params(vec![4u8; 16]))).unwrap();

    let reencrypted = reencrypt_credential_data(&original, "current", "new")
        .unwrap()
        .expect("the current passphrase opens the envelope");
    assert_eq!(
        decrypt_credential_data(&reencrypted, "new").unwrap(),
        payload,
        "the re-encrypted envelope must open under the new passphrase; log: {}",
        log.display()
    );
    assert!(decrypt_credential_data(&reencrypted, "current").is_err());

    let before: serde_json::Value = serde_json::from_slice(&original).unwrap();
    let after: serde_json::Value = serde_json::from_slice(&reencrypted).unwrap();
    for cost in ["memory_kib", "iterations", "parallelism"] {
        assert_eq!(
            after["kdf"][cost], before["kdf"][cost],
            "re-encryption must keep the Argon2id {cost}"
        );
    }
    assert_ne!(
        after["kdf"]["salt"], before["kdf"]["salt"],
        "re-encryption must draw a fresh salt"
    );

    assert!(
        reencrypt_credential_data(&original, "wrong", "new").unwrap().is_none(),
        "an envelope the current passphrase does not open must be left alone"
    );
    assert!(
        reencrypt_credential_data(b"{\"token\":\"plain\"}", "current", "new")
            .unwrap()
            .is_none(),
        "bytes that are not an envelope must be left alone"
    );
}

/// The key cache's defaults and housekeeping: a new (or default) cache is
/// empty with the documented 15-minute TTL; `len`/`is_empty` count stored
/// keys; `clear_expired_keys` evicts expired keys without a lookup and keeps
/// live ones; `purge` drops everything.
#[test]
fn key_cache_defaults_and_housekeeping() {
    let log = test_utils::setup_test_logging("crypto_key_cache_housekeeping");
    for cache in [
        ah_credentials::KeyCache::new(),
        ah_credentials::KeyCache::default(),
    ] {
        assert_eq!(
            cache.ttl(),
            Duration::from_secs(15 * 60),
            "log: {}",
            log.display()
        );
        assert!(cache.is_empty());
        assert_eq!(cache.len(), 0);
    }

    let mut cache = ah_credentials::KeyCache::with_ttl(Duration::from_secs(3600));
    cache.store_key("first".into(), Zeroizing::new(vec![1u8; 32]));
    cache.store_key("second".into(), Zeroizing::new(vec![2u8; 32]));
    assert_eq!(cache.len(), 2);
    assert!(!cache.is_empty());

    // Live keys survive an explicit sweep.
    cache.clear_expired_keys();
    assert_eq!(cache.len(), 2, "unexpired keys must survive the sweep");

    cache.purge();
    assert!(cache.is_empty(), "purge must drop every key");
    assert_eq!(cache.len(), 0);
    assert!(cache.get_key("first").is_none());

    // Expired keys are evicted by the sweep itself, without any lookup.
    let mut short = ah_credentials::KeyCache::with_ttl(Duration::from_millis(1));
    short.store_key("stale".into(), Zeroizing::new(vec![3u8; 32]));
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(short.len(), 1, "nothing is evicted before the sweep");
    short.clear_expired_keys();
    assert!(short.is_empty(), "the sweep must evict expired keys");
}
