// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the private key of an Agent Harbor LLM proxy CA is kept.
//!
//! Normative text: `specs/Remote-LLM-Proxy.md` § RLP-AREQ3 and
//! `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody. A CA key is
//! an item of the OS secret store, under service [`CA_KEY_SERVICE`] and the
//! CA's SHA-256 fingerprint as the account, kept under the policy of the
//! chat-history master key (`specs/Encrypted-Chat-History-Database.md`
//! § Key storage, `ah_local_db::chat_history_keys`):
//!
//! - **macOS:** the login Keychain, through the same legacy keychain the
//!   chat-history key uses, with a trusted-application access list of the
//!   Agent Harbor binaries that use the key (`ah` and `llm-api-proxy`), so
//!   another same-user binary that asks gets a visible prompt
//!   ([`macos::MacKeychainCaKeyStore`]). The Keychain also keeps each item
//!   in the partition of the binary that created it, and releases it
//!   without a dialog only inside that partition, so the device CA key is
//!   read by `ah` alone and handed to the proxy ([`HandedOverCaKey`],
//!   decision Q108). A new ad-hoc-signed build is outside both lists until
//!   the user approves it once; builds signed with the team's Apple identity
//!   share the team's partition and match each other's access-list entries
//!   by code requirement, so they need no approval after the first
//!   ([`BuildPartition`], [`KeyAccess::compare_listed`]).
//! - **Linux (and the other Unix systems):** the Secret Service
//!   (`keyring_core` with `dbus-secret-service-keyring-store`, installed by
//!   [`ah_vault::ensure_keystore_installed`]). When no Secret Service exists
//!   the caller falls back to an owner-only key file
//!   ([`CustodyPlatform::allows_key_file_fallback`]) and says so, because any
//!   process of the user can read it ([`KeyringCaKeyStore`]).
//! - **A headless Linux proxy host** (decision Q62): the operator keeps the
//!   remote proxy's key as an encrypted systemd credential, which the service
//!   manager decrypts into the unit's private credentials directory at every
//!   start; [`systemd_credential`] reads it from there, and it takes
//!   precedence over the OS store and the key file.
//! - **No wait is unbounded:** every store call runs on a worker thread
//!   ([`ah_vault::keystore_prompt::PendingKeystoreCall`]) and the caller waits
//!   at most [`KeystoreInteraction::wait_bound`]. With
//!   [`KeystoreInteraction::NotAllowed`] the Keychain shows no dialog.
//!
//! The store is a trait ([`CaKeyStore`]) so the state detection and repair
//! logic of `ah health` and the CA state directory of `llm-api-proxy` are
//! tested on every host against [`KeyringCaKeyStore`] over the
//! `keyring_core` mock store, and the binding to a build against the
//! debug-build-only `simulated_keychain`; only [`macos`] touches the
//! Keychain, and its own tests use a throwaway keychain file.
//!
//! No function here formats key material into an error or a log line.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub use ah_vault::keystore_prompt::KeystoreInteraction;
use ah_vault::keystore_prompt::{
    KeystoreRefusal, KeystoreWait, PendingKeystoreCall, keystore_refusal,
};
use keyring_core::CredentialStore;
use zeroize::Zeroizing;

#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(debug_assertions)]
pub mod simulated_keychain;
pub mod systemd_credential;

/// The variable that points a **debug build**'s proxy CA key store at a
/// simulated macOS Keychain ([`simulated_keychain`]); a release build has no
/// such seam and ignores it.
pub const SIMULATED_KEYCHAIN_ENV: &str = "AH_TEST_PROXY_CA_SIMULATED_KEYCHAIN";

/// Whether this process keeps proxy CA keys in the simulated Keychain
/// ([`SIMULATED_KEYCHAIN_ENV`]); always `false` in a release build. A test
/// harness uses it to exercise the macOS-only device CA paths on any host.
pub fn simulated_keychain_active() -> bool {
    cfg!(debug_assertions) && std::env::var_os(SIMULATED_KEYCHAIN_ENV).is_some()
}

pub use systemd_credential::{
    CA_KEY_CREDENTIAL_NAME, CREDENTIALS_DIRECTORY_ENV, CredentialError, SystemdCredential,
};

/// The OS secret store service of every proxy CA key; the account is the
/// CA's SHA-256 fingerprint (lowercase hex of its DER).
pub const CA_KEY_SERVICE: &str = "agent-harbor.llm-proxy-ca";

/// The label a proxy CA key carries in the Keychain (what Keychain Access
/// and its prompts show).
pub const CA_KEY_LABEL: &str = "Agent Harbor LLM proxy CA private key";

