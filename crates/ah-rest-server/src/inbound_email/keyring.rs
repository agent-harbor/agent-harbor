// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Adapter keys of the inbound message API.
//!
//! Each adapter (the hosted Cloudflare Email Worker, an operator's own
//! adapter, …) signs with its own key, identified by the `keyid` it sends.
//! Keys are secrets and reach the server only through its runtime secrets —
//! the serving environment file on the hosted platform — never through the
//! configuration file or infrastructure state:
//!
//! * `AH_INBOUND_EMAIL_KEYS` — comma-separated `<keyid>=<secret>` entries.
//!   A key id is 1-64 characters of `[A-Za-z0-9._-]`; the secret is at least
//!   [`MIN_SECRET_LEN`] printable ASCII characters other than space and comma,
//!   and its UTF-8 bytes are the HMAC key. Several entries let adapters rotate
//!   keys without downtime.
//! * `AH_INBOUND_EMAIL_REVOKED_KEY_IDS` — comma-separated key ids that are
//!   refused even when they are still listed in `AH_INBOUND_EMAIL_KEYS`.
//!
//! A request whose key id is not listed, or is revoked, fails authentication
//! (`401`). Malformed variables are a configuration error and stop the server
//! from starting, rather than silently disabling a key.

use std::collections::{BTreeSet, HashMap};
use std::fmt;

use zeroize::Zeroizing;

use super::signature::MAX_KEY_ID_LEN;

/// Environment variable carrying the adapter keys.
pub const KEYS_ENV: &str = "AH_INBOUND_EMAIL_KEYS";
/// Environment variable carrying revoked adapter key ids.
pub const REVOKED_KEY_IDS_ENV: &str = "AH_INBOUND_EMAIL_REVOKED_KEY_IDS";
/// Shortest accepted secret: 32 characters (for example
/// `openssl rand -hex 32` yields 64).
pub const MIN_SECRET_LEN: usize = 32;
/// Longest accepted secret.
pub const MAX_SECRET_LEN: usize = 512;

/// Why a key could not be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyRejection {
    /// No key with this id is configured.
    Unknown,
    /// The key id is listed as revoked.
    Revoked,
}

impl KeyRejection {
    /// A stable identifier for logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown_key",
            Self::Revoked => "revoked_key",
        }
    }
}

/// The configured adapter keys. `Debug` lists key ids only.
#[derive(Clone, Default)]
pub struct InboundEmailKeyring {
    keys: HashMap<String, Zeroizing<Vec<u8>>>,
    revoked: BTreeSet<String>,
}

impl fmt::Debug for InboundEmailKeyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut ids: Vec<&String> = self.keys.keys().collect();
        ids.sort();
        f.debug_struct("InboundEmailKeyring")
            .field("key_ids", &ids)
            .field("revoked", &self.revoked)
            .finish()
    }
}

impl InboundEmailKeyring {
    /// An empty keyring: every request fails authentication.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Parse the two runtime-secret variables (either may be absent or empty).
    pub fn from_env_values(keys: Option<&str>, revoked: Option<&str>) -> Result<Self, String> {
        let mut keyring = Self::default();
        // Errors name an entry by its position, never by its text: an entry
        // missing its `<keyid>=` may start with secret material (a base64
        // secret's `=` padding would split it into a plausible "key id").
        for (index, entry) in split_list(keys.unwrap_or("")).enumerate() {
            let position = index + 1;
            let (key_id, secret) = entry.split_once('=').ok_or_else(|| {
                format!("{KEYS_ENV}: entry #{position} is not of the form <keyid>=<secret>")
            })?;
            validate_key_id(key_id)
                .map_err(|reason| format!("{KEYS_ENV}: entry #{position}: {reason}"))?;
            if secret.len() < MIN_SECRET_LEN || secret.len() > MAX_SECRET_LEN {
                return Err(format!(
                    "{KEYS_ENV}: the secret of entry #{position} must be {MIN_SECRET_LEN}-\
                     {MAX_SECRET_LEN} characters"
                ));
            }
            if !secret.bytes().all(|b| b.is_ascii_graphic() && b != b',') {
                return Err(format!(
                    "{KEYS_ENV}: the secret of entry #{position} must be printable ASCII \
                     without spaces or commas"
                ));
            }
            if keyring
                .keys
                .insert(
                    key_id.to_string(),
                    Zeroizing::new(secret.as_bytes().to_vec()),
                )
                .is_some()
            {
                return Err(format!(
                    "{KEYS_ENV}: entry #{position} repeats an earlier key id"
                ));
            }
        }
        for key_id in split_list(revoked.unwrap_or("")) {
            validate_key_id(key_id).map_err(|reason| format!("{REVOKED_KEY_IDS_ENV}: {reason}"))?;
            keyring.revoked.insert(key_id.to_string());
        }
        Ok(keyring)
    }

