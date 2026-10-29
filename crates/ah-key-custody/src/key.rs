// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The read key a custodian holds and never releases.

use hmac::{Hmac, Mac as _};
use sha2::Sha256;
use zeroize::Zeroizing;

/// Length of a [`ReadKey`] in bytes.
pub const READ_KEY_LEN: usize = 32;

/// A 256-bit read key. Its bytes are zeroed on drop and never formatted:
/// `Debug` prints only that a key is present, and the only operation is
/// [`ReadKey::mac`], which releases a MAC under the key, not the key.
pub struct ReadKey {
    bytes: Zeroizing<[u8; READ_KEY_LEN]>,
}

impl ReadKey {
    /// A fresh key from the OS random source.
    pub fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = Zeroizing::new([0u8; READ_KEY_LEN]);
        getrandom::fill(bytes.as_mut())?;
        Ok(Self { bytes })
    }

    /// A key from existing bytes (a key loaded from the custodian's own
    /// storage). The caller's copy should be zeroed after this call.
    pub fn from_bytes(bytes: [u8; READ_KEY_LEN]) -> Self {
        Self {
            bytes: Zeroizing::new(bytes),
        }
    }

    /// HMAC-SHA256 of `message` under this key
    /// ([RFC 2104](https://www.rfc-editor.org/rfc/rfc2104)). A served request
    /// returns this, so the caller can be checked against an expected value
    /// without ever seeing the key.
    pub fn mac(&self, message: &[u8]) -> [u8; 32] {
        // HMAC accepts keys of any length, so this cannot fail.
        let mut mac = <Hmac<Sha256>>::new_from_slice(self.bytes.as_ref())
            .unwrap_or_else(|_| unreachable!("HMAC takes a key of any length"));
        mac.update(message);
        mac.finalize().into_bytes().into()
    }

    /// The key bytes, for the custodian's own at-rest storage only. Never
    /// sent to a client.
    pub fn expose_for_storage(&self) -> &[u8; READ_KEY_LEN] {
        &self.bytes
    }
}

impl std::fmt::Debug for ReadKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ReadKey(<redacted>)")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The MAC is plain HMAC-SHA256 under the key bytes, so a client that
    /// knows the expected key (a test) can check a served answer.
    #[test]
    fn mac_matches_an_independent_hmac() {
        let key = ReadKey::from_bytes([7u8; READ_KEY_LEN]);
        let mut reference = <Hmac<Sha256>>::new_from_slice(&[7u8; READ_KEY_LEN]).expect("key");
        reference.update(b"message");
        let expected: [u8; 32] = reference.finalize().into_bytes().into();
        assert_eq!(key.mac(b"message"), expected);
        assert_ne!(key.mac(b"message"), key.mac(b"other message"));
    }

    #[test]
    fn debug_never_shows_key_bytes() {
        let key = ReadKey::from_bytes([0xab; READ_KEY_LEN]);
        let rendered = format!("{key:?}");
        assert_eq!(rendered, "ReadKey(<redacted>)");
        assert!(!rendered.contains("ab"));
    }

    #[test]
    fn generated_keys_differ() {
        let first = ReadKey::generate().expect("random");
        let second = ReadKey::generate().expect("random");
        assert_ne!(first.expose_for_storage(), second.expose_for_storage());
    }
}