/// The suffix of the account under which the macOS store stages a copy of
/// a key while it replaces the key's item (`<fingerprint>.staged`). The
/// Keychain has no atomic replace, so the copy keeps the key readable if
/// the replacement is interrupted between deleting the old item and adding
/// the new one; it is read only when the item itself is missing.
pub const STAGED_ACCOUNT_SUFFIX: &str = ".staged";

/// The repair command every custody and trust diagnostic names
/// (`specs/CLI/repo.md` § ah health fix-proxy-trust).
pub const FIX_PROXY_TRUST_COMMAND: &str = "ah health fix-proxy-trust";

/// Test harnesses only: set to `1`, a **debug build** of `llm-api-proxy
/// serve-remote` (and `rotate-ca`) keeps its CA key in `ca-key.pem` instead
/// of the OS secret store, so a test never touches the login Keychain or the
/// Secret Service of the host it runs on.
///
/// A release build ignores the variable: it is read only under
/// `debug_assertions` ([`test_harness_keeps_keys_in_files`]), so nothing can
/// tell a shipped binary to put a CA key in a file on macOS
/// (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "Tests").
pub const TEST_KEY_IN_FILE_ENV: &str = "AH_TEST_PROXY_CA_KEY_IN_FILE";

/// Whether the test harness asked for CA keys in files
/// ([`TEST_KEY_IN_FILE_ENV`]); always `false` in a release build.
pub fn test_harness_keeps_keys_in_files() -> bool {
    key_in_file_requested(
        cfg!(debug_assertions),
        std::env::var_os(TEST_KEY_IN_FILE_ENV).as_deref(),
    )
}

/// [`test_harness_keeps_keys_in_files`] for an explicit build kind and
/// variable value: only a debug build honours exactly `1`.
fn key_in_file_requested(debug_build: bool, value: Option<&std::ffi::OsStr>) -> bool {
    debug_build && value.is_some_and(|value| value == "1")
}

/// The key-storage policy family of a host (the chat-history key's).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CustodyPlatform {
    /// macOS: the login Keychain only.
    MacOs,
    /// Windows: the Credential Manager only.
    Windows,
    /// Linux and the other Unix systems: the Secret Service, or an
    /// owner-only key file when there is none.
    Linux,
}

impl CustodyPlatform {
    /// The policy family of the running host.
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(windows) {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    /// Whether a CA key may fall back to an owner-only file when the OS
    /// store does not exist on the host (not when it exists but fails).
    pub const fn allows_key_file_fallback(self) -> bool {
        matches!(self, Self::Linux)
    }

    /// The OS store's name, for diagnostics.
    pub const fn store_name(self) -> &'static str {
        match self {
            Self::MacOs => "the macOS login Keychain",
            Self::Windows => "the Windows Credential Manager",
            Self::Linux => "the Secret Service",
        }
    }

    /// Whether the store binds an item to the applications that may read it
    /// (only the macOS Keychain does; `specs/Sensitive-Store-Key-Custody.md`
    /// § Local custody).
    pub const fn binds_items_to_applications(self) -> bool {
        matches!(self, Self::MacOs)
    }
}

/// A CA key store operation failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CaKeyStoreError {
    /// There is no such store on this host (a build without Secret Service
    /// support, no session bus, no Secret Service on it).
    #[error("{store} is not available on this host: {reason}")]
    Unavailable {
        /// The store's name.
        store: &'static str,
        /// Why.
        reason: String,
    },
    /// The store holds or would hold the item but did not grant this binary
    /// access without an approval that was not given.
    #[error("{store} did not grant this build access to the proxy CA key: {reason}")]
    NotAuthorized {
        /// The store's name.
        store: &'static str,
        /// Why, and what to do.
        reason: String,
    },
    /// The store exists but the operation failed.
    #[error("{store}: {reason}")]
    Failed {
        /// The store's name.
        store: &'static str,
        /// What failed.
        reason: String,
    },
}

impl CaKeyStoreError {
    /// Whether this says the store does not exist at all, the one case in
    /// which Linux may fall back to a key file.
    pub const fn is_unavailable(&self) -> bool {
        matches!(self, Self::Unavailable { .. })
    }
}

/// Who may read a stored CA key without a prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyAccess {
    /// The store does not bind items to applications (the Secret Service, the
    /// Windows Credential Manager); there is nothing to check.
    NotApplicable,
    /// Exactly the expected Agent Harbor binaries.
    Restricted,
    /// Any application may read it.
    AnyApplication,
    /// Other applications than the expected ones: binaries the access list
    /// misses (they would be prompted) and binaries it trusts that are not
    /// this installation's.
    OtherApplications {
        /// Expected binaries not on the list.
        missing: Vec<PathBuf>,
        /// Listed binaries that are not expected.
        unexpected: Vec<PathBuf>,
    },
}

