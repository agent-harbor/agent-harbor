// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fixture helper: store cookie values the way Chromium's `v10` OSCrypt does, so
//! an import test can prove the OS browser keystore key is resolved (and how
//! often) without touching any real keychain.
//!
//! The password is invented and reaches the real `ah` binary through its
//! explicit-password override (`AH_CHROME_SAFE_STORAGE_PASSWORD`), which makes
//! it the only key source on every OS. Format:
//! `"v10" || AES-128-CBC(key, iv = 16 x 0x20, SHA-256(host_key) || value)` with
//! `key = PBKDF2-HMAC-SHA1(password, "saltysalt", 1003, 16)`
//! (<https://source.chromium.org/chromium/chromium/src/+/main:components/os_crypt/>).

#![allow(dead_code)] // each including test uses a subset

use rusqlite::Connection;
use std::path::Path;

/// The invented Safe Storage password the fixtures are encrypted under.
pub const SAFE_STORAGE_PASSWORD: &str = "invented-safe-storage-password";
/// Environment variable through which `ah` receives it.
pub const SAFE_STORAGE_PASSWORD_ENV: &str = "AH_CHROME_SAFE_STORAGE_PASSWORD";

/// Encrypt `value` for `host_key` as a `v10` blob.
pub fn encrypt_v10(host_key: &str, value: &str) -> Vec<u8> {
    use aes::Aes128;
    use aes::cipher::{BlockEncryptMut, KeyIvInit, block_padding::Pkcs7};
    use sha2::{Digest, Sha256};

    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(
        SAFE_STORAGE_PASSWORD.as_bytes(),
        b"saltysalt",
        1003,
        &mut key,
    );
    let mut plaintext = Sha256::digest(host_key.as_bytes()).to_vec();
    plaintext.extend_from_slice(value.as_bytes());
    let ciphertext = cbc::Encryptor::<Aes128>::new(&key.into(), &[0x20u8; 16].into())
        .encrypt_padded_vec_mut::<Pkcs7>(&plaintext);
    let mut blob = b"v10".to_vec();
    blob.extend_from_slice(&ciphertext);
    blob
}

/// Insert `(host, name, value)` rows into an existing Chromium `cookies` table
/// with an empty `value` column and the encrypted blob only, as a real Chrome
/// stores them.
pub fn insert_encrypted_cookies(db_path: &Path, expires_utc: i64, cookies: &[(&str, &str, &str)]) {
    let conn = Connection::open(db_path).unwrap();
    for (host, name, value) in cookies {
        conn.execute(
            "INSERT INTO cookies (creation_utc, host_key, name, value, encrypted_value, expires_utc)
             VALUES (0, ?1, ?2, '', ?3, ?4)",
            rusqlite::params![host, name, encrypt_v10(host, value), expires_utc],
        )
        .unwrap();
    }
}
