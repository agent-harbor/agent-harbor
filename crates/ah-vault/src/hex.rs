// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Minimal hex (de)serialization for on-disk ciphertext/public-key fields.
//!
//! The vault's on-disk headers (`umk.json`, `vault/objects/*.json`) store
//! opaque byte blobs. We hex-encode them so the files are diff-friendly and free
//! of base64 padding ambiguity. This is a self-contained codec (no extra
//! dependency) used via `#[serde(with = "...")]`.

/// Hex-encode bytes to a lowercase string.
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from_digit((b >> 4) as u32, 16).unwrap_or('0'));
        out.push(char::from_digit((b & 0xf) as u32, 16).unwrap_or('0'));
    }
    out
}

/// Decode a lowercase/uppercase hex string to bytes.
pub fn decode(s: &str) -> Result<Vec<u8>, &'static str> {
    if !s.len().is_multiple_of(2) {
        return Err("odd-length hex string");
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(s.len() / 2);
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes[i] as char).to_digit(16).ok_or("invalid hex digit")?;
        let lo = (bytes[i + 1] as char).to_digit(16).ok_or("invalid hex digit")?;
        out.push(((hi << 4) | lo) as u8);
        i += 2;
    }
    Ok(out)
}

/// `#[serde(with = "crate::hex::vec")]` for `Vec<u8>` fields.
pub mod vec {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serialize a byte vector as a lowercase hex string.
    pub fn serialize<S: Serializer>(bytes: &[u8], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode(bytes))
    }

    /// Deserialize a hex string into a byte vector.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(d)?;
        super::decode(&s).map_err(serde::de::Error::custom)
    }
}

/// `#[serde(with = "crate::hex::array32")]` for `[u8; 32]` fields.
pub mod array32 {
    use serde::{Deserialize, Deserializer, Serializer};

    /// Serialize a 32-byte array as a lowercase hex string.
    pub fn serialize<S: Serializer>(bytes: &[u8; 32], s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&super::encode(bytes))
    }

    /// Deserialize a hex string into a 32-byte array.
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 32], D::Error> {
        let s = String::deserialize(d)?;
        let v = super::decode(&s).map_err(serde::de::Error::custom)?;
        v.try_into().map_err(|_| serde::de::Error::custom("expected 32-byte value"))
    }
}