impl KeyAccess {
    /// The problem `ah health` reports, or `None` when the access is right.
    pub fn problem(&self) -> Option<String> {
        match self {
            Self::NotApplicable | Self::Restricted => None,
            Self::AnyApplication => {
                Some("the key's Keychain access list lets any application read it".to_string())
            }
            Self::OtherApplications {
                missing,
                unexpected,
            } => {
                let list = |paths: &[PathBuf]| {
                    paths
                        .iter()
                        .map(|path| path.display().to_string())
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                let mut parts = Vec::new();
                if !missing.is_empty() {
                    parts.push(format!("it does not list {}", list(missing)));
                }
                if !unexpected.is_empty() {
                    parts.push(format!("it lists {}", list(unexpected)));
                }
                Some(format!(
                    "the key's Keychain access list is not this installation's: {}",
                    parts.join("; ")
                ))
            }
        }
    }

    /// Compare the applications an access list trusts with the expected
    /// ones, by canonical path.
    pub fn compare(expected: &[PathBuf], listed: &[PathBuf]) -> Self {
        let listed: Vec<ListedApplication> = listed
            .iter()
            .map(|path| ListedApplication {
                path: path.clone(),
                admits: Vec::new(),
            })
            .collect();
        Self::compare_listed(expected, &listed)
    }

    /// Compare the applications an access list trusts with the expected
    /// ones, as the Keychain matches them: an entry stands for an expected
    /// binary when it names that binary's path, or when its code
    /// requirement admits that binary ([`ListedApplication::admits`]). The
    /// second is how an entry of a build signed by an Apple team stays this
    /// installation's after an upgrade moved the binaries to new paths
    /// (decision Q108).
    pub fn compare_listed(expected: &[PathBuf], listed: &[ListedApplication]) -> Self {
        let expected: Vec<PathBuf> = expected.iter().map(|path| canonical(path)).collect();
        let stands_for = |entry: &ListedApplication, binary: &Path| {
            canonical(&entry.path) == binary
                || entry.admits.iter().any(|admitted| canonical(admitted) == binary)
        };
        let missing: Vec<PathBuf> = expected
            .iter()
            .filter(|binary| !listed.iter().any(|entry| stands_for(entry, binary)))
            .cloned()
            .collect();
        let unexpected: Vec<PathBuf> = listed
            .iter()
            .filter(|entry| !expected.iter().any(|binary| stands_for(entry, binary)))
            .map(|entry| canonical(&entry.path))
            .collect();
        if missing.is_empty() && unexpected.is_empty() {
            Self::Restricted
        } else {
            Self::OtherApplications {
                missing,
                unexpected,
            }
        }
    }
}

/// One application on a stored key's access list
/// ([`KeyAccess::compare_listed`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedApplication {
    /// The path recorded with it.
    pub path: PathBuf,
    /// The expected binaries whose code satisfies the entry's code
    /// requirement, wherever they are: the Keychain admits them by it.
    pub admits: Vec<PathBuf>,
}

/// The Keychain partition in which the running build creates items, and so
/// which builds may later read them without a dialog (decision Q108,
/// `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an upgrade).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildPartition {
    /// The store does not bind items to builds (the Secret Service, the
    /// Windows Credential Manager, a handed-over key).
    NotApplicable,
    /// `teamid:<team>`: the build is signed with an Apple development or
    /// Developer ID identity of this team, and every later build signed by
    /// the team shares the partition.
    Team(String),
    /// A partition of this build alone (`cdhash:`): it is unsigned, signed
    /// ad hoc (every Nix build) or with a self-signed certificate, so the
    /// next build is outside it.
    ThisBuildOnly,
    /// The build's signature could not be read.
    Unknown(String),
}

/// `path` with symlinks resolved, or as given when it cannot be resolved.
pub fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// An OS secret store holding proxy CA keys, by CA fingerprint.
pub trait CaKeyStore: Send + Sync + fmt::Debug {
    /// The store's name, for diagnostics.
    fn store_name(&self) -> &'static str;

    /// The key of the CA with `fingerprint`, PEM; `Ok(None)` when the store
    /// holds none.
    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError>;

    /// Whether the store holds a key for `fingerprint`, read without
    /// releasing the secret where the store allows it (so it never prompts
    /// on macOS).
    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError>;

