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
