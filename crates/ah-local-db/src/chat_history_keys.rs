// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Where the chat history master key (`M_chat`) lives, and how it is loaded.
//!
//! Normative text: `specs/Encrypted-Chat-History-Database.md` § "Key storage"
//! (under § 2.2), delivered by milestone SDS1. In short:
//!
//! - **The OS store is always consulted first** (the macOS login Keychain, the
//!   Windows Credential Manager, the Secret Service on Linux).
//! - **macOS and Windows** keep the key in the OS store only. A `0600` key file
//!   ("mirror") written by earlier versions is imported into the store when the
//!   store has no key, and deleted once the store is confirmed to hold the key.
//!   No key file is ever written there.
//! - **Linux** uses a key file only when `[history] key-storage = "file"` is
//!   configured, or when no Secret Service exists. Either way it logs a warning,
//!   because any process running as the user can read that file. The file is
//!   created atomically with mode `0600` ([`crate::secret_file`]).
//! - **There is no fallback key.** When no key can be loaded the error is
//!   [`ChatHistoryError::KeyUnavailable`], which callers report as "history
//!   unavailable" together with its reason.
//!
//! The platform is a value ([`KeyStorePlatform`]) rather than only a `cfg`, and
//! the credential store is injectable ([`KeyStoreSource`]), so the macOS and
//! Windows policies are exercised by tests on every host against the
//! `keyring_core` mock store. The production entry point,
//! [`ChatHistoryMasterKeyLoader::new`], selects the running platform and the
//! process-wide native store.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_vault_crypto::key::{KEY_LEN, SymmetricKey};
use keyring_core::CredentialStore;

use crate::chat_history::{
    CHAT_HISTORY_KEYCHAIN_ACCOUNT, CHAT_HISTORY_KEYCHAIN_SERVICE, ChatHistoryError,
    ChatHistoryResult,
};
use crate::secret_file::{SecretFileCreation, create_secret_file, ensure_secret_file_private};

/// File name of the Linux file-backed master key inside the state directory.
pub const CHAT_HISTORY_KEY_FILE_NAME: &str = "chat-history.master.key";

/// Environment variable naming an explicit key-file path (Linux file storage,
/// and the legacy mirror location on macOS and Windows).
pub const CHAT_HISTORY_KEY_FILE_ENV: &str = "AH_CHAT_HISTORY_KEY_FILE";

/// `[history] key-storage`: where the master key may be kept
/// ([`ah_domain_types::history_key_storage::HistoryKeyStorage`], shared with
/// the configuration that validates it). `OsStore` keeps the key only in the
/// OS credential store, except on a Linux host that has no Secret Service,
/// which falls back to the key file with a warning; `File` is honoured on
/// Linux only, and macOS and Windows ignore it with a warning.
pub use ah_domain_types::history_key_storage::HistoryKeyStorage as ChatHistoryKeyStorage;

/// Something that supplies the chat history master key.
///
/// The production source is [`ChatHistoryMasterKeyLoader`]. Consumers (the
/// REST handlers, the CLI) take the trait so tests can supply a failing or
/// fixed source; no implementation may fall back to a constant key.
pub trait ChatHistoryKeySource: Send + Sync + std::fmt::Debug {
    /// Load (or provision) the master key.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::KeyUnavailable`] with the reason.
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey>;
}

impl ChatHistoryKeySource for ChatHistoryMasterKeyLoader {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        self.load_or_provision()
    }
}

/// A key source that never yields a key: history is unavailable, with the
/// given reason. The default for servers built without a configured source.
#[derive(Debug, Clone)]
pub struct UnavailableKeySource {
    reason: String,
}

impl UnavailableKeySource {
    /// A source that always fails with `reason`.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
        }
    }
}

impl ChatHistoryKeySource for UnavailableKeySource {
    fn load_master_key(&self) -> ChatHistoryResult<SymmetricKey> {
        Err(ChatHistoryError::KeyUnavailable(self.reason.clone()))
    }
}

