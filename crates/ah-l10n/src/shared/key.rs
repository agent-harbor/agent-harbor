// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Message keys (specs/Localization.md § Message API, "Keys").
//!
//! A key is the first eight bytes, read big-endian, of SHA-256 over the UTF-8
//! string `"l10n-msg-1" 0x00 domain 0x00 …`. The same derivation runs in Nim,
//! Rust and TypeScript; `l10n/key-vectors.toml` (written by an independent
//! Python reference, `l10n/tools/l10n_vectors.py`) pins it.
//!
//! This file is compiled into both `ah-l10n` and `ah-l10n-macros` through
//! `#[path]`, so the macros and the extractor cannot derive different keys.

use sha2::{Digest, Sha256};
use unicode_normalization::UnicodeNormalization;

/// Version tag that starts every hashed string.
const TAG: &[u8] = b"l10n-msg-1";

/// Lower-case Crockford base32 alphabet of the catalog spelling.
const CROCKFORD: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Number of base-32 digits in a spelling: 13 x 5 bits covers 64 bits, so
/// the most significant digit is 0 to f.
const SPELLING_DIGITS: usize = 13;

/// Normalizes a message text before hashing: each CR LF becomes LF, then NFC.
/// Nothing else is normalized (whitespace and case are part of the text).
pub fn normalize_text(text: &str) -> String {
    text.replace("\r\n", "\n").nfc().collect()
}

fn digest(parts: &[&str]) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(TAG);
    for part in parts {
        hasher.update([0u8]);
        hasher.update(part.as_bytes());
    }
    let out = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&out[..8]);
    u64::from_be_bytes(first)
}

/// Key of a source-text literal (`t!`): domain `lit`, then `ctx 0x00 text`.
/// An absent context is the empty string; the context is not normalized.
pub fn literal_key(ctx: Option<&str>, text: &str) -> u64 {
    digest(&["lit", ctx.unwrap_or(""), &normalize_text(text)])
}

/// Key of a typed ID, or of a literal with an explicit `id`: domain `id`.
pub fn id_key(id: &str) -> u64 {
    digest(&["id", id])
}

/// Key of a plural helper (`tn!`): domain `tn`, then
/// `ctx 0x00 count-argument-name 0x00 singular 0x00 plural`, so the key does
/// not depend on the message syntax the helper generates.
pub fn plural_key(ctx: Option<&str>, count: &str, singular: &str, plural: &str) -> u64 {
    digest(&[
        "tn",
        ctx.unwrap_or(""),
        count,
        &normalize_text(singular),
        &normalize_text(plural),
    ])
}

/// Catalog spelling of a key: `t-` and 13 lower-case Crockford base32 digits,
/// most significant first. It is a valid Fluent identifier.
pub fn spell(key: u64) -> String {
    let mut out = String::with_capacity(2 + SPELLING_DIGITS);
    out.push_str("t-");
    for digit in (0..SPELLING_DIGITS).rev() {
        let value = (key >> (5 * digit)) & 31;
        out.push(char::from(CROCKFORD[value as usize]));
    }
    out
}

/// Parses a catalog spelling back into its key; `None` for anything that is
/// not `t-` and 13 digits of the alphabet with a value that fits 64 bits.
pub fn parse_spelling(spelling: &str) -> Option<u64> {
    let digits = spelling.strip_prefix("t-")?;
    if digits.len() != SPELLING_DIGITS {
        return None;
    }
    let mut value: u128 = 0;
    for byte in digits.bytes() {
        let index = CROCKFORD.iter().position(|c| *c == byte)?;
        value = (value << 5) | index as u128;
    }
    u64::try_from(value).ok()
}