    /// Store `key_pem` for `fingerprint`, replacing any item there, and read
    /// it back: an error unless the store now returns exactly `key_pem`.
    fn put(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError>;

    /// Remove the key of `fingerprint`; `Ok(false)` when there was none.
    fn remove(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError>;

    /// Who may read the key of `fingerprint` without a prompt.
    fn access(&self, fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError>;

    /// The partition in which this build creates items, for a store that
    /// binds items to builds (the macOS Keychain); every other store binds
    /// nothing.
    fn build_partition(&self) -> BuildPartition {
        BuildPartition::NotApplicable
    }
}

/// Run `call` on a keystore worker thread and wait at most the mode's bound
/// (`specs/Encrypted-Chat-History-Database.md` § Keystore prompts and
/// updates). With [`KeystoreInteraction::NotAllowed`] the Keychain shows no
/// dialog while it runs.
fn bounded<T, F>(
    store: &'static str,
    interaction: KeystoreInteraction,
    call: F,
) -> Result<T, CaKeyStoreError>
where
    T: Clone + Send + 'static,
    F: FnOnce() -> Result<T, CaKeyStoreError> + Send + 'static,
{
    let pending =
        PendingKeystoreCall::start(interaction, call).map_err(|error| CaKeyStoreError::Failed {
            store,
            reason: format!("could not start the keystore call: {error}"),
        })?;
    let bound = interaction.wait_bound();
    match pending.wait(bound) {
        KeystoreWait::Finished(outcome) => outcome,
        KeystoreWait::Panicked => Err(CaKeyStoreError::Failed {
            store,
            reason: "the keystore call failed unexpectedly".to_string(),
        }),
        KeystoreWait::TimedOut => Err(CaKeyStoreError::Failed {
            store,
            reason: format!(
                "it did not answer within {} seconds (a dialog may be waiting, or the keyring is \
                 locked)",
                bound.as_secs()
            ),
        }),
    }
}

/// Where [`KeyringCaKeyStore`] finds its `keyring_core` store.
#[derive(Clone)]
pub enum KeyringSource {
    /// The process-wide default store, installing the platform's native one
    /// first ([`ah_vault::ensure_keystore_installed`]); production.
    ProcessDefault,
    /// A specific store (tests use `keyring_core::mock::Store`).
    Explicit(Arc<CredentialStore>),
    /// No store exists (a test simulating a host without a Secret Service).
    Absent,
}

impl fmt::Debug for KeyringSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ProcessDefault => "ProcessDefault",
            Self::Explicit(_) => "Explicit(..)",
            Self::Absent => "Absent",
        })
    }
}

/// A [`CaKeyStore`] over `keyring_core`: the Secret Service on Linux, the
/// Credential Manager on Windows, and (in tests, on every host) the mock
/// store. It does not bind items to applications
/// ([`KeyAccess::NotApplicable`]).
#[derive(Debug, Clone)]
pub struct KeyringCaKeyStore {
    source: KeyringSource,
    store_name: &'static str,
    interaction: KeystoreInteraction,
}

impl KeyringCaKeyStore {
    /// The production store of this host (not used on macOS, which has
    /// [`macos::MacKeychainCaKeyStore`]).
    pub fn process_default(interaction: KeystoreInteraction) -> Self {
        Self {
            source: KeyringSource::ProcessDefault,
            store_name: CustodyPlatform::current().store_name(),
            interaction,
        }
    }

    /// An in-memory store (the `keyring_core` mock store): nothing is
    /// persisted, and nothing outside this process can see it. For tests of
    /// the code above the store, on every host.
    pub fn in_memory(store_name: &'static str) -> Result<Self, CaKeyStoreError> {
        let store = keyring_core::mock::Store::new().map_err(|error| CaKeyStoreError::Failed {
            store: store_name,
            reason: describe_store_error(&error),
        })?;
        Ok(Self::new(KeyringSource::Explicit(store), store_name))
    }

    /// A store over `source`, named `store_name` in diagnostics.
    pub fn new(source: KeyringSource, store_name: &'static str) -> Self {
        Self {
            source,
            store_name,
            interaction: KeystoreInteraction::NotAllowed,
        }
    }

    fn entry(&self, fingerprint: &str) -> Result<keyring_core::Entry, CaKeyStoreError> {
        let store = self.store_name;
        let unavailable = |reason: String| CaKeyStoreError::Unavailable { store, reason };
        match &self.source {
            KeyringSource::Absent => Err(unavailable("no store exists on this host".to_string())),
            KeyringSource::Explicit(credential_store) => credential_store
                .build(CA_KEY_SERVICE, fingerprint, None)
                .map_err(|error| self.classify(&error, "open the entry")),
            KeyringSource::ProcessDefault => {
                ah_vault::ensure_keystore_installed()
                    .map_err(|error| unavailable(error.to_string()))?;
                keyring_core::Entry::new(CA_KEY_SERVICE, fingerprint).map_err(|error| match error {
                    keyring_core::Error::NoDefaultStore => {
                        unavailable(describe_store_error(&error))
                    }
                    other => self.classify(&other, "open the entry"),
                })
            }
        }
    }