/// The key-storage policy family a host belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStorePlatform {
    /// macOS: the login Keychain only.
    MacOs,
    /// Windows: the Credential Manager only.
    Windows,
    /// Linux and the other Unix systems: the Secret Service, or a key file.
    Linux,
}

impl KeyStorePlatform {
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

    /// Whether this platform may keep the master key in a file at all.
    pub const fn allows_key_file(self) -> bool {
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
}

/// Which credential store the loader talks to.
#[derive(Clone)]
pub enum KeyStoreSource {
    /// The process-wide `keyring_core` default store, installing the platform's
    /// native store first when none is installed (production).
    ProcessDefault,
    /// A specific store (tests use `keyring_core::mock::Store`).
    Explicit(Arc<CredentialStore>),
    /// No OS store exists on this host (a Linux build without Secret Service
    /// support, or a test simulating one).
    Absent,
}

impl std::fmt::Debug for KeyStoreSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProcessDefault => f.write_str("ProcessDefault"),
            Self::Explicit(_) => f.write_str("Explicit(..)"),
            Self::Absent => f.write_str("Absent"),
        }
    }
}

/// Why the OS store could not be used.
enum StoreProblem {
    /// There is no store on this host at all.
    Absent(String),
    /// A store exists but the operation failed (locked, denied, broken).
    Failed(String),
}

/// Loads, provisions and (on macOS and Windows) migrates the chat history
/// master key according to the platform policy described in the module docs.
#[derive(Debug, Clone)]
pub struct ChatHistoryMasterKeyLoader {
    service: String,
    account: String,
    platform: KeyStorePlatform,
    storage: ChatHistoryKeyStorage,
    key_file: Option<PathBuf>,
    store: KeyStoreSource,
}

impl ChatHistoryMasterKeyLoader {
    /// The production loader: the running platform, the native OS store, the
    /// production Keychain entry, and the default key-file path.
    pub fn new(storage: ChatHistoryKeyStorage) -> Self {
        Self {
            service: CHAT_HISTORY_KEYCHAIN_SERVICE.to_string(),
            account: CHAT_HISTORY_KEYCHAIN_ACCOUNT.to_string(),
            platform: KeyStorePlatform::current(),
            storage,
            key_file: default_master_key_file_path(),
            store: KeyStoreSource::ProcessDefault,
        }
    }

    /// Use another OS-store entry (service, account).
    #[must_use]
    pub fn with_entry(mut self, service: impl Into<String>, account: impl Into<String>) -> Self {
        self.service = service.into();
        self.account = account.into();
        self
    }

    /// Apply another platform's policy.
    #[must_use]
    pub const fn with_platform(mut self, platform: KeyStorePlatform) -> Self {
        self.platform = platform;
        self
    }

    /// Talk to another credential store.
    #[must_use]
    pub fn with_store(mut self, store: KeyStoreSource) -> Self {
        self.store = store;
        self
    }

    /// Use another key-file path (`None`: no key file anywhere).
    #[must_use]
    pub fn with_key_file(mut self, key_file: Option<PathBuf>) -> Self {
        self.key_file = key_file;
        self
    }

    /// The configured storage.
    pub const fn storage(&self) -> ChatHistoryKeyStorage {
        self.storage
    }

    /// The key-file path this loader reads, writes or retires.
    pub fn key_file(&self) -> Option<&Path> {
        self.key_file.as_deref()
    }

    /// Whether this loader keeps the key in the file rather than the OS store.
    const fn file_storage_selected(&self) -> bool {
        self.platform.allows_key_file() && matches!(self.storage, ChatHistoryKeyStorage::File)
    }

