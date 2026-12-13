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
//! module produce: [`NamedApiKeys::load_dir`]. The directory and every key
//! file in it must be the server's alone, as the shared `AH_API_KEY_FILE`
//! must (Self-Hosted-Fleet.md §3.3); otherwise loading fails and the server
//! does not start.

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
    /// A key file or the key directory is not the server's alone. The message
    /// names the file or directory and never contains a key.
    #[error("{0}")]
    NotPrivate(String),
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
    ///
    /// Every key file is held to the rule of the shared `AH_API_KEY_FILE`
    /// (Self-Hosted-Fleet.md §3.3): it is read through
    /// [`crate::config::read_private_secret_file`], which refuses one not
    /// owned by the server's user or root, or accessible to its group or
    /// others. On unix the directory itself must be owned by the server's
    /// user or root and inaccessible to its group and others
    /// ([`crate::config::key_directory_access_problem`]), checked on the
    /// directory actually opened (a symbolic link to it is followed), which
    /// must still be the one `dir` names once every key has been read. A
    /// refusal names the file or directory, never a key, and is
    /// [`NamedApiKeyError::NotPrivate`].
    pub fn load_dir(dir: &Path) -> Result<Self, NamedApiKeyError> {
        let io_error = |path: &Path, error: std::io::Error| NamedApiKeyError::Io {
            path: path.display().to_string(),
            message: error.to_string(),
        };
        #[cfg(unix)]
        let opened = private_directory_identity(dir)?;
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
                crate::config::read_private_secret_file(&path, "named API key file")
                    .map_err(NamedApiKeyError::NotPrivate)?,
            );
            entries.push((name.to_string(), key.to_string()));
        }
        // The listing and the reads went through the path again: it must
        // still name the directory that was checked.
        #[cfg(unix)]
        if private_directory_identity(dir)? != opened {
            return Err(NamedApiKeyError::Io {
                path: dir.display().to_string(),
                message: "was replaced while its keys were read".to_string(),
            });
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

/// Open `dir` (following a symbolic link), refuse it unless it is a directory
/// that is the server's alone ([`crate::config::key_directory_access_problem`],
/// decided on the opened descriptor), and return its identity (device and
/// inode). Opened with `O_DIRECTORY`, so a non-directory fails instead of
/// being opened, and `O_NONBLOCK`, so nothing in its place can hang the start.
#[cfg(unix)]
fn private_directory_identity(dir: &Path) -> Result<(u64, u64), NamedApiKeyError> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let io_error = |error: std::io::Error| NamedApiKeyError::Io {
        path: dir.display().to_string(),
        message: error.to_string(),
    };
    let opened = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NONBLOCK)
        .open(dir)
        .map_err(io_error)?;
    let metadata = opened.metadata().map_err(io_error)?;
    // SAFETY: geteuid has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if let Some(problem) =
        crate::config::key_directory_access_problem(metadata.mode(), metadata.uid(), euid)
    {
        return Err(NamedApiKeyError::NotPrivate(format!(
            "named API key directory {} {problem}",
            dir.display()
        )));
    }
    Ok((metadata.dev(), metadata.ino()))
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

    /// A key directory as provisioning must make it: the directory 0700 and
    /// each key file 0600, set explicitly because the umask and the temp-dir
    /// implementation decide the defaults.
    fn private_key_dir(keys: &[(&str, &str)]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        for (name, key) in keys {
            write_private_key(&dir.path().join(name), key);
        }
        dir
    }

    /// Write `key` to `path` with mode 0600 (on unix).
    fn write_private_key(path: &Path, key: &str) {
        std::fs::write(path, key).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn loads_one_key_per_file_and_skips_hidden_files() {
        let dir = private_key_dir(&[("laptop", "key-a\n"), ("ci.runner", "key-b")]);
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
        let dir = private_key_dir(&[]);
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        assert!(matches!(
            NamedApiKeys::load_dir(dir.path()),
            Err(NamedApiKeyError::Io { .. })
        ));
        assert!(NamedApiKeys::load_dir(&dir.path().join("absent")).is_err());
    }

    /// Self-Hosted-Fleet M22: every named key file is held to the rule of
    /// `AH_API_KEY_FILE` (Self-Hosted-Fleet.md §3.3), and so is the directory:
    /// a key its group or others can access, a symbolic link to one, and a
    /// directory its group or others can enter are refused at load, which
    /// stops the server's start ([`crate::config::ApiKeySources::resolve`]).
    /// The refusal names the file or directory and never prints the key.
    /// Another user's file or directory is refused by the decision `load_dir`
    /// applies, since a test cannot chown without privilege (as
    /// `an_api_key_file_owned_by_another_user_is_refused` in config.rs).
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn test_named_api_key_files_must_be_private_and_owned() {
        use crate::config::{key_directory_access_problem, key_file_access_problem};
        use std::os::unix::fs::{PermissionsExt as _, symlink};
        const SECRET: &str = "sk-m22-key-content-that-is-never-printed";
        let set_mode = |path: &Path, mode: u32| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        let refusal = |dir: &Path, named: &Path| {
            let error = NamedApiKeys::load_dir(dir)
                .map(|keys| keys.names().map(str::to_string).collect::<Vec<_>>())
                .expect_err(&format!("{} must be refused", named.display()))
                .to_string();
            assert!(
                error.contains(&named.display().to_string()),
                "names it: {error}"
            );
            assert!(
                !error.contains(SECRET) && !error.contains("key-a"),
                "{error}"
            );
            error
        };

        // 0600 files in a 0700 directory load.
        let dir = private_key_dir(&[("laptop", "key-a"), ("ci", SECRET)]);
        let keys = NamedApiKeys::load_dir(dir.path()).expect("a private directory loads");
        assert_eq!(keys.names().collect::<Vec<_>>(), vec!["ci", "laptop"]);

        // A key file its group or others can access.
        for mode in [0o640, 0o644, 0o604, 0o660, 0o620, 0o610, 0o601] {
            let dir = private_key_dir(&[("laptop", "key-a"), ("ci", SECRET)]);
            let open = dir.path().join("ci");
            set_mode(&open, mode);
            let error = refusal(dir.path(), &open);
            assert!(error.contains("group or others"), "{mode:o}: {error}");
        }

        // A symbolic link to such a file is refused; one to a private file
        // loads (provisioning systems link their secrets into place).
        let elsewhere = private_key_dir(&[("ci", SECRET)]);
        let target = elsewhere.path().join("ci");
        set_mode(&target, 0o644);
        let dir = private_key_dir(&[("laptop", "key-a")]);
        let link = dir.path().join("ci");
        symlink(&target, &link).unwrap();
        refusal(dir.path(), &link);
        set_mode(&target, 0o600);
        assert_eq!(
            NamedApiKeys::load_dir(dir.path())
                .expect("a link to a private key")
                .match_key(SECRET),
            Some("ci")
        );

        // A directory its group or others can enter or list.
        for mode in [0o750, 0o710, 0o740, 0o705, 0o701, 0o755] {
            let dir = private_key_dir(&[("laptop", "key-a")]);
            set_mode(dir.path(), mode);
            let error = refusal(dir.path(), dir.path());
            assert!(error.contains("group or others"), "{mode:o}: {error}");
            set_mode(dir.path(), 0o700);
        }
        // ... also through a symbolic link: what is listed is checked.
        let open_dir = private_key_dir(&[("laptop", "key-a")]);
        set_mode(open_dir.path(), 0o750);
        let links = private_key_dir(&[]);
        let dir_link = links.path().join("keys");
        symlink(open_dir.path(), &dir_link).unwrap();
        refusal(&dir_link, &dir_link);
        set_mode(open_dir.path(), 0o700);
        assert_eq!(
            NamedApiKeys::load_dir(&dir_link).expect("a private directory").len(),
            1
        );

        // Another user's key file or directory, by the decisions load_dir
        // applies: refused whatever the mode; the server's own or root's pass.
        let euid = unsafe { libc::geteuid() };
        let other = if euid == 4242 { 4243 } else { 4242 };
        let problem = key_file_access_problem(0o100600, other, euid, false).expect("another's");
        assert!(
            problem.contains(&format!("owned by uid {other}")),
            "{problem}"
        );
        let problem = key_directory_access_problem(0o040700, other, euid).expect("another's");
        assert!(
            problem.contains(&format!("owned by uid {other}")),
            "{problem}"
        );
        assert_eq!(key_directory_access_problem(0o040700, euid, euid), None);
        assert_eq!(key_directory_access_problem(0o040700, 0, euid), None);
        assert_eq!(key_directory_access_problem(0o040500, euid, euid), None);
        assert!(key_directory_access_problem(0o040750, euid, euid).is_some());
        assert!(key_directory_access_problem(0o040750, 0, euid).is_some());
    }

    #[test]
    #[serial_test::parallel(env)]
    fn empty_directory_is_an_empty_set() {
        let dir = private_key_dir(&[]);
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