    fn classify(&self, error: &keyring_core::Error, doing: &str) -> CaKeyStoreError {
        let store = self.store_name;
        match keystore_refusal(error) {
            Some(refusal) => CaKeyStoreError::NotAuthorized {
                store,
                reason: refusal_reason(refusal, doing),
            },
            None => match error {
                keyring_core::Error::NoDefaultStore => CaKeyStoreError::Unavailable {
                    store,
                    reason: describe_store_error(error),
                },
                other => CaKeyStoreError::Failed {
                    store,
                    reason: format!("{doing}: {}", describe_store_error(other)),
                },
            },
        }
    }

    fn get_now(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        let entry = self.entry(fingerprint)?;
        match entry.get_secret() {
            Ok(secret) => {
                let secret = Zeroizing::new(secret);
                let text = std::str::from_utf8(&secret).map_err(|_| CaKeyStoreError::Failed {
                    store: self.store_name,
                    reason: "the stored proxy CA key is not PEM text".to_string(),
                })?;
                Ok(Some(Zeroizing::new(text.to_string())))
            }
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(error) => Err(self.classify(&error, "read the key")),
        }
    }

    fn put_now(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        let entry = self.entry(fingerprint)?;
        entry
            .set_secret(key_pem.as_bytes())
            .map_err(|error| self.classify(&error, "store the key"))?;
        confirm_read_back(self.store_name, self.get_now(fingerprint)?, key_pem)
    }

    fn remove_now(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        let entry = self.entry(fingerprint)?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring_core::Error::NoEntry) => Ok(false),
            Err(error) => Err(self.classify(&error, "remove the key")),
        }
    }
}

impl CaKeyStore for KeyringCaKeyStore {
    fn store_name(&self) -> &'static str {
        self.store_name
    }

    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        let this = self.clone();
        let fingerprint = fingerprint.to_string();
        bounded(self.store_name, self.interaction, move || {
            this.get_now(&fingerprint)
        })
    }

    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        // The Secret Service releases the secret to any client of the
        // unlocked collection, so reading it is the existence check.
        Ok(self.get(fingerprint)?.is_some())
    }

    fn put(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        let this = self.clone();
        let fingerprint = fingerprint.to_string();
        let key_pem = Zeroizing::new(key_pem.to_string());
        bounded(self.store_name, self.interaction, move || {
            this.put_now(&fingerprint, &key_pem)
        })
    }

    fn remove(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        let this = self.clone();
        let fingerprint = fingerprint.to_string();
        bounded(self.store_name, self.interaction, move || {
            this.remove_now(&fingerprint)
        })
    }

    fn access(&self, _fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        Ok(KeyAccess::NotApplicable)
    }
}

/// An error unless `read_back` is exactly `expected`; a key is never
/// reported as stored (and a key file never deleted) on a store that dropped
/// or altered it.
fn confirm_read_back(
    store: &'static str,
    read_back: Option<Zeroizing<String>>,
    expected: &str,
) -> Result<(), CaKeyStoreError> {
    match read_back {
        Some(read_back) if read_back.as_str() == expected => Ok(()),
        Some(_) => Err(CaKeyStoreError::Failed {
            store,
            reason: "the stored key did not read back unchanged".to_string(),
        }),
        None => Err(CaKeyStoreError::Failed {
            store,
            reason: "the key was not found right after it was stored".to_string(),
        }),
    }
}

/// What a refusal means, without claiming a person refused unless one did.
fn refusal_reason(refusal: KeystoreRefusal, doing: &str) -> String {
    match refusal {
        KeystoreRefusal::InteractionNotAllowed => format!(
            "{doing}: the store could not ask for approval (no dialog was allowed, the session has \
             no window server, or the keychain is locked); run `{FIX_PROXY_TRUST_COMMAND}` in a \
             terminal of the logged-in session"
        ),
        KeystoreRefusal::AuthFailed | KeystoreRefusal::UserCanceled => format!(
            "{doing}: access was not granted to this binary; run `{FIX_PROXY_TRUST_COMMAND}` to \
             restore the key's access list"
        ),
    }
}

/// A store error, described without any secret bytes some variants carry.
fn describe_store_error(error: &keyring_core::Error) -> String {
    use keyring_core::Error as E;
    match error {
        E::PlatformFailure(inner) => format!("platform failure: {inner}"),
        E::NoStorageAccess(inner) => format!("no storage access: {inner}"),
        E::NoEntry => "no entry".to_string(),
        E::BadEncoding(_) => "the stored value is not in the expected encoding".to_string(),
        E::BadDataFormat(_, inner) => format!("the stored value is malformed: {inner}"),
        E::BadStoreFormat(what) => format!("the store is malformed: {what}"),
        E::TooLong(name, limit) => format!("{name} exceeds the store's limit of {limit}"),
        E::Invalid(name, why) => format!("invalid {name}: {why}"),
        E::Ambiguous(entries) => format!("{} entries match", entries.len()),
        E::NoDefaultStore => "no credential store is installed".to_string(),
        E::NotSupportedByStore(what) => format!("not supported by the store: {what}"),
        other => format!("{other:?}").chars().take(200).collect(),
    }
}