    /// Load the master key, provisioning a fresh random one when none exists.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::KeyUnavailable`] when no key can be loaded or
    /// stored; the message says why. Never returns a fallback key.
    pub fn load_or_provision(&self) -> ChatHistoryResult<SymmetricKey> {
        if matches!(self.storage, ChatHistoryKeyStorage::File) && !self.platform.allows_key_file() {
            tracing::warn!(
                store = self.platform.store_name(),
                "[history] key-storage = \"file\" is not supported on this platform; the chat \
                 history key is kept in the OS store only"
            );
        }

        let entry = match self.open_entry() {
            Ok(entry) => entry,
            Err(problem) => return self.without_store(problem),
        };

        match entry.get_secret() {
            Ok(secret) => {
                let key = key_from_store_secret(&self.service, &self.account, &secret)?;
                if !self.file_storage_selected() {
                    self.retire_key_file(&key);
                }
                Ok(key)
            }
            Err(keyring_core::Error::NoEntry) => self.provision(&entry),
            Err(err) => self.without_store(StoreProblem::Failed(format!(
                "reading {}/{} failed: {}",
                self.service,
                self.account,
                describe_store_error(&err)
            ))),
        }
    }

    /// The store has no key: import a legacy key file, or create a new key.
    fn provision(&self, entry: &keyring_core::Entry) -> ChatHistoryResult<SymmetricKey> {
        if self.file_storage_selected() {
            return self.load_or_create_key_file();
        }
        // An earlier version may have kept the key only in the file (for
        // example when the Keychain refused a write over SSH). Data is sealed
        // under that key, so it is imported rather than replaced.
        if let Some(existing) = self.read_legacy_key_file() {
            self.store_and_confirm(entry, &existing)?;
            self.retire_key_file(&existing);
            return Ok(existing);
        }
        let fresh = SymmetricKey::generate();
        self.store_and_confirm(entry, &fresh)?;
        Ok(fresh)
    }

    /// No usable OS store. Only Linux has somewhere else to go.
    fn without_store(&self, problem: StoreProblem) -> ChatHistoryResult<SymmetricKey> {
        let (reason, store_absent) = match problem {
            StoreProblem::Absent(reason) => (reason, true),
            StoreProblem::Failed(reason) => (reason, false),
        };
        if !self.platform.allows_key_file() {
            return Err(ChatHistoryError::KeyUnavailable(format!(
                "{} is unavailable: {reason}",
                self.platform.store_name()
            )));
        }
        let key_file_exists = self.key_file.as_deref().is_some_and(Path::exists);
        // A store that exists but failed (locked, denied) may hold the real
        // key. Creating a new file key then would split the history in two, so
        // only an explicit configuration or an existing file allows it.
        if store_absent || self.file_storage_selected() || key_file_exists {
            tracing::debug!(reason = %reason, "OS store not used for the chat history key");
            return self.load_or_create_key_file();
        }
        Err(ChatHistoryError::KeyUnavailable(format!(
            "{} is unavailable ({reason}); set [history] key-storage = \"file\" to keep the chat \
             history key in a key file instead",
            self.platform.store_name()
        )))
    }

    fn open_entry(&self) -> Result<keyring_core::Entry, StoreProblem> {
        match &self.store {
            KeyStoreSource::Absent => Err(StoreProblem::Absent(format!(
                "{} is not available on this host",
                self.platform.store_name()
            ))),
            KeyStoreSource::Explicit(store) => store
                .build(&self.service, &self.account, None)
                .map_err(|err| StoreProblem::Failed(describe_store_error(&err))),
            KeyStoreSource::ProcessDefault => {
                ah_vault::ensure_keystore_installed()
                    .map_err(|err| StoreProblem::Absent(err.to_string()))?;
                keyring_core::Entry::new(&self.service, &self.account).map_err(|err| match err {
                    keyring_core::Error::NoDefaultStore => {
                        StoreProblem::Absent(describe_store_error(&err))
                    }
                    other => StoreProblem::Failed(describe_store_error(&other)),
                })
            }
        }
    }

