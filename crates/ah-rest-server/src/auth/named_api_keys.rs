// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Named API keys for the OSS server (Self-Hosted-Fleet.md §3.3,
//! Credential-Threat-Model.md T7 and control 5).
//!
//! One shared key used by every client means one compromised client forces
//! rotating the key everywhere. A deployment instead gives each client its own
//! key under a name (`laptop`, `ci`, …); removing that one key revokes that one
//! client — including every session it exchanged the key for, which carries the
//! key's *name* (never the key) and is refused once the name is gone (see
//! [`crate::auth::AuthConfig::validate_jwt`]). The session also carries a
//! *binding* to the key's current value ([`NamedApiKeys::session_binding`]),
//! so replacing a compromised client's key in place (same name, new value)
//! revokes the sessions the old value was exchanged for as well.
//!
//! Every named key authenticates as the deployment owner, exactly like the
//! shared scalar key: naming identifies the *client*, not a different user.
//! Per-user attribution remains the job of the `[auth.api_keys]` map.
//!
//! The keys are usually provisioned as a directory with one file per client —
//! the file name is the client name and its content (surrounding whitespace
//! trimmed) is the key — which is what secret managers and the NixOS fleet-hub
//! module produce: [`NamedApiKeys::load_dir`].

use std::fmt;
use std::path::Path;
use std::sync::Arc;

use hmac::Mac as _;
use zeroize::Zeroizing;

/// Longest accepted client name.
pub const MAX_NAME_LEN: usize = 64;

/// Domain-separation tag of [`NamedApiKeys::session_binding`].
const SESSION_BINDING_TAG: &[u8] = b"agent-harbor/named-api-key-session-binding/v1\0";

/// Bytes of the HMAC-SHA256 tag kept in a session binding (128 bits, rendered
/// as 32 hex characters).
const SESSION_BINDING_BYTES: usize = 16;

/// One named key. The key material is zeroized on drop and never rendered.
struct NamedApiKey {
    name: String,
    key: Zeroizing<String>,
}

/// An immutable, cheaply clonable set of named API keys.
#[derive(Clone, Default)]
pub struct NamedApiKeys {
    entries: Arc<Vec<NamedApiKey>>,
}

/// Why a named-key set could not be built.
#[derive(Debug, thiserror::Error)]
pub enum NamedApiKeyError {
    #[error(
        "invalid API key name {0:?}: use 1-{MAX_NAME_LEN} characters from [A-Za-z0-9._-], \
         starting with a letter or digit"
    )]
    InvalidName(String),
    #[error("the API key named {0:?} is empty")]
    EmptyKey(String),
    #[error("the API key name {0:?} is configured more than once")]
    DuplicateName(String),
    #[error("the API keys named {0:?} and {1:?} are identical; give every client its own key")]
    DuplicateKey(String, String),
    #[error("{path}: {message}")]
    Io { path: String, message: String },
}

impl NamedApiKeys {
    /// Build a set from `(name, key)` pairs. Keys are trimmed; names, emptiness
    /// and uniqueness (of names and of keys) are validated.
    pub fn new(
        entries: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, NamedApiKeyError> {
        let mut validated: Vec<NamedApiKey> = Vec::new();
        for (name, key) in entries {
            validate_name(&name)?;
            let key = Zeroizing::new(key.trim().to_string());
            if key.is_empty() {
                return Err(NamedApiKeyError::EmptyKey(name));
            }
            if validated.iter().any(|existing| existing.name == name) {
                return Err(NamedApiKeyError::DuplicateName(name));
            }
            if let Some(existing) = validated.iter().find(|existing| *existing.key == *key) {
                return Err(NamedApiKeyError::DuplicateKey(existing.name.clone(), name));
            }
            validated.push(NamedApiKey { name, key });
        }
        validated.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self {
            entries: Arc::new(validated),
        })
    }