/// The Agent Harbor binaries that may read a proxy CA key: `ah`, which
/// creates and migrates it, and `llm-api-proxy`, which signs with it.
///
/// `this_binary` is the running executable; `sibling_name` the other one's
/// file name, looked up next to it (both ship in one directory in every
/// package), and `extra` any other path the caller resolved (such as
/// `AH_LLM_API_PROXY_BIN`). Paths that do not exist are left out, and each
/// path appears once, canonicalized.
pub fn key_users(this_binary: &Path, sibling_name: &str, extra: &[PathBuf]) -> Vec<PathBuf> {
    let mut users: Vec<PathBuf> = Vec::new();
    let mut add = |path: &Path| {
        if path.is_file() {
            let path = canonical(path);
            if !users.contains(&path) {
                users.push(path);
            }
        }
    };
    add(this_binary);
    for dir in [this_binary.parent(), canonical(this_binary).parent()].into_iter().flatten() {
        add(&dir.join(sibling_name));
    }
    for path in extra {
        add(path);
    }
    users
}

/// One CA key that another Agent Harbor binary read from the OS store and
/// handed to this process, as a read-only [`CaKeyStore`].
///
/// The local proxy's device CA key is read by `ah` alone and handed to
/// `llm-api-proxy raw-tls-mitm-launch` on a pipe (decision Q108,
/// `specs/Remote-LLM-Proxy-Trust.md` § Keychain access after an upgrade):
/// on macOS a Keychain item can be read without a dialog only by binaries
/// in its partition list, which holds the binary that created it, so a
/// second binary on the access list is not enough. The proxy loads the CA
/// through this store, which checks nothing itself; the CA state directory
/// still checks the key is its certificate's.
pub struct HandedOverCaKey {
    fingerprint: String,
    key_pem: Zeroizing<String>,
}

impl HandedOverCaKey {
    /// The key of the CA whose fingerprint is `fingerprint`.
    pub fn new(fingerprint: impl Into<String>, key_pem: Zeroizing<String>) -> Self {
        Self {
            fingerprint: fingerprint.into(),
            key_pem,
        }
    }

    const STORE: &'static str = "the key handed over by ah";

    fn read_only() -> CaKeyStoreError {
        CaKeyStoreError::Failed {
            store: Self::STORE,
            reason: "a handed-over key cannot be changed".to_string(),
        }
    }
}

/// The key never reaches a log.
impl fmt::Debug for HandedOverCaKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandedOverCaKey")
            .field("fingerprint", &self.fingerprint)
            .field("key_pem", &"<redacted>")
            .finish()
    }
}

impl CaKeyStore for HandedOverCaKey {
    fn store_name(&self) -> &'static str {
        Self::STORE
    }

    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        Ok((fingerprint == self.fingerprint).then(|| self.key_pem.clone()))
    }

    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        Ok(fingerprint == self.fingerprint)
    }

    fn put(&self, _fingerprint: &str, _key_pem: &str) -> Result<(), CaKeyStoreError> {
        Err(Self::read_only())
    }

    fn remove(&self, _fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        Err(Self::read_only())
    }

    fn access(&self, _fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        Ok(KeyAccess::NotApplicable)
    }
}

/// The OS secret store a test run may not use: every operation is
/// [`CaKeyStoreError::Unavailable`] with the refusal
/// ([`ah_vault::os_keyring_refusal`]), so the caller takes the key-file
/// fallback where its platform allows one and fails loudly where it does not,
/// instead of reaching the developer's login Keychain or Secret Service.
#[derive(Debug)]
struct RefusedCaKeyStore {
    reason: String,
}

impl RefusedCaKeyStore {
    const STORE: &'static str = "the OS secret store";

    fn refused<T>(&self) -> Result<T, CaKeyStoreError> {
        Err(CaKeyStoreError::Unavailable {
            store: Self::STORE,
            reason: self.reason.clone(),
        })
    }
}

impl CaKeyStore for RefusedCaKeyStore {
    fn store_name(&self) -> &'static str {
        Self::STORE
    }

    fn get(&self, _fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        self.refused()
    }

    fn contains(&self, _fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.refused()
    }

    fn put(&self, _fingerprint: &str, _key_pem: &str) -> Result<(), CaKeyStoreError> {
        self.refused()
    }

    fn remove(&self, _fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        self.refused()
    }

    fn access(&self, _fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        self.refused()
    }
}