    /// Write `key` to the store and read it back, so a key is never reported as
    /// stored (and a legacy file never deleted) on a store that dropped it.
    fn store_and_confirm(
        &self,
        entry: &keyring_core::Entry,
        key: &SymmetricKey,
    ) -> ChatHistoryResult<()> {
        let unavailable = |what: String| {
            ChatHistoryError::KeyUnavailable(format!(
                "could not store the chat history key in {}: {what}",
                self.platform.store_name()
            ))
        };
        entry
            .set_secret(key.as_bytes())
            .map_err(|err| unavailable(describe_store_error(&err)))?;
        let read_back = entry.get_secret().map_err(|err| {
            unavailable(format!("read-back failed: {}", describe_store_error(&err)))
        })?;
        if read_back.as_slice() != key.as_bytes().as_slice() {
            return Err(unavailable(
                "the stored key did not read back unchanged".into(),
            ));
        }
        Ok(())
    }

    /// Linux file storage: read the key file, or create it.
    fn load_or_create_key_file(&self) -> ChatHistoryResult<SymmetricKey> {
        let Some(path) = self.key_file.as_deref() else {
            return Err(ChatHistoryError::KeyUnavailable(format!(
                "{} is unavailable and no key-file location could be determined",
                self.platform.store_name()
            )));
        };
        tracing::warn!(
            path = %path.display(),
            "the chat history key is kept in a key file; any process running as this user can \
             read it (configure a Secret Service to keep it in the OS store)"
        );
        for _ in 0..2 {
            if let Some(key) = read_key_file(path)? {
                return Ok(key);
            }
            let fresh = SymmetricKey::generate();
            match create_secret_file(path, fresh.as_bytes()) {
                Ok(SecretFileCreation::Created) => return Ok(fresh),
                // Another process created it first: read theirs.
                Ok(SecretFileCreation::AlreadyExists) => {}
                Err(err) => {
                    return Err(ChatHistoryError::KeyUnavailable(format!(
                        "could not create the key file {}: {err}",
                        path.display()
                    )));
                }
            }
        }
        Err(ChatHistoryError::KeyUnavailable(format!(
            "the key file {} disappeared while it was being created",
            path.display()
        )))
    }

    /// Read a legacy mirror for import. A malformed or unreadable mirror holds
    /// no usable key, so it is reported and ignored.
    fn read_legacy_key_file(&self) -> Option<SymmetricKey> {
        let path = self.key_file.as_deref()?;
        match read_key_file(path) {
            Ok(key) => key,
            Err(err) => {
                tracing::warn!(path = %path.display(), error = %err, "ignoring an unusable chat history key file");
                None
            }
        }
    }

    /// Delete the key file once the OS store holds `confirmed`. Leaving it
    /// would keep the key readable by every process running as the user.
    fn retire_key_file(&self, confirmed: &SymmetricKey) {
        let Some(path) = self.key_file.as_deref() else {
            return;
        };
        if !path.exists() {
            return;
        }
        let differs =
            matches!(read_key_file(path), Ok(Some(ref k)) if k.as_bytes() != confirmed.as_bytes());
        if differs {
            tracing::warn!(
                path = %path.display(),
                "the chat history key file held a different key than the OS store; the OS store's \
                 key is authoritative"
            );
        }
        match std::fs::remove_file(path) {
            Ok(()) => tracing::info!(
                path = %path.display(),
                "removed the chat history key file: the key is held by the OS store"
            ),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => tracing::warn!(
                path = %path.display(),
                error = %err,
                "could not remove the chat history key file; remove it by hand"
            ),
        }
    }
}

/// `$AH_CHAT_HISTORY_KEY_FILE`, else `<state dir>/chat-history.master.key`.
pub fn default_master_key_file_path() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var(CHAT_HISTORY_KEY_FILE_ENV) {
        let trimmed = explicit.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    crate::Database::default_base_dir()
        .ok()
        .map(|dir| dir.join(CHAT_HISTORY_KEY_FILE_NAME))
}