    /// Read `AH_INBOUND_EMAIL_KEYS` / `AH_INBOUND_EMAIL_REVOKED_KEY_IDS` from
    /// the process environment.
    pub fn from_process_env() -> Result<Self, String> {
        // The raw variable holds every secret; wipe this copy once parsed.
        let keys = ah_proc_contain::server_secrets::var(KEYS_ENV).ok().map(Zeroizing::new);
        let revoked = std::env::var(REVOKED_KEY_IDS_ENV).ok();
        Self::from_env_values(keys.as_deref().map(String::as_str), revoked.as_deref())
    }

    /// Add (or replace) a key. Intended for tests and embedding callers that
    /// source keys elsewhere.
    pub fn with_key(mut self, key_id: impl Into<String>, secret: impl AsRef<[u8]>) -> Self {
        self.keys.insert(key_id.into(), Zeroizing::new(secret.as_ref().to_vec()));
        self
    }

    /// Mark a key id revoked.
    pub fn with_revoked(mut self, key_id: impl Into<String>) -> Self {
        self.revoked.insert(key_id.into());
        self
    }

    /// The secret for `key_id`, unless it is unknown or revoked.
    pub fn secret(&self, key_id: &str) -> Result<&[u8], KeyRejection> {
        if self.revoked.contains(key_id) {
            return Err(KeyRejection::Revoked);
        }
        self.keys
            .get(key_id)
            .map(|secret| secret.as_slice())
            .ok_or(KeyRejection::Unknown)
    }

    /// Whether no usable key is configured.
    pub fn is_empty(&self) -> bool {
        self.keys.keys().all(|id| self.revoked.contains(id))
    }
}

fn split_list(value: &str) -> impl Iterator<Item = &str> {
    value.split(',').map(str::trim).filter(|entry| !entry.is_empty())
}

fn validate_key_id(key_id: &str) -> Result<(), String> {
    let valid = !key_id.is_empty()
        && key_id.len() <= MAX_KEY_ID_LEN
        && key_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-');
    if valid {
        Ok(())
    } else {
        Err("a key id must be 1-64 characters of [A-Za-z0-9._-]".to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    #[serial_test::parallel(env)]
    fn parses_keys_and_revocations() {
        let keyring = InboundEmailKeyring::from_env_values(
            Some(&format!(" cf-2026={SECRET}, cf-2025={SECRET}x ")),
            Some("cf-2025"),
        )
        .expect("parses");
        assert_eq!(keyring.secret("cf-2026"), Ok(SECRET.as_bytes()));
        assert_eq!(keyring.secret("cf-2025"), Err(KeyRejection::Revoked));
        assert_eq!(keyring.secret("other"), Err(KeyRejection::Unknown));
        let debug = format!("{keyring:?}");
        assert!(
            debug.contains("cf-2026") && !debug.contains(SECRET),
            "{debug}"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_variables_give_an_empty_keyring() {
        let keyring = InboundEmailKeyring::from_env_values(None, Some("")).expect("parses");
        assert!(keyring.is_empty());
        assert_eq!(keyring.secret("any"), Err(KeyRejection::Unknown));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn refuses_malformed_entries() {
        // A base64 secret pasted without its key id splits at its padding;
        // the error must not quote what precedes the `=`.
        let pasted_secret = "QUJDREVGR0hJSktMTU5PUFFSU1RVVldYWVo=";
        let err = InboundEmailKeyring::from_env_values(Some(pasted_secret), None)
            .expect_err("a bare secret is refused");
        assert!(!err.contains("QUJDREVG"), "{err}");
        for keys in [
            "no-equals-sign".to_string(),
            format!("bad id={SECRET}"),
            "short=tooshort".to_string(),
            format!("k={SECRET} space"),
            format!("k={SECRET},k={SECRET}"),
        ] {
            assert!(
                InboundEmailKeyring::from_env_values(Some(&keys), None).is_err(),
                "{keys} must be refused"
            );
        }
        assert!(InboundEmailKeyring::from_env_values(None, Some("bad id")).is_err());
    }
}