    /// Load one key per regular file in `dir`: the file name is the client
    /// name, the trimmed content is the key. Hidden files (leading `.`) are
    /// skipped; anything else that is not a regular file (after following
    /// symlinks) is an error, so a mis-provisioned directory fails loudly
    /// instead of silently dropping a client.
    pub fn load_dir(dir: &Path) -> Result<Self, NamedApiKeyError> {
        let io_error = |path: &Path, error: std::io::Error| NamedApiKeyError::Io {
            path: path.display().to_string(),
            message: error.to_string(),
        };
        let mut entries = Vec::new();
        for entry in std::fs::read_dir(dir).map_err(|error| io_error(dir, error))? {
            let entry = entry.map_err(|error| io_error(dir, error))?;
            let path = entry.path();
            let file_name = entry.file_name();
            let Some(name) = file_name.to_str() else {
                return Err(NamedApiKeyError::InvalidName(
                    file_name.to_string_lossy().into_owned(),
                ));
            };
            if name.starts_with('.') {
                continue;
            }
            let metadata = std::fs::metadata(&path).map_err(|error| io_error(&path, error))?;
            if !metadata.is_file() {
                return Err(NamedApiKeyError::Io {
                    path: path.display().to_string(),
                    message: "not a regular file (each API key must be its own file)".to_string(),
                });
            }
            let key = Zeroizing::new(
                std::fs::read_to_string(&path).map_err(|error| io_error(&path, error))?,
            );
            entries.push((name.to_string(), key.to_string()));
        }
        Self::new(entries)
    }

    /// Number of configured keys.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no key is configured. An empty set still *requires*
    /// authentication: revoking the last client must not open the server.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The configured client names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|entry| entry.name.as_str())
    }

    /// Whether a client of this name is configured.
    pub fn contains_name(&self, name: &str) -> bool {
        self.entries.iter().any(|entry| entry.name == name)
    }

    /// The name of the key equal to `provided`, compared in constant time
    /// against every configured key (no early exit, so timing does not reveal
    /// which key matched or how close a guess came).
    pub fn match_key(&self, provided: &str) -> Option<&str> {
        let mut matched = None;
        for entry in self.entries.iter() {
            if super::constant_time_compare(entry.key.as_bytes(), provided.as_bytes()) {
                matched = Some(entry.name.as_str());
            }
        }
        matched
    }

    /// The session binding of the key called `name`, or `None` when no such
    /// key is configured.
    ///
    /// A session exchanged for a named key carries this value next to the
    /// key's name, and is accepted only while it still equals the binding of
    /// the key configured under that name *now*. So removing a key and
    /// replacing its value both revoke the sessions exchanged for it.
    ///
    /// The binding is an HMAC-SHA256 (RFC 2104,
    /// <https://www.rfc-editor.org/rfc/rfc2104>) keyed with the server's
    /// session-signing secret over the client name and the key, truncated to
    /// 128 bits. Keying it with the server secret means a leaked session token
    /// gives no way to test guesses of a (possibly low-entropy) key offline.
    pub fn session_binding(&self, name: &str, server_secret: &[u8]) -> Option<String> {
        let entry = self.entries.iter().find(|entry| entry.name == name)?;
        let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(server_secret)
            .expect("HMAC-SHA256 accepts any key length");
        mac.update(SESSION_BINDING_TAG);
        mac.update(entry.name.as_bytes());
        mac.update(b"\0");
        mac.update(entry.key.as_bytes());
        let tag = mac.finalize().into_bytes();
        Some(hex::encode(&tag[..SESSION_BINDING_BYTES]))
    }

    /// Whether a session naming key `name` with `binding` is still bound to
    /// the key configured under that name (see [`Self::session_binding`]).
    /// A missing binding never matches.
    pub fn session_binding_is_current(
        &self,
        name: &str,
        binding: Option<&str>,
        server_secret: &[u8],
    ) -> bool {
        match (self.session_binding(name, server_secret), binding) {
            (Some(expected), Some(presented)) => {
                super::constant_time_compare(expected.as_bytes(), presented.as_bytes())
            }
            _ => false,
        }
    }
}

/// Names only — never the keys.
impl fmt::Debug for NamedApiKeys {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("NamedApiKeys").field(&self.names().collect::<Vec<_>>()).finish()
    }
}