/// Read a key file: 32 raw bytes, or 64 hex characters. `Ok(None)` when it does
/// not exist. Its permissions are tightened to owner-only.
fn read_key_file(path: &Path) -> ChatHistoryResult<Option<SymmetricKey>> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(ChatHistoryError::KeyUnavailable(format!(
                "could not read the key file {}: {err}",
                path.display()
            )));
        }
    };
    ensure_secret_file_private(path).map_err(|err| {
        ChatHistoryError::KeyUnavailable(format!(
            "could not make the key file {} owner-only: {err}",
            path.display()
        ))
    })?;
    let mut key = [0u8; KEY_LEN];
    if bytes.len() == KEY_LEN {
        key.copy_from_slice(&bytes);
        return Ok(Some(SymmetricKey::from_bytes(key)));
    }
    let decoded = std::str::from_utf8(&bytes).ok().and_then(|text| hex::decode(text.trim()).ok());
    match decoded {
        Some(decoded) if decoded.len() == KEY_LEN => {
            key.copy_from_slice(&decoded);
            Ok(Some(SymmetricKey::from_bytes(key)))
        }
        _ => Err(ChatHistoryError::KeyUnavailable(format!(
            "the key file {} is not a {KEY_LEN}-byte key",
            path.display()
        ))),
    }
}

fn key_from_store_secret(
    service: &str,
    account: &str,
    secret: &[u8],
) -> ChatHistoryResult<SymmetricKey> {
    let bytes: [u8; KEY_LEN] = secret.try_into().map_err(|_| {
        ChatHistoryError::KeyUnavailable(format!(
            "the OS store entry {service}/{account} holds {} bytes, expected {KEY_LEN}",
            secret.len()
        ))
    })?;
    Ok(SymmetricKey::from_bytes(bytes))
}