/// The OS secret store of this host for proxy CA keys.
///
/// On macOS the login Keychain, with `trusted_apps` as the access list of
/// the keys this process creates (and as the expected list
/// [`CaKeyStore::access`] compares with); elsewhere the `keyring_core`
/// native store. Under a test run, a store that refuses every operation
/// ([`ah_vault::os_keyring_refusal`]), unless the test selected the
/// simulated Keychain.
pub fn os_store(
    interaction: KeystoreInteraction,
    trusted_apps: Vec<PathBuf>,
) -> Arc<dyn CaKeyStore> {
    // Test harnesses only (debug builds): the simulated Keychain.
    #[cfg(debug_assertions)]
    if let Some(store) =
        simulated_keychain::SimulatedKeychainCaKeyStore::from_env(&trusted_apps, interaction)
    {
        return store;
    }
    if let Some(reason) = ah_vault::os_keyring_refusal() {
        return Arc::new(RefusedCaKeyStore { reason });
    }
    #[cfg(target_os = "macos")]
    {
        Arc::new(macos::MacKeychainCaKeyStore::login(
            trusted_apps,
            interaction,
        ))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = trusted_apps;
        Arc::new(KeyringCaKeyStore::process_default(interaction))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use keyring_core::api::CredentialStoreApi as _;

    fn mock_store() -> KeyringCaKeyStore {
        let store = keyring_core::mock::Store::new().expect("mock store");
        KeyringCaKeyStore::new(KeyringSource::Explicit(store), "the test store")
    }

    /// The test-harness override of `serve-remote`'s key custody is honoured
    /// by a debug build only, and only for the exact value `1`: a release
    /// build can never be told to keep a CA key in a file.
    #[test]
    fn only_a_debug_build_honours_the_test_key_file_override() {
        use std::ffi::OsStr;
        assert!(key_in_file_requested(true, Some(OsStr::new("1"))));
        assert!(!key_in_file_requested(false, Some(OsStr::new("1"))));
        for value in [
            None,
            Some(OsStr::new("")),
            Some(OsStr::new("0")),
            Some(OsStr::new("yes")),
        ] {
            assert!(!key_in_file_requested(true, value), "{value:?}");
            assert!(!key_in_file_requested(false, value), "{value:?}");
        }
    }

    #[test]
    fn keyring_store_round_trips_replaces_and_removes() {
        let store = mock_store();
        let fingerprint = "ab".repeat(32);
        assert!(store.get(&fingerprint).expect("get").is_none());
        assert!(!store.contains(&fingerprint).expect("contains"));
        store.put(&fingerprint, "KEY-ONE").expect("put");
        assert_eq!(
            store.get(&fingerprint).expect("get").expect("present").as_str(),
            "KEY-ONE"
        );
        store.put(&fingerprint, "KEY-TWO").expect("replace");
        assert_eq!(
            store.get(&fingerprint).expect("get").expect("present").as_str(),
            "KEY-TWO"
        );
        assert_eq!(
            store.access(&fingerprint).expect("access"),
            KeyAccess::NotApplicable
        );
        assert!(store.remove(&fingerprint).expect("remove"));
        assert!(!store.remove(&fingerprint).expect("remove again"));
        assert!(!store.contains(&fingerprint).expect("contains"));
    }

    #[test]
    fn an_absent_store_is_unavailable_not_failed() {
        let store = KeyringCaKeyStore::new(KeyringSource::Absent, "the test store");
        let error = store.get("00").expect_err("absent");
        assert!(error.is_unavailable(), "{error}");
        assert!(store.put("00", "KEY").expect_err("absent").is_unavailable());
    }

    #[test]
    fn a_failing_store_is_failed_and_never_echoes_the_key() {
        let mock = keyring_core::mock::Store::new().expect("mock store");
        let store = KeyringCaKeyStore::new(KeyringSource::Explicit(mock.clone()), "the test store");
        let entry = mock.build(CA_KEY_SERVICE, "cd", None).expect("entry");
        let credential: &keyring_core::mock::Cred =
            entry.as_any().downcast_ref().expect("a mock credential");
        credential.set_error(keyring_core::Error::PlatformFailure("broken bus".into()));
        let error = store.put("cd", "SECRET-KEY-MATERIAL").expect_err("fails");
        assert!(!error.is_unavailable());
        assert!(
            !error.to_string().contains("SECRET-KEY-MATERIAL"),
            "{error}"
        );
    }

    #[test]
    fn access_comparison_reports_missing_and_unexpected_binaries() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ah = dir.path().join("ah");
        let proxy = dir.path().join("llm-api-proxy");
        let other = dir.path().join("other");
        for path in [&ah, &proxy, &other] {
            std::fs::write(path, b"").expect("write");
        }
        assert_eq!(
            KeyAccess::compare(&[ah.clone(), proxy.clone()], &[proxy.clone(), ah.clone()]),
            KeyAccess::Restricted
        );
        let wrong = KeyAccess::compare(&[ah.clone(), proxy.clone()], &[ah.clone(), other.clone()]);
        let KeyAccess::OtherApplications {
            missing,
            unexpected,
        } = &wrong
        else {
            panic!("{wrong:?}");
        };
        assert_eq!(missing, &vec![canonical(&proxy)]);
        assert_eq!(unexpected, &vec![canonical(&other)]);
        let problem = wrong.problem().expect("a problem");
        assert!(
            problem.contains("llm-api-proxy") && problem.contains("other"),
            "{problem}"
        );
        assert!(KeyAccess::AnyApplication.problem().is_some());
        assert!(KeyAccess::Restricted.problem().is_none());
    }

    /// Decision Q108's signing follow-up: after an upgrade of a team-signed
    /// build, the access list still names the previous build's paths, and
    /// their entries admit the new binaries by code requirement. That is
    /// this installation's list, not a foreign one; an entry that admits
    /// nothing expected still is.
    #[test]
    fn an_entry_that_admits_the_new_build_by_requirement_is_this_installations() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = |name: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(&path, b"").expect("write");
            path
        };
        let old_ah = path("old/bin/ah");
        let old_proxy = path("old/bin/llm-api-proxy");
        let new_ah = path("new/bin/ah");
        let new_proxy = path("new/bin/llm-api-proxy");
        let other = path("other");
        let expected = [new_ah.clone(), new_proxy.clone()];
        let entry = |path: &Path, admits: &[&Path]| ListedApplication {
            path: path.to_path_buf(),
            admits: admits.iter().map(|path| path.to_path_buf()).collect(),
        };
        assert_eq!(
            KeyAccess::compare_listed(
                &expected,
                &[entry(&old_ah, &[&new_ah]), entry(&old_proxy, &[&new_proxy])]
            ),
            KeyAccess::Restricted
        );
        // Ad-hoc entries admit only their own build: by path, the old
        // binaries are foreign and the new ones missing.
        let KeyAccess::OtherApplications {
            missing,
            unexpected,
        } = KeyAccess::compare_listed(&expected, &[entry(&old_ah, &[]), entry(&old_proxy, &[])])
        else {
            panic!("ad-hoc entries of another build");
        };
        assert_eq!(missing, vec![canonical(&new_ah), canonical(&new_proxy)]);
        assert_eq!(unexpected, vec![canonical(&old_ah), canonical(&old_proxy)]);
        // A foreign entry stays foreign beside a matching one.
        let KeyAccess::OtherApplications {
            missing,
            unexpected,
        } = KeyAccess::compare_listed(
            &expected,
            &[entry(&old_ah, &[&new_ah, &new_proxy]), entry(&other, &[])],
        )
        else {
            panic!("a foreign entry");
        };
        assert!(missing.is_empty(), "{missing:?}");
        assert_eq!(unexpected, vec![canonical(&other)]);
    }

    #[test]
    fn a_handed_over_key_serves_its_ca_only_and_cannot_be_changed() {
        let store = HandedOverCaKey::new("ab", Zeroizing::new("SECRET-KEY".to_string()));
        assert_eq!(
            store.get("ab").expect("get").expect("present").as_str(),
            "SECRET-KEY"
        );
        assert!(store.get("cd").expect("get").is_none());
        assert!(store.contains("ab").expect("contains"));
        assert!(!store.contains("cd").expect("contains"));
        assert!(store.put("ab", "OTHER").is_err());
        assert!(store.remove("ab").is_err());
        assert_eq!(
            store.access("ab").expect("access"),
            KeyAccess::NotApplicable
        );
        assert!(!format!("{store:?}").contains("SECRET-KEY"));
    }

    #[test]
    fn key_users_finds_the_sibling_binary_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let ah = dir.path().join("ah");
        let proxy = dir.path().join("llm-api-proxy");
        std::fs::write(&ah, b"").expect("write ah");
        assert_eq!(key_users(&ah, "llm-api-proxy", &[]), vec![canonical(&ah)]);
        std::fs::write(&proxy, b"").expect("write proxy");
        assert_eq!(
            key_users(&ah, "llm-api-proxy", std::slice::from_ref(&proxy)),
            vec![canonical(&ah), canonical(&proxy)]
        );
    }
}