fn validate_name(name: &str) -> Result<(), NamedApiKeyError> {
    let valid = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name.chars().next().is_some_and(|first| first.is_ascii_alphanumeric())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(())
    } else {
        Err(NamedApiKeyError::InvalidName(name.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(name: &str, key: &str) -> (String, String) {
        (name.to_string(), key.to_string())
    }

    #[test]
    #[serial_test::parallel(env)]
    fn matches_by_key_and_reports_the_name() {
        let keys = NamedApiKeys::new([pair("laptop", "key-a"), pair("ci", " key-b\n")]).unwrap();
        assert_eq!(keys.match_key("key-a"), Some("laptop"));
        assert_eq!(keys.match_key("key-b"), Some("ci"), "keys are trimmed");
        assert_eq!(keys.match_key("key-c"), None);
        assert_eq!(keys.match_key(""), None);
        assert_eq!(keys.names().collect::<Vec<_>>(), vec!["ci", "laptop"]);
        assert!(keys.contains_name("ci") && !keys.contains_name("other"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn rejects_invalid_names_empty_keys_and_duplicates() {
        for bad in [
            "",
            ".hidden",
            "-dash",
            "has space",
            "slash/name",
            &"x".repeat(65),
        ] {
            assert!(
                matches!(
                    NamedApiKeys::new([pair(bad, "k")]),
                    Err(NamedApiKeyError::InvalidName(_))
                ),
                "{bad:?} must be rejected"
            );
        }
        assert!(matches!(
            NamedApiKeys::new([pair("a", "  \n")]),
            Err(NamedApiKeyError::EmptyKey(_))
        ));
        assert!(matches!(
            NamedApiKeys::new([pair("a", "k1"), pair("a", "k2")]),
            Err(NamedApiKeyError::DuplicateName(_))
        ));
        assert!(matches!(
            NamedApiKeys::new([pair("a", "same"), pair("b", "same")]),
            Err(NamedApiKeyError::DuplicateKey(_, _))
        ));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn loads_one_key_per_file_and_skips_hidden_files() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("laptop"), "key-a\n").unwrap();
        std::fs::write(dir.path().join("ci.runner"), "key-b").unwrap();
        std::fs::write(dir.path().join(".keep"), "").unwrap();
        let keys = NamedApiKeys::load_dir(dir.path()).unwrap();
        assert_eq!(
            keys.names().collect::<Vec<_>>(),
            vec!["ci.runner", "laptop"]
        );
        assert_eq!(keys.match_key("key-a"), Some("laptop"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn load_dir_rejects_subdirectories_and_missing_dirs() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        assert!(matches!(
            NamedApiKeys::load_dir(dir.path()),
            Err(NamedApiKeyError::Io { .. })
        ));
        assert!(NamedApiKeys::load_dir(&dir.path().join("absent")).is_err());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_directory_is_an_empty_set() {
        let dir = tempfile::tempdir().unwrap();
        let keys = NamedApiKeys::load_dir(dir.path()).unwrap();
        assert!(keys.is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn session_binding_follows_the_current_key_value() {
        let secret = b"server-session-secret";
        let original = NamedApiKeys::new([pair("ci", "key-1"), pair("laptop", "key-a")]).unwrap();
        let binding = original.session_binding("ci", secret).expect("ci is configured");
        assert_eq!(binding.len(), 2 * SESSION_BINDING_BYTES);
        assert!(original.session_binding_is_current("ci", Some(&binding), secret));
        assert!(
            !original.session_binding_is_current("ci", None, secret),
            "a session without a binding is never current"
        );
        assert!(
            !original.session_binding_is_current("laptop", Some(&binding), secret),
            "a binding belongs to one client name"
        );
        assert!(
            !original.session_binding_is_current("ci", Some(&binding), b"another-server-secret"),
            "the binding is keyed by the server secret"
        );

        // Same name, replaced value: the old binding no longer matches.
        let rotated = NamedApiKeys::new([pair("ci", "key-2"), pair("laptop", "key-a")]).unwrap();
        assert!(!rotated.session_binding_is_current("ci", Some(&binding), secret));
        // The untouched client keeps its binding.
        let laptop = original.session_binding("laptop", secret).unwrap();
        assert!(rotated.session_binding_is_current("laptop", Some(&laptop), secret));
        // A removed client has no binding at all.
        let removed = NamedApiKeys::new([pair("laptop", "key-a")]).unwrap();
        assert_eq!(removed.session_binding("ci", secret), None);
        assert!(!removed.session_binding_is_current("ci", Some(&binding), secret));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn debug_never_renders_key_material() {
        let keys = NamedApiKeys::new([pair("laptop", "sk-super-secret-value")]).unwrap();
        let rendered = format!("{keys:?}");
        assert!(rendered.contains("laptop"));
        assert!(!rendered.contains("sk-super-secret-value"), "{rendered}");
    }
}