/// A store error, described without any secret bytes some variants carry.
fn describe_store_error(err: &keyring_core::Error) -> String {
    use keyring_core::Error as E;
    match err {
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

#[cfg(test)]
mod tests {
    //! Mock justification: the OS stores (Keychain, Credential Manager, Secret
    //! Service) cannot be driven headlessly, and the macOS and Windows policies
    //! must be verified on every host. The `keyring_core` mock store is the
    //! crate's own test double with the same `Entry` API the native stores
    //! implement; everything else (key files, permissions) is the real
    //! filesystem.
    use super::*;

    fn mock_store() -> Arc<CredentialStore> {
        keyring_core::mock::Store::new().expect("mock store")
    }

    fn loader(
        platform: KeyStorePlatform,
        storage: ChatHistoryKeyStorage,
        store: KeyStoreSource,
        key_file: &Path,
    ) -> ChatHistoryMasterKeyLoader {
        ChatHistoryMasterKeyLoader::new(storage)
            .with_entry("agent-harbor.chat-history.test", "master-key-test")
            .with_platform(platform)
            .with_store(store)
            .with_key_file(Some(key_file.to_path_buf()))
    }

    fn put(store: &Arc<CredentialStore>, key: &[u8; KEY_LEN]) {
        store
            .build("agent-harbor.chat-history.test", "master-key-test", None)
            .expect("entry")
            .set_secret(key)
            .expect("seed store");
    }

    fn stored(store: &Arc<CredentialStore>) -> Option<Vec<u8>> {
        store
            .build("agent-harbor.chat-history.test", "master-key-test", None)
            .expect("entry")
            .get_secret()
            .ok()
    }

    /// SDS1 verification. The store holds key A, the legacy mirror holds key
    /// B: loading returns A and, on macOS, deletes the mirror. With an empty
    /// store and no mirror, a new key is created in the store only.
    #[test]
    fn test_master_key_prefers_os_store_and_never_writes_mirror_on_macos() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mirror = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        let key_a = [0xA1u8; KEY_LEN];
        let key_b = [0xB2u8; KEY_LEN];

        // Store A, mirror B.
        let store = mock_store();
        put(&store, &key_a);
        std::fs::write(&mirror, key_b).expect("write mirror");
        let mac = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::clone(&store)),
            &mirror,
        );
        let loaded = mac.load_or_provision().expect("load");
        assert_eq!(
            loaded.as_bytes(),
            &key_a,
            "the OS store's key wins over the mirror"
        );
        assert!(
            !mirror.exists(),
            "the mirror is deleted once the Keychain holds the key"
        );
        assert_eq!(stored(&store).as_deref(), Some(key_a.as_slice()));

        // Loading again neither changes the key nor writes a mirror.
        let again = mac.load_or_provision().expect("reload");
        assert_eq!(again.as_bytes(), &key_a);
        assert!(!mirror.exists(), "macOS never writes a mirror");

        // Empty store, no mirror: a new key, in the store only.
        let empty = mock_store();
        let mac_empty = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::clone(&empty)),
            &mirror,
        );
        let fresh = mac_empty.load_or_provision().expect("provision");
        assert_eq!(
            stored(&empty).as_deref(),
            Some(fresh.as_bytes().as_slice()),
            "the new key is in the store"
        );
        assert!(
            !mirror.exists(),
            "the new key is never mirrored to a file on macOS"
        );
        assert_ne!(fresh.as_bytes(), &key_a, "a fresh random key is generated");
    }

    #[test]
    fn legacy_mirror_is_imported_into_an_empty_store_then_deleted() {
        // Linux with the default `os-store` migrates the same way.
        for platform in [
            KeyStorePlatform::MacOs,
            KeyStorePlatform::Windows,
            KeyStorePlatform::Linux,
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mirror = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
            let legacy = [0x3Cu8; KEY_LEN];
            // Hex form, which earlier versions also accepted.
            std::fs::write(&mirror, hex::encode(legacy)).expect("write mirror");
            let store = mock_store();
            let l = loader(
                platform,
                ChatHistoryKeyStorage::OsStore,
                KeyStoreSource::Explicit(Arc::clone(&store)),
                &mirror,
            );
            let key = l.load_or_provision().expect("load");
            assert_eq!(
                key.as_bytes(),
                &legacy,
                "{platform:?}: existing data stays readable"
            );
            assert_eq!(stored(&store).as_deref(), Some(legacy.as_slice()));
            assert!(
                !mirror.exists(),
                "{platform:?}: the mirror is deleted after the import"
            );
        }
    }

    /// A store whose entries hold nothing and refuse every write: a Keychain
    /// that is locked for writing. The `keyring_core` mock can only fail the
    /// next call of any kind, which is the read that precedes the write here.
    #[derive(Debug)]
    struct RefusingStore;

    #[derive(Debug)]
    struct RefusingCred;

    impl keyring_core::api::CredentialApi for RefusingCred {
        fn set_secret(&self, _secret: &[u8]) -> keyring_core::Result<()> {
            Err(keyring_core::Error::NoStorageAccess(
                "the keychain is locked".into(),
            ))
        }
        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            Err(keyring_core::Error::NoEntry)
        }
        fn delete_credential(&self) -> keyring_core::Result<()> {
            Err(keyring_core::Error::NoEntry)
        }
        fn get_credential(&self) -> keyring_core::Result<Option<Arc<keyring_core::Credential>>> {
            Err(keyring_core::Error::NoEntry)
        }
        fn get_specifiers(&self) -> Option<(String, String)> {
            None
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl keyring_core::api::CredentialStoreApi for RefusingStore {
        fn vendor(&self) -> String {
            "refusing test store".into()
        }
        fn id(&self) -> String {
            "refusing".into()
        }
        fn build(
            &self,
            _service: &str,
            _user: &str,
            _modifiers: Option<&std::collections::HashMap<&str, &str>>,
        ) -> keyring_core::Result<keyring_core::Entry> {
            Ok(keyring_core::Entry::new_with_credential(Arc::new(
                RefusingCred,
            )))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    #[test]
    fn mirror_is_kept_when_the_store_refuses_the_import() {
        for platform in [KeyStorePlatform::MacOs, KeyStorePlatform::Windows] {
            let dir = tempfile::tempdir().expect("tempdir");
            let mirror = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
            std::fs::write(&mirror, [0x11u8; KEY_LEN]).expect("write mirror");
            let l = loader(
                platform,
                ChatHistoryKeyStorage::OsStore,
                KeyStoreSource::Explicit(Arc::new(RefusingStore)),
                &mirror,
            );
            let err = l.load_or_provision().expect_err("an unstored key is not used");
            assert!(
                matches!(err, ChatHistoryError::KeyUnavailable(_)),
                "{platform:?}: {err}"
            );
            assert!(
                mirror.exists(),
                "{platform:?}: an unconfirmed import never deletes the only copy"
            );
            assert_eq!(std::fs::read(&mirror).expect("read"), vec![0x11u8; KEY_LEN]);
        }
    }

    #[test]
    fn a_new_key_is_never_used_when_the_store_refuses_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(RefusingStore)),
            &key_file,
        );
        assert!(matches!(
            l.load_or_provision(),
            Err(ChatHistoryError::KeyUnavailable(_))
        ));
        assert!(!key_file.exists(), "no key file is written instead");
    }

    #[test]
    fn linux_with_a_failing_store_and_no_file_does_not_split_the_history() {
        // A Secret Service that exists but fails (locked) may hold the real
        // key: provisioning a file key then would seal new data under a second
        // key. Only explicit file storage allows it.
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        let store = mock_store();
        put(&store, &[0x42u8; KEY_LEN]);
        store
            .build("agent-harbor.chat-history.test", "master-key-test", None)
            .expect("entry")
            .as_any()
            .downcast_ref::<keyring_core::mock::Cred>()
            .expect("mock credential")
            .set_error(keyring_core::Error::NoStorageAccess("locked".into()));
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::clone(&store)),
            &key_file,
        );
        let err = l.load_or_provision().expect_err("locked store, no file");
        assert!(
            matches!(err, ChatHistoryError::KeyUnavailable(ref m) if m.contains("key-storage = \"file\"")),
            "the error names the remedy: {err}"
        );
        assert!(!key_file.exists());
    }

    #[test]
    fn linux_with_a_failing_store_still_reads_an_existing_key_file() {
        // An earlier version mirrored the key to this file; while the Secret
        // Service is locked the file is the only reachable copy. It is read,
        // never replaced, and kept until the store confirms the key.
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        std::fs::write(&key_file, [0x5Cu8; KEY_LEN]).expect("seed");
        let store = mock_store();
        put(&store, &[0x5Cu8; KEY_LEN]);
        store
            .build("agent-harbor.chat-history.test", "master-key-test", None)
            .expect("entry")
            .as_any()
            .downcast_ref::<keyring_core::mock::Cred>()
            .expect("mock credential")
            .set_error(keyring_core::Error::NoStorageAccess("locked".into()));
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::clone(&store)),
            &key_file,
        );
        assert_eq!(
            l.load_or_provision().expect("file key").as_bytes(),
            &[0x5Cu8; KEY_LEN]
        );
        assert!(
            key_file.exists(),
            "kept while the store cannot confirm the key"
        );
        // The mock fails one call only: now the store answers, holds the same
        // key, and the file is retired.
        assert_eq!(
            l.load_or_provision().expect("store key").as_bytes(),
            &[0x5Cu8; KEY_LEN]
        );
        assert!(
            !key_file.exists(),
            "deleted once the store confirms the key"
        );
    }

    #[test]
    fn unavailable_source_reports_its_reason() {
        let err = UnavailableKeySource::new("not configured")
            .load_master_key()
            .expect_err("never a key");
        assert!(matches!(err, ChatHistoryError::KeyUnavailable(ref m) if m == "not configured"));
    }

    #[test]
    fn macos_and_windows_never_fall_back_to_a_file_or_a_constant_key() {
        for platform in [KeyStorePlatform::MacOs, KeyStorePlatform::Windows] {
            for storage in [ChatHistoryKeyStorage::OsStore, ChatHistoryKeyStorage::File] {
                let dir = tempfile::tempdir().expect("tempdir");
                let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
                let l = loader(platform, storage, KeyStoreSource::Absent, &key_file);
                let err = l.load_or_provision().expect_err("no store, no key");
                assert!(
                    matches!(err, ChatHistoryError::KeyUnavailable(ref m) if m.contains("unavailable")),
                    "{platform:?}/{storage:?}: {err}"
                );
                assert!(
                    !key_file.exists(),
                    "{platform:?}/{storage:?}: no key file is written"
                );
            }
        }
    }

    #[test]
    fn linux_without_secret_service_uses_an_owner_only_key_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join("state").join(CHAT_HISTORY_KEY_FILE_NAME);
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Absent,
            &key_file,
        );
        let first = l.load_or_provision().expect("file key");
        assert_eq!(
            std::fs::read(&key_file).expect("read"),
            first.as_bytes().to_vec()
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&key_file).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let second = l.load_or_provision().expect("reload");
        assert_eq!(
            first.as_bytes(),
            second.as_bytes(),
            "the file key is stable"
        );
    }

    #[test]
    fn linux_with_secret_service_keeps_the_key_out_of_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        let store = mock_store();
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::clone(&store)),
            &key_file,
        );
        let key = l.load_or_provision().expect("provision");
        assert_eq!(stored(&store).as_deref(), Some(key.as_bytes().as_slice()));
        assert!(!key_file.exists());
    }

    #[test]
    fn linux_file_storage_consults_the_store_first_then_uses_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        let key_a = [0xA1u8; KEY_LEN];

        let holding = mock_store();
        put(&holding, &key_a);
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::File,
            KeyStoreSource::Explicit(Arc::clone(&holding)),
            &key_file,
        );
        assert_eq!(l.load_or_provision().expect("load").as_bytes(), &key_a);
        assert!(
            !key_file.exists(),
            "a key the store holds is not copied to a file"
        );

        let empty = mock_store();
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::File,
            KeyStoreSource::Explicit(Arc::clone(&empty)),
            &key_file,
        );
        let file_key = l.load_or_provision().expect("file key");
        assert!(
            key_file.exists(),
            "configured file storage creates the key file"
        );
        assert_eq!(
            stored(&empty),
            None,
            "file storage does not write the store"
        );
        assert_eq!(
            l.load_or_provision().expect("reload").as_bytes(),
            file_key.as_bytes()
        );
    }

    #[test]
    fn a_wrong_length_store_secret_is_an_error_not_a_new_key() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = mock_store();
        store
            .build("agent-harbor.chat-history.test", "master-key-test", None)
            .expect("entry")
            .set_secret(b"short")
            .expect("seed");
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::clone(&store)),
            &dir.path().join(CHAT_HISTORY_KEY_FILE_NAME),
        );
        assert!(matches!(
            l.load_or_provision(),
            Err(ChatHistoryError::KeyUnavailable(_))
        ));
        assert_eq!(
            stored(&store).as_deref(),
            Some(b"short".as_slice()),
            "never overwritten"
        );
    }

    #[test]
    fn a_malformed_key_file_is_never_replaced_in_file_storage() {
        let dir = tempfile::tempdir().expect("tempdir");
        let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
        std::fs::write(&key_file, b"not a key").expect("seed");
        let l = loader(
            KeyStorePlatform::Linux,
            ChatHistoryKeyStorage::File,
            KeyStoreSource::Absent,
            &key_file,
        );
        assert!(matches!(
            l.load_or_provision(),
            Err(ChatHistoryError::KeyUnavailable(_))
        ));
        assert_eq!(std::fs::read(&key_file).expect("read"), b"not a key");
    }
}
