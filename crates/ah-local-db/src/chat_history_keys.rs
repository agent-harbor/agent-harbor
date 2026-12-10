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
//! - **No wait is unbounded** (§ "Keystore prompts and updates"). The store is
//!   called on a worker thread ([`ah_vault::keystore_prompt`]) and the loader
//!   waits at most [`KeystoreInteraction::wait_bound`]. With
//!   [`KeystoreInteraction::NotAllowed`] the macOS Keychain may not show a
//!   dialog at all, so an item this build is not yet trusted for is refused at
//!   once. A call still waiting on a dialog is shared by every later load
//!   (one dialog at a time), and its answer, if it comes after the bound, is
//!   handed to the next load.
//!
//! **Tests never reach the real entries** (§ "Key storage", "Keys in tests").
//! A debug build of a process started by a test harness takes its keys from
//! [`TEST_INJECTED_KEYS_DIR_ENV`] when the harness names a directory there,
//! and otherwise, during a test run ([`TEST_RUN_MARKER_ENVS`]), treats the
//! process-default OS store as absent unless the harness declared it private
//! ([`TEST_ISOLATED_OS_STORE_ENV`]). A release build reads none of these
//! variables ([`TestKeyCustody::of_process`]).
//!
//! The platform is a value ([`KeyStorePlatform`]) rather than only a `cfg`, and
//! the credential store is injectable ([`KeyStoreSource`]), so the macOS and
//! Windows policies are exercised by tests on every host against the
//! `keyring_core` mock store. The production entry point,
//! [`ChatHistoryMasterKeyLoader::new`], selects the running platform and the
//! process-wide native store.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ah_vault::keystore_prompt::{
    KeystoreRefusal, KeystoreWait, PendingKeystoreCall, keystore_refusal,
};
use ah_vault_crypto::key::{KEY_LEN, SymmetricKey};
use keyring_core::CredentialStore;

/// Whether loading the key may show the user a keystore dialog
/// (re-exported from [`ah_vault::keystore_prompt`]).
pub use ah_vault::keystore_prompt::KeystoreInteraction;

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

/// Test harnesses only: an absolute directory from which a **debug build**
/// loads every key a production loader ([`ChatHistoryMasterKeyLoader::new`])
/// asks for, as an owner-only file per entry ([`injected_key_file_name`]),
/// created on first use. Neither the OS store nor any other key file is
/// consulted. It covers the chat-history master key and the daemon key
/// (`agent-harbor.daemon-db`) alike, in the daemon, the CLI and every server
/// a test starts, because they all build their loader with
/// [`ChatHistoryMasterKeyLoader::new`].
///
/// A release build ignores the variable: it is read only under
/// `debug_assertions` ([`TestKeyCustody::of_process`]), so no setting of a
/// shipped install can move its keys out of the OS store. This follows the
/// proxy CA's `AH_TEST_PROXY_CA_KEY_IN_FILE`
/// (`specs/Remote-LLM-Proxy-Trust.md` § CA trust and key custody, "Tests").
/// A value that is not an absolute path fails every load instead of falling
/// back to the OS store.
pub const TEST_INJECTED_KEYS_DIR_ENV: &str = "AH_TEST_INJECTED_KEYS_DIR";

/// Test harnesses only: set to `1`, a debug build in a test run uses the
/// process-default OS store even though no keys are injected. A harness sets
/// it when it gave the process a private store: a macOS login Keychain in the
/// test's own `HOME` (`tests/common/isolated_keychain.rs`), or a Secret
/// Service on a private session bus. Ignored by release builds.
pub const TEST_ISOLATED_OS_STORE_ENV: &str = "AH_TEST_ISOLATED_OS_STORE";

/// Variables whose presence marks a test run: cargo-nextest sets
/// `NEXTEST_RUN_ID` in every test process
/// (<https://nexte.st/docs/configuration/env-vars/>), and
/// `scripts/run-test-suite.sh` exports `AH_TEST_SUITE_RUN_ID`. Processes a
/// test starts inherit them unless the test clears the environment.
pub const TEST_RUN_MARKER_ENVS: [&str; 2] = ["NEXTEST_RUN_ID", "AH_TEST_SUITE_RUN_ID"];

/// How this process's production key loaders find their keys: the
/// production policy, or one of the test-harness arrangements above.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestKeyCustody {
    /// The production policy (every release build, and a debug build outside
    /// a test run).
    Production,
    /// Keys are files in this directory ([`TEST_INJECTED_KEYS_DIR_ENV`]).
    Injected(PathBuf),
    /// [`TEST_INJECTED_KEYS_DIR_ENV`] is set to something that is not an
    /// absolute path; every load fails.
    InvalidInjection(OsString),
    /// A test run without injected keys: the process-default OS store is
    /// treated as absent, so the real entry is never read or created. On
    /// Linux the loader then uses its key file, as on a host without a
    /// Secret Service; on macOS and Windows the key is unavailable.
    TestRunWithoutOsStore,
    /// A test run whose harness declared the process-default OS store private
    /// ([`TEST_ISOLATED_OS_STORE_ENV`]).
    IsolatedOsStore,
}

impl TestKeyCustody {
    /// This process's custody: [`Self::resolve`] over the build kind and the
    /// process environment.
    pub fn of_process() -> Self {
        Self::resolve(cfg!(debug_assertions), |name| std::env::var_os(name))
    }

    /// The custody of a `debug_build` (or release) process whose environment
    /// is `var`. A release build is always [`Self::Production`].
    pub fn resolve(debug_build: bool, var: impl Fn(&str) -> Option<OsString>) -> Self {
        if !debug_build {
            return Self::Production;
        }
        if let Some(dir) = var(TEST_INJECTED_KEYS_DIR_ENV) {
            let path = PathBuf::from(&dir);
            return if path.is_absolute() {
                Self::Injected(path)
            } else {
                Self::InvalidInjection(dir)
            };
        }
        let in_test_run = TEST_RUN_MARKER_ENVS
            .iter()
            .any(|name| var(name).is_some_and(|value| !value.is_empty()));
        if !in_test_run {
            return Self::Production;
        }
        if var(TEST_ISOLATED_OS_STORE_ENV).is_some_and(|value| value == "1") {
            Self::IsolatedOsStore
        } else {
            Self::TestRunWithoutOsStore
        }
    }
}

/// The file name of entry `service`/`account` in an injected key directory:
/// `<service>.<account>.key`, with every character other than ASCII letters,
/// digits, `.`, `-` and `_` replaced by `_`, so an entry name can never name
/// a path outside the directory.
pub fn injected_key_file_name(service: &str, account: &str) -> String {
    let clean = |part: &str| -> String {
        part.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    };
    format!("{}.{}.key", clean(service), clean(account))
}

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

    /// What the user does when the store waits for, or was refused, an
    /// approval.
    pub const fn approval_remedy(self) -> &'static str {
        match self {
            Self::MacOs => {
                "macOS asks once for every build of ah it has not seen (after each update of an \
                 ad-hoc-signed build, such as a Nix install): run `ah chat-history status` in a \
                 terminal and choose \"Always Allow\" in the Keychain dialog, then retry"
            }
            Self::Windows => "unlock the Windows Credential Manager, then retry",
            Self::Linux => "unlock the login keyring of the Secret Service, then retry",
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

/// The outcome of one load on the worker thread. The error is kept as its
/// reason so the outcome can be shared by every waiter.
type LoadOutcome = Result<SymmetricKey, String>;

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
    interaction: KeystoreInteraction,
    /// Overrides [`KeystoreInteraction::wait_bound`] (tests).
    wait_bound: Option<Duration>,
    /// Where a test harness keeps this process's keys ([`TestKeyCustody`]);
    /// applies only while the store is [`KeyStoreSource::ProcessDefault`].
    test_custody: TestKeyCustody,
    /// Only read a key that exists; never create one ([`Self::existing_only`]).
    existing_only: bool,
    /// The load currently running, or finished but not yet collected. Shared
    /// by clones, so a daemon that clones its loader still raises one dialog
    /// at a time.
    in_flight: Arc<Mutex<Option<PendingKeystoreCall<LoadOutcome>>>>,
}

impl ChatHistoryMasterKeyLoader {
    /// The production loader: the running platform, the native OS store, the
    /// production Keychain entry, and the default key-file path. It may not
    /// prompt ([`KeystoreInteraction::NotAllowed`]) unless
    /// [`Self::with_interaction`] says a user can answer.
    ///
    /// In a debug build started by a test harness, the process's
    /// [`TestKeyCustody`] applies: injected keys, or no OS store.
    pub fn new(storage: ChatHistoryKeyStorage) -> Self {
        Self {
            service: CHAT_HISTORY_KEYCHAIN_SERVICE.to_string(),
            account: CHAT_HISTORY_KEYCHAIN_ACCOUNT.to_string(),
            platform: KeyStorePlatform::current(),
            storage,
            key_file: default_master_key_file_path(),
            store: KeyStoreSource::ProcessDefault,
            interaction: KeystoreInteraction::NotAllowed,
            wait_bound: None,
            test_custody: TestKeyCustody::of_process(),
            existing_only: false,
            in_flight: Arc::new(Mutex::new(None)),
        }
    }

    /// Apply `custody` instead of the process's [`TestKeyCustody`] (tests of
    /// the custody itself).
    #[must_use]
    pub fn with_test_custody(mut self, custody: TestKeyCustody) -> Self {
        self.test_custody = custody;
        self
    }

    /// Load only a key that already exists, wherever the policy keeps it,
    /// and never create, store, import or retire one.
    ///
    /// For a process that reads data another process sealed under the key: a
    /// process that is not the daemon opening the daemon's encrypted
    /// `daemon.sqlite` (`crate::daemon_db_key`). Minting a fresh key there
    /// would not open the file, and a key it stored would then be loaded by
    /// the daemon in place of the one the file is encrypted under. A key the
    /// policy finds only in a legacy key file is returned without importing
    /// it into the store or deleting the file; the owner of the key does that.
    #[must_use]
    pub const fn existing_only(mut self) -> Self {
        self.existing_only = true;
        self
    }

    /// Whether this loader only reads an existing key ([`Self::existing_only`]).
    pub const fn is_existing_only(&self) -> bool {
        self.existing_only
    }

    /// The test-harness custody this loader applies.
    pub const fn test_custody(&self) -> &TestKeyCustody {
        &self.test_custody
    }

    /// Whether the OS store may ask the user (a Keychain dialog).
    #[must_use]
    pub const fn with_interaction(mut self, interaction: KeystoreInteraction) -> Self {
        self.interaction = interaction;
        self
    }

    /// Wait at most `bound` for the store instead of the mode's
    /// [`KeystoreInteraction::wait_bound`].
    #[must_use]
    pub const fn with_wait_bound(mut self, bound: Duration) -> Self {
        self.wait_bound = Some(bound);
        self
    }

    /// Whether the OS store may ask the user.
    pub const fn interaction(&self) -> KeystoreInteraction {
        self.interaction
    }

    /// The longest [`Self::load_or_provision`] waits for the store.
    pub fn wait_bound(&self) -> Duration {
        self.wait_bound.unwrap_or_else(|| self.interaction.wait_bound())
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
    /// Waits at most [`Self::wait_bound`]: the store is called on a worker
    /// thread, and a store still waiting for the user after the bound yields
    /// an error that names the entry and the remedy.
    ///
    /// # Errors
    ///
    /// [`ChatHistoryError::KeyUnavailable`] when no key can be loaded or
    /// stored; the message says why. Never returns a fallback key.
    pub fn load_or_provision(&self) -> ChatHistoryResult<SymmetricKey> {
        let call = self.join_or_start_load()?;
        let bound = self.wait_bound();
        match call.wait(bound) {
            KeystoreWait::Finished(outcome) => {
                self.forget_load(&call);
                outcome.map_err(ChatHistoryError::KeyUnavailable)
            }
            KeystoreWait::Panicked => {
                self.forget_load(&call);
                Err(ChatHistoryError::KeyUnavailable(
                    "the key loader failed unexpectedly".into(),
                ))
            }
            KeystoreWait::TimedOut => Err(self.timed_out(bound)),
        }
    }

    /// The error for a store call that outlived `bound`. It says what the wait
    /// may have been for, never that anybody refused.
    fn timed_out(&self, bound: Duration) -> ChatHistoryError {
        let why = match self.interaction {
            KeystoreInteraction::Allowed => {
                "it is probably waiting for someone to approve access (its dialog may be \
                 queued behind another program's pending Keychain dialog)"
            }
            // The store was told not to show a dialog, so it is not waiting
            // for this process's approval.
            KeystoreInteraction::NotAllowed => {
                "this ah did not let it show a dialog, so it is busy or waiting on something \
                 else, such as another program's pending Keychain dialog or a locked keyring"
            }
        };
        ChatHistoryError::KeyUnavailable(format!(
            "{} did not answer within {} for {}/{}: {why}. {}",
            self.platform.store_name(),
            describe_wait(bound),
            self.service,
            self.account,
            self.platform.approval_remedy()
        ))
    }

    /// The load to wait for: the one still running (its dialog may be on
    /// screen), a finished one whose key nobody has collected yet, or a new
    /// one. A finished load that failed is not reused, so the next load asks
    /// the store again.
    fn join_or_start_load(&self) -> ChatHistoryResult<PendingKeystoreCall<LoadOutcome>> {
        let mut slot = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(call) = slot.as_ref() {
            let reusable = call.is_running() || matches!(call.result_if_finished(), Some(Ok(_)));
            if reusable {
                return Ok(call.clone());
            }
        }
        let loader = self.clone();
        let call = PendingKeystoreCall::start(self.interaction, move || {
            loader.load_now().map_err(|err| match err {
                ChatHistoryError::KeyUnavailable(reason) => reason,
                other => other.to_string(),
            })
        })
        .map_err(|err| {
            ChatHistoryError::KeyUnavailable(format!("could not start the key loader: {err}"))
        })?;
        *slot = Some(call.clone());
        Ok(call)
    }

    /// Drop `call` from the in-flight slot once its outcome was delivered.
    fn forget_load(&self, call: &PendingKeystoreCall<LoadOutcome>) {
        let mut slot = self.in_flight.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|current| current.same_call(call)) {
            *slot = None;
        }
    }

    /// The load itself, on the worker thread: may block on the store.
    fn load_now(&self) -> ChatHistoryResult<SymmetricKey> {
        // A test harness's custody replaces the process-default store only;
        // a loader given an explicit store (`with_store`) uses that store.
        if matches!(self.store, KeyStoreSource::ProcessDefault) {
            match &self.test_custody {
                TestKeyCustody::Injected(dir) => return self.load_injected_key(dir),
                TestKeyCustody::InvalidInjection(value) => {
                    return Err(ChatHistoryError::KeyUnavailable(format!(
                        "{TEST_INJECTED_KEYS_DIR_ENV} must name an absolute directory, not \
                         {value:?}"
                    )));
                }
                TestKeyCustody::TestRunWithoutOsStore => {
                    return self.without_store(StoreProblem::Absent(format!(
                        "a test run never uses {} (set {TEST_INJECTED_KEYS_DIR_ENV} to inject \
                         keys)",
                        self.platform.store_name()
                    )));
                }
                TestKeyCustody::Production | TestKeyCustody::IsolatedOsStore => {}
            }
        }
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
                if !self.file_storage_selected() && !self.existing_only {
                    self.retire_key_file(&key);
                }
                Ok(key)
            }
            Err(keyring_core::Error::NoEntry) if self.existing_only => {
                self.existing_without_entry()
            }
            Err(keyring_core::Error::NoEntry) => self.provision(&entry),
            // The key exists but the store will not release it to this build
            // without the user. Never provision or fall back to a file here:
            // that would split the history under a second key.
            Err(err) => match keystore_refusal(&err) {
                Some(refusal) => Err(self.refused(refusal, "reading")),
                None => self.without_store(StoreProblem::Failed(format!(
                    "reading {}/{} failed: {}",
                    self.service,
                    self.account,
                    describe_store_error(&err)
                ))),
            },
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

    /// [`Self::existing_only`] and the store has no entry: the key file the
    /// policy uses (file storage), or a legacy key file, read as it is.
    fn existing_without_entry(&self) -> ChatHistoryResult<SymmetricKey> {
        if self.file_storage_selected() {
            return self.load_or_create_key_file();
        }
        self.read_legacy_key_file().ok_or_else(|| {
            ChatHistoryError::KeyUnavailable(format!(
                "{} holds no {}/{} key",
                self.platform.store_name(),
                self.service,
                self.account
            ))
        })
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
        entry.set_secret(key.as_bytes()).map_err(|err| match keystore_refusal(&err) {
            Some(refusal) => self.refused(refusal, "storing"),
            None => unavailable(describe_store_error(&err)),
        })?;
        let read_back = entry.get_secret().map_err(|err| match keystore_refusal(&err) {
            Some(refusal) => self.refused(refusal, "reading back"),
            None => unavailable(format!("read-back failed: {}", describe_store_error(&err))),
        })?;
        if read_back.as_slice() != key.as_bytes().as_slice() {
            return Err(unavailable(
                "the stored key did not read back unchanged".into(),
            ));
        }
        Ok(())
    }

    /// The error for a store that refused to release (or store) the entry
    /// without the user's approval.
    ///
    /// Says "denied" only on evidence that a person refused: a failure after a
    /// dialog this loader let the store show
    /// ([`KeystoreRefusal::is_explicit_denial`]). With the Keychain's user
    /// interface off, an unapproved build gets `errSecAuthFailed` without any
    /// dialog, so that answer only means "not granted".
    fn refused(&self, refusal: KeystoreRefusal, doing: &str) -> ChatHistoryError {
        let store = self.platform.store_name();
        let (service, account) = (&self.service, &self.account);
        let why = if refusal.is_explicit_denial(self.interaction) {
            format!(
                "access to {service}/{account} in {store} was denied {doing} it: its dialog was \
                 refused or cancelled, or macOS declined to show one for this build."
            )
        } else {
            match self.interaction {
                // The store was told not to ask. `errSecInteractionNotAllowed`
                // is also the answer for a locked keychain, so the message
                // names that cause too.
                KeystoreInteraction::NotAllowed => format!(
                    "{store} did not grant this build of ah access to {service}/{account} \
                     ({doing} it): no one has approved this build yet, the keychain is locked, \
                     or the request was refused. This ah may not ask (its standard input or \
                     standard error is not a terminal), so no dialog was shown."
                ),
                // Asking was allowed but the store could not ask: a session
                // without a window server (SSH), or a locked keychain.
                KeystoreInteraction::Allowed => format!(
                    "{store} could not ask whether this build of ah may use {service}/{account} \
                     ({doing} it): it cannot show a dialog in this session (for example over \
                     SSH), or the keychain is locked."
                ),
            }
        };
        ChatHistoryError::KeyUnavailable(format!("{why} {}", self.platform.approval_remedy()))
    }

    /// A test harness's injected key for this entry: read it from `dir`, or
    /// create it there (owner-only, atomically) on first use.
    fn load_injected_key(&self, dir: &Path) -> ChatHistoryResult<SymmetricKey> {
        let path = dir.join(injected_key_file_name(&self.service, &self.account));
        tracing::debug!(path = %path.display(), "loading a test harness's injected key");
        self.read_or_create(&path)
    }

    /// The key in the file at `path`, created on first use unless this loader
    /// is [`Self::existing_only`].
    fn read_or_create(&self, path: &Path) -> ChatHistoryResult<SymmetricKey> {
        if !self.existing_only {
            return read_or_create_key_file(path);
        }
        read_key_file(path)?.ok_or_else(|| {
            ChatHistoryError::KeyUnavailable(format!("there is no key file {}", path.display()))
        })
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
        self.read_or_create(path)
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

    /// Delete the key file once the OS store holds `confirmed`, and only when
    /// the file holds that same key. Leaving such a file would keep the key
    /// readable by every process running as the user.
    ///
    /// A file holding another key, or one that cannot be read as a key, is
    /// kept: it may be the only key of a restored state directory, so only the
    /// operator removes it (specs/Encrypted-Chat-History-Database.md § 2.2
    /// "Key storage"). The store's key is still the one used.
    fn retire_key_file(&self, confirmed: &SymmetricKey) {
        let Some(path) = self.key_file.as_deref() else {
            return;
        };
        if !path.exists() {
            return;
        }
        match read_key_file(path) {
            Ok(Some(held)) if held.as_bytes() == confirmed.as_bytes() => {}
            // Removed between the existence check and the read: nothing to do.
            Ok(None) => return,
            Ok(Some(_)) => {
                tracing::warn!(
                    path = %path.display(),
                    store = self.platform.store_name(),
                    "two chat history keys exist: the key file holds a different key than the OS \
                     store; the OS store's key is used and the key file is kept (it may be the \
                     only key of a restored state directory; remove it by hand once it is no \
                     longer needed)"
                );
                return;
            }
            Err(err) => {
                tracing::warn!(
                    path = %path.display(),
                    store = self.platform.store_name(),
                    error = %err,
                    "the chat history key file cannot be read as a key, so it may hold a second \
                     key; the OS store's key is used and the key file is kept (remove it by hand \
                     once it is no longer needed)"
                );
                return;
            }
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

/// Read the key file at `path`, or create it with a fresh key (owner-only,
/// never replacing a file another process created first).
fn read_or_create_key_file(path: &Path) -> ChatHistoryResult<SymmetricKey> {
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

/// A wait bound for messages: whole seconds, or milliseconds below a second.
fn describe_wait(bound: Duration) -> String {
    if bound >= Duration::from_secs(1) {
        format!("{} seconds", bound.as_secs())
    } else {
        format!("{} ms", bound.as_millis())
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
    key_from_file_bytes(path, &bytes).map(Some)
}

/// The key a key file's `bytes` hold: 32 raw bytes, or 64 hex characters.
fn key_from_file_bytes(path: &Path, bytes: &[u8]) -> ChatHistoryResult<SymmetricKey> {
    let mut key = [0u8; KEY_LEN];
    if bytes.len() == KEY_LEN {
        key.copy_from_slice(bytes);
        return Ok(SymmetricKey::from_bytes(key));
    }
    let decoded = std::str::from_utf8(bytes).ok().and_then(|text| hex::decode(text.trim()).ok());
    match decoded {
        Some(decoded) if decoded.len() == KEY_LEN => {
            key.copy_from_slice(&decoded);
            Ok(SymmetricKey::from_bytes(key))
        }
        _ => Err(ChatHistoryError::KeyUnavailable(format!(
            "the key file {} is not a {KEY_LEN}-byte key",
            path.display()
        ))),
    }
}

/// Read the chat history master key from the key file at `path` (32 raw
/// bytes, or 64 hex characters, as [`CHAT_HISTORY_KEY_FILE_NAME`] holds it),
/// and nothing else: no OS store is consulted, no key is provisioned, and the
/// file is not changed (unlike the loader, which tightens a key file's
/// permissions). For a tool that reads another installation's key, such as
/// a backup of that installation's `history.sqlite`
/// (`ah server backup-history-database`), which must never create, replace
/// or touch a key.
///
/// # Errors
///
/// [`ChatHistoryError::KeyUnavailable`] when the file is missing, unreadable
/// or not a key. The message names the file, never the key.
pub fn read_master_key_file(path: &Path) -> ChatHistoryResult<SymmetricKey> {
    let bytes = std::fs::read(path).map_err(|err| {
        ChatHistoryError::KeyUnavailable(format!(
            "could not read the key file {}: {err}",
            path.display()
        ))
    })?;
    key_from_file_bytes(path, &bytes)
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
    //! filesystem. Two hand-written stores stand in for Keychain states the
    //! mock cannot express and a Linux CI host cannot produce: `GatedStore`
    //! blocks every read until the test releases it (a Keychain dialog nobody
    //! answers, or a `securityd` that does not answer), and `StatusStore`
    //! answers with a Keychain status code (`errSecInteractionNotAllowed`,
    //! `errSecAuthFailed`, `errSecUserCanceled`) the way the native store does
    //! when this build is not on the item's access list. The runtime test uses
    //! the real tokio runtime and the real in-memory SQLite database; only the
    //! credential store is the gated double. The real
    //! Keychain path is exercised by the macOS-only, `#[ignore]`d test at the
    //! end of this module.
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
    /// B: loading returns A and keeps the mirror untouched, since it may be
    /// the only key of a restored state directory (§ 2.2 "Key storage"). No
    /// load ever writes a mirror on macOS. With an empty store and no mirror,
    /// a new key is created in the store only.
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
        assert_eq!(
            std::fs::read(&mirror).ok().as_deref(),
            Some(key_b.as_slice()),
            "a mirror holding another key than the Keychain is kept unchanged"
        );
        assert_eq!(stored(&store).as_deref(), Some(key_a.as_slice()));

        // Loading again neither changes the key nor rewrites the mirror.
        let again = mac.load_or_provision().expect("reload");
        assert_eq!(again.as_bytes(), &key_a);
        assert_eq!(
            std::fs::read(&mirror).ok().as_deref(),
            Some(key_b.as_slice()),
            "macOS never writes the Keychain's key to the mirror"
        );

        // Once the operator removes the mirror, loading does not write one.
        std::fs::remove_file(&mirror).expect("operator removes the mirror");
        let after = mac.load_or_provision().expect("reload without mirror");
        assert_eq!(after.as_bytes(), &key_a);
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

    /// specs/Encrypted-Chat-History-Database.md § 2.2 "Key storage": when the
    /// store already holds a key, the store's key is used and the key file is
    /// deleted only when it holds that same key. A file holding another key
    /// may be the only key of a restored state directory, so it is kept (only
    /// the operator removes it). Regression test for
    /// issues/2026-11-30-the-chat-history-key-loader-deletes-a-legacy-key-file-that-holds-another-key-than-the-os-store.org.
    #[test]
    fn a_key_file_holding_another_key_than_the_store_is_kept() {
        let key_1 = [0x11u8; KEY_LEN];
        let key_2 = [0x22u8; KEY_LEN];
        for platform in [
            KeyStorePlatform::MacOs,
            KeyStorePlatform::Windows,
            KeyStorePlatform::Linux,
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);

            // File K1, store K2: the store's key is used, the file is kept.
            std::fs::write(&key_file, key_1).expect("write key file");
            let store = mock_store();
            put(&store, &key_2);
            let l = loader(
                platform,
                ChatHistoryKeyStorage::OsStore,
                KeyStoreSource::Explicit(Arc::clone(&store)),
                &key_file,
            );
            let loaded = l.load_or_provision().expect("load");
            assert_eq!(
                loaded.as_bytes(),
                &key_2,
                "{platform:?}: the OS store's key is used"
            );
            assert_eq!(
                std::fs::read(&key_file).ok().as_deref(),
                Some(key_1.as_slice()),
                "{platform:?}: a key file holding another key is kept unchanged"
            );
            assert_eq!(
                stored(&store).as_deref(),
                Some(key_2.as_slice()),
                "{platform:?}: the store keeps its own key"
            );

            // Control: a file holding the store's key is deleted.
            std::fs::write(&key_file, key_2).expect("rewrite key file");
            let again = l.load_or_provision().expect("reload");
            assert_eq!(again.as_bytes(), &key_2, "{platform:?}");
            assert!(
                !key_file.exists(),
                "{platform:?}: a key file holding the store's key is deleted"
            );
        }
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

    /// The state behind a [`GatedStore`]: how many reads and writes reached
    /// it, and the secret a released read returns (`None`: still blocked).
    #[derive(Debug, Default)]
    struct Gate {
        reads: std::sync::atomic::AtomicUsize,
        writes: std::sync::atomic::AtomicUsize,
        released: Mutex<Option<Vec<u8>>>,
        opened: std::sync::Condvar,
    }

    impl Gate {
        fn release(&self, secret: &[u8]) {
            *self.released.lock().expect("gate") = Some(secret.to_vec());
            self.opened.notify_all();
        }
        fn reads(&self) -> usize {
            self.reads.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn writes(&self) -> usize {
            self.writes.load(std::sync::atomic::Ordering::SeqCst)
        }
    }

    /// A store whose reads block until [`Gate::release`]: a Keychain read
    /// waiting on a dialog nobody answers.
    #[derive(Debug)]
    struct GatedStore(Arc<Gate>);

    #[derive(Debug)]
    struct GatedCred(Arc<Gate>);

    impl keyring_core::api::CredentialApi for GatedCred {
        fn set_secret(&self, _secret: &[u8]) -> keyring_core::Result<()> {
            self.0.writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }
        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            self.0.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let mut released = self.0.released.lock().expect("gate");
            loop {
                if let Some(secret) = released.as_ref() {
                    return Ok(secret.clone());
                }
                released = self.0.opened.wait(released).expect("gate");
            }
        }
        fn delete_credential(&self) -> keyring_core::Result<()> {
            Err(keyring_core::Error::NoEntry)
        }
        fn get_credential(&self) -> keyring_core::Result<Option<Arc<keyring_core::Credential>>> {
            Ok(None)
        }
        fn get_specifiers(&self) -> Option<(String, String)> {
            None
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl keyring_core::api::CredentialStoreApi for GatedStore {
        fn vendor(&self) -> String {
            "gated test store".into()
        }
        fn id(&self) -> String {
            "gated".into()
        }
        fn build(
            &self,
            _service: &str,
            _user: &str,
            _modifiers: Option<&std::collections::HashMap<&str, &str>>,
        ) -> keyring_core::Result<keyring_core::Entry> {
            Ok(keyring_core::Entry::new_with_credential(Arc::new(
                GatedCred(Arc::clone(&self.0)),
            )))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    /// A store that holds the entry but answers every read and write with a
    /// Keychain status, as the native store does for a build that is not on
    /// the item's access list.
    #[derive(Debug)]
    struct StatusStore {
        status: i32,
        writes: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[derive(Debug)]
    struct StatusCred {
        status: i32,
        writes: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl StatusCred {
        fn fail<T>(&self) -> keyring_core::Result<T> {
            Err(keyring_core::Error::PlatformFailure(Box::new(
                ah_vault::keystore_prompt::OsStatusError(self.status),
            )))
        }
    }

    impl keyring_core::api::CredentialApi for StatusCred {
        fn set_secret(&self, _secret: &[u8]) -> keyring_core::Result<()> {
            self.writes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.fail()
        }
        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            self.fail()
        }
        fn delete_credential(&self) -> keyring_core::Result<()> {
            self.fail()
        }
        fn get_credential(&self) -> keyring_core::Result<Option<Arc<keyring_core::Credential>>> {
            self.fail()
        }
        fn get_specifiers(&self) -> Option<(String, String)> {
            None
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl keyring_core::api::CredentialStoreApi for StatusStore {
        fn vendor(&self) -> String {
            "status test store".into()
        }
        fn id(&self) -> String {
            "status".into()
        }
        fn build(
            &self,
            _service: &str,
            _user: &str,
            _modifiers: Option<&std::collections::HashMap<&str, &str>>,
        ) -> keyring_core::Result<keyring_core::Entry> {
            Ok(keyring_core::Entry::new_with_credential(Arc::new(
                StatusCred {
                    status: self.status,
                    writes: Arc::clone(&self.writes),
                },
            )))
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn reason(err: ChatHistoryError) -> String {
        match err {
            ChatHistoryError::KeyUnavailable(reason) => reason,
            other => panic!("expected KeyUnavailable, got {other}"),
        }
    }

    /// A Keychain read that waits on a dialog nobody answers: the load
    /// returns within its bound with an error naming the entry and the
    /// remedy, instead of waiting forever.
    #[test]
    fn a_store_waiting_for_approval_times_out_with_the_remedy() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = Arc::new(Gate::default());
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(GatedStore(Arc::clone(&gate)))),
            &dir.path().join(CHAT_HISTORY_KEY_FILE_NAME),
        )
        .with_interaction(KeystoreInteraction::Allowed)
        .with_wait_bound(Duration::from_millis(300));

        let started = std::time::Instant::now();
        let err = reason(l.load_or_provision().expect_err("no answer, no key"));
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(300), "waited {waited:?}");
        assert!(
            waited < Duration::from_secs(10),
            "bounded: waited {waited:?}"
        );
        assert!(err.contains("did not answer within 300 ms"), "{err}");
        assert!(
            err.contains("agent-harbor.chat-history.test/master-key-test"),
            "names the entry: {err}"
        );
        assert!(err.contains("Always Allow"), "names the remedy: {err}");
        assert_eq!(
            gate.writes(),
            0,
            "no key is provisioned while the read waits"
        );

        // Release the blocked read so its worker thread ends with the test.
        gate.release(&[0x5Au8; KEY_LEN]);
    }

    /// While a dialog is open, later loads wait on the same store call
    /// instead of raising a second dialog, and an answer that arrives after
    /// the bound is handed to the next load without asking the store again.
    #[test]
    fn loads_share_one_pending_approval_and_collect_a_late_answer() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = Arc::new(Gate::default());
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(GatedStore(Arc::clone(&gate)))),
            &dir.path().join(CHAT_HISTORY_KEY_FILE_NAME),
        )
        .with_interaction(KeystoreInteraction::Allowed)
        .with_wait_bound(Duration::from_millis(150));
        // A clone, as the daemon's shared key source would hand out.
        let other = l.clone();

        assert!(l.load_or_provision().is_err());
        assert!(other.load_or_provision().is_err());
        assert_eq!(gate.reads(), 1, "one store call, one dialog");

        let key = [0x42u8; KEY_LEN];
        gate.release(&key);
        let loaded = l
            .clone()
            .with_wait_bound(Duration::from_secs(10))
            .load_or_provision()
            .expect("the late answer is collected");
        assert_eq!(loaded.as_bytes(), &key);
        assert_eq!(gate.reads(), 1, "the late answer did not need a new read");

        // Once collected, the next load reads the store again.
        let again = other.with_wait_bound(Duration::from_secs(10)).load_or_provision();
        assert_eq!(again.expect("reload").as_bytes(), &key);
        assert_eq!(gate.reads(), 2);
    }

    /// The store refuses because this build would need the user's approval
    /// and asking is not allowed: a clear error at once, and never a new key
    /// (which would split the history) or a key file.
    #[test]
    fn interaction_not_allowed_is_reported_and_never_provisions() {
        for platform in [KeyStorePlatform::MacOs, KeyStorePlatform::Linux] {
            let dir = tempfile::tempdir().expect("tempdir");
            let key_file = dir.path().join(CHAT_HISTORY_KEY_FILE_NAME);
            let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let l = loader(
                platform,
                ChatHistoryKeyStorage::OsStore,
                KeyStoreSource::Explicit(Arc::new(StatusStore {
                    status: ah_vault::keystore_prompt::ERR_SEC_INTERACTION_NOT_ALLOWED,
                    writes: Arc::clone(&writes),
                })),
                &key_file,
            );
            assert_eq!(
                l.interaction(),
                KeystoreInteraction::NotAllowed,
                "the default"
            );
            let started = std::time::Instant::now();
            let err = reason(l.load_or_provision().expect_err("refused"));
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "{platform:?}: immediate"
            );
            assert!(err.contains("may not ask"), "{platform:?}: {err}");
            assert!(
                err.contains("agent-harbor.chat-history.test/master-key-test"),
                "{platform:?}: {err}"
            );
            assert!(
                err.contains(platform.approval_remedy()),
                "{platform:?}: names the remedy: {err}"
            );
            assert_eq!(
                writes.load(std::sync::atomic::Ordering::SeqCst),
                0,
                "{platform:?}: no new key"
            );
            assert!(!key_file.exists(), "{platform:?}: no key file");
        }
    }

    #[test]
    fn a_denied_approval_is_reported_as_denied() {
        let dir = tempfile::tempdir().expect("tempdir");
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(StatusStore {
                status: ah_vault::keystore_prompt::ERR_SEC_AUTH_FAILED,
                writes: Arc::clone(&writes),
            })),
            &dir.path().join(CHAT_HISTORY_KEY_FILE_NAME),
        )
        .with_interaction(KeystoreInteraction::Allowed);
        let err = reason(l.load_or_provision().expect_err("denied"));
        assert!(err.contains("was denied"), "{err}");
        assert!(err.contains("Always Allow"), "{err}");
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A loader for `status`, as the native store answers it, with the given
    /// interaction mode; also returns the store's write counter.
    fn status_loader(
        dir: &Path,
        status: i32,
        interaction: KeystoreInteraction,
    ) -> (
        ChatHistoryMasterKeyLoader,
        Arc<std::sync::atomic::AtomicUsize>,
    ) {
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(StatusStore {
                status,
                writes: Arc::clone(&writes),
            })),
            &dir.join(CHAT_HISTORY_KEY_FILE_NAME),
        )
        .with_interaction(interaction);
        (l, writes)
    }

    /// With the Keychain's user interface off, an unapproved build gets
    /// `errSecAuthFailed` without any dialog (the operator's report: "was
    /// denied" although nobody chose Deny). That is reported as "not granted",
    /// never as a denial, with the remedy, and never provisions.
    #[test]
    fn auth_failed_without_a_dialog_is_not_called_a_denial() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (l, writes) = status_loader(
            dir.path(),
            ah_vault::keystore_prompt::ERR_SEC_AUTH_FAILED,
            KeystoreInteraction::NotAllowed,
        );
        let started = std::time::Instant::now();
        let err = reason(l.load_or_provision().expect_err("not granted"));
        assert!(started.elapsed() < Duration::from_secs(5), "immediate");
        assert!(!err.contains("denied"), "no denial without a dialog: {err}");
        assert!(
            err.contains("did not grant this build of ah access"),
            "{err}"
        );
        assert!(err.contains("or the request was refused"), "{err}");
        assert!(err.contains("no dialog was shown"), "{err}");
        assert!(
            err.contains("agent-harbor.chat-history.test/master-key-test"),
            "names the entry: {err}"
        );
        assert!(err.contains("Always Allow"), "names the remedy: {err}");
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);
    }

    /// A cancelled dialog the caller was allowed to show is a person's
    /// refusal and is reported as one.
    #[test]
    fn a_cancelled_dialog_is_reported_as_denied() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (l, writes) = status_loader(
            dir.path(),
            ah_vault::keystore_prompt::ERR_SEC_USER_CANCELED,
            KeystoreInteraction::Allowed,
        );
        let err = reason(l.load_or_provision().expect_err("cancelled"));
        assert!(err.contains("was denied reading it"), "{err}");
        assert!(err.contains("Always Allow"), "{err}");
        assert_eq!(writes.load(std::sync::atomic::Ordering::SeqCst), 0);

        // The same status from a caller that may not ask is not a denial.
        let (l, _) = status_loader(
            dir.path(),
            ah_vault::keystore_prompt::ERR_SEC_USER_CANCELED,
            KeystoreInteraction::NotAllowed,
        );
        let err = reason(l.load_or_provision().expect_err("not granted"));
        assert!(!err.contains("denied"), "{err}");
    }

    /// A caller that may ask, in a session where the Keychain cannot (SSH),
    /// is told so, not that it was denied or that it may not ask.
    #[test]
    fn interaction_not_allowed_for_a_caller_that_may_ask_names_the_session() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (l, _) = status_loader(
            dir.path(),
            ah_vault::keystore_prompt::ERR_SEC_INTERACTION_NOT_ALLOWED,
            KeystoreInteraction::Allowed,
        );
        let err = reason(l.load_or_provision().expect_err("could not ask"));
        assert!(err.contains("could not ask"), "{err}");
        assert!(err.contains("keychain is locked"), "{err}");
        assert!(!err.contains("denied"), "{err}");
        assert!(!err.contains("may not ask"), "{err}");
        assert!(err.contains("Always Allow"), "{err}");
    }

    /// A store that does not answer a caller that may not ask: the error says
    /// the wait was not for this process's dialog, and claims no denial.
    #[test]
    fn a_non_interactive_timeout_names_no_dialog_and_no_denial() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = Arc::new(Gate::default());
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(GatedStore(Arc::clone(&gate)))),
            &dir.path().join(CHAT_HISTORY_KEY_FILE_NAME),
        )
        .with_interaction(KeystoreInteraction::NotAllowed)
        .with_wait_bound(Duration::from_millis(200));
        let started = std::time::Instant::now();
        let err = reason(l.load_or_provision().expect_err("no answer"));
        assert!(started.elapsed() < Duration::from_secs(5), "bounded");
        assert!(err.contains("did not answer within 200 ms"), "{err}");
        assert!(err.contains("did not let it show a dialog"), "{err}");
        assert!(!err.contains("denied"), "{err}");
        assert!(err.contains("Always Allow"), "{err}");
        gate.release(&[0x5Au8; KEY_LEN]);
    }

    /// The whole non-interactive CLI path returns within the bound with a
    /// store that never answers: a tokio runtime built as `ah`'s `main` builds
    /// it, the store opened through `open_with_key_source` (whose
    /// `spawn_blocking` waits for the key), and the runtime then dropped,
    /// which joins its blocking pool. The blocked store call runs on the
    /// loader's own detached thread, so neither the open nor the runtime
    /// shutdown waits for it.
    #[test]
    fn a_store_that_never_answers_does_not_hold_the_cli_runtime() {
        let dir = tempfile::tempdir().expect("tempdir");
        let gate = Arc::new(Gate::default());
        let bound = Duration::from_millis(300);
        let l = loader(
            KeyStorePlatform::MacOs,
            ChatHistoryKeyStorage::OsStore,
            KeyStoreSource::Explicit(Arc::new(GatedStore(Arc::clone(&gate)))),
            &dir.path().join(CHAT_HISTORY_KEY_FILE_NAME),
        )
        .with_interaction(KeystoreInteraction::NotAllowed)
        .with_wait_bound(bound);

        let started = std::time::Instant::now();
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("runtime");
        let outcome = runtime.block_on(async move {
            let db = crate::Database::open_in_memory().await.expect("in-memory database");
            crate::chat_history::EncryptedChatHistoryStore::open_with_key_source(
                db.pool().clone(),
                Arc::new(l),
            )
            .await
            .map(|_| ())
        });
        let returned = started.elapsed();

        // Answers the store 10 s into the shutdown, so that a regression (the
        // store call moved onto the runtime's blocking pool, which the drop
        // below joins) fails the assertion instead of hanging the test. Both
        // the watchdog and the measurement start here rather than at the top
        // of the test, because the subject is `drop(runtime)` alone: timing
        // from `started` also counted the runtime build, the in-memory
        // database open and the 300 ms bound, and that sum reached the 5 s
        // threshold under CI load (5.844 s on run 41362274436) while the
        // shutdown itself was prompt. A pre-spawned watchdog had the same
        // root cause from the other side -- a slow preamble could let it fire
        // during the shutdown and release the call the assertion needs stuck.
        let watchdog_gate = Arc::clone(&gate);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(10));
            watchdog_gate.release(&[0x5Au8; KEY_LEN]);
        });

        let shutdown_started = std::time::Instant::now();
        drop(runtime);
        let shut_down = shutdown_started.elapsed();

        let err = reason(outcome.expect_err("no answer, no store"));
        assert!(err.contains("did not answer within 300 ms"), "{err}");
        assert!(returned >= bound, "waited the bound: {returned:?}");
        assert!(
            shut_down < Duration::from_secs(5),
            "the runtime shutdown did not wait for the stuck store call: {shut_down:?}"
        );
        assert_eq!(gate.reads(), 1);
        // The store call is still blocked after the runtime is gone.
        assert_eq!(gate.writes(), 0);
        gate.release(&[0x5Au8; KEY_LEN]);
    }

    #[test]
    fn the_wait_bound_follows_the_interaction_mode() {
        let l = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore)
            .with_store(KeyStoreSource::Absent);
        assert_eq!(
            l.wait_bound(),
            ah_vault::keystore_prompt::KEYSTORE_NON_INTERACTIVE_WAIT
        );
        let interactive = l.with_interaction(KeystoreInteraction::Allowed);
        assert_eq!(
            interactive.wait_bound(),
            ah_vault::keystore_prompt::KEYSTORE_PROMPT_WAIT
        );
    }

    /// macOS, real login Keychain: simulates the state after an update. The
    /// item is created by `/usr/bin/security`, so this test binary is not on
    /// its access list, exactly as a rebuilt `ah` is not. With prompting not
    /// allowed the load must fail with the approval error well within the
    /// non-interactive bound, show no dialog, leave the item untouched, and
    /// not claim a denial (with the user interface off the Keychain answers
    /// `errSecAuthFailed` although nobody was asked; see
    /// `ah_vault::keystore_prompt`). The elapsed time of this first access
    /// is printed so a slow run can be told apart from a slow `ah` start.
    ///
    /// Ignored by default because it writes to the user's login Keychain and
    /// needs an unlocked one (a CI runner may have none). Where the test item
    /// cannot be created (an SSH session has no unlocked login Keychain) the
    /// test reports SKIP with the `security` error and passes; that is a
    /// setup gap, not a result. Run it on a Mac with
    /// `cargo test -p ah-local-db --lib -- --ignored
    /// macos_real_keychain_untrusted_build_is_refused_without_a_dialog`.
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "writes to the login Keychain; run by hand on a Mac"]
    fn macos_real_keychain_untrusted_build_is_refused_without_a_dialog() {
        use ah_process_output::ReliableOutput;
        let service = format!(
            "agent-harbor.chat-history.prompt-test.{}",
            std::process::id()
        );
        let account = "master-key-test";
        let security = |args: &[&str]| {
            std::process::Command::new("/usr/bin/security")
                .args(args)
                .reliable_output()
                .expect("run /usr/bin/security")
        };
        let added = security(&[
            "add-generic-password",
            "-s",
            &service,
            "-a",
            account,
            "-X",
            &"ab".repeat(KEY_LEN),
        ]);
        if !added.status.success() {
            // Setup failure, not a regression: the item this test needs could
            // not be created, so nothing below would exercise the loader. The
            // usual cause is a session with no unlocked login Keychain (an SSH
            // login, a CI runner), where `security` reports
            // errSecInteractionNotAllowed ("User interaction is not allowed").
            // Skip with the reason instead of failing. Nothing was created, so
            // there is nothing to clean up.
            let stderr = String::from_utf8_lossy(&added.stderr);
            let hint = if stderr.contains("User interaction is not allowed") {
                " (no unlocked login Keychain in this session; run it from a \
                 logged-in desktop session, or unlock the Keychain first with \
                 `security unlock-keychain`)"
            } else {
                ""
            };
            let why = format!(
                "could not create the test Keychain item with `security \
                 add-generic-password` ({}){hint}: {}",
                added.status,
                // One line: the skip record file holds one skip per line.
                stderr.trim().replace(['\r', '\n'], " ")
            );
            // `skip_void!` reports through `tracing`, which this test does not
            // subscribe to; print the reason so the person running it sees it.
            {
                use std::io::Write as _;
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "SKIP: macos_real_keychain_untrusted_build_is_refused_without_a_dialog: {why}"
                );
            }
            ci_skip_tracker::skip_void!(why.as_str());
        }
        // Delete the item however the test ends, including by a panic below.
        struct DeleteItem<'a> {
            service: &'a str,
            account: &'a str,
        }
        impl Drop for DeleteItem<'_> {
            fn drop(&mut self) {
                use ah_process_output::ReliableOutput;
                let _ = std::process::Command::new("/usr/bin/security")
                    .args([
                        "delete-generic-password",
                        "-s",
                        self.service,
                        "-a",
                        self.account,
                    ])
                    .reliable_output();
            }
        }
        let cleanup = DeleteItem {
            service: &service,
            account,
        };

        let dir = tempfile::tempdir().expect("tempdir");
        let l = ChatHistoryMasterKeyLoader::new(ChatHistoryKeyStorage::OsStore)
            .with_entry(&service, account)
            .with_platform(KeyStorePlatform::MacOs)
            .with_key_file(Some(dir.path().join(CHAT_HISTORY_KEY_FILE_NAME)))
            .with_interaction(KeystoreInteraction::NotAllowed);
        let started = std::time::Instant::now();
        let outcome = l.load_or_provision();
        let waited = started.elapsed();
        drop(cleanup);

        {
            use std::io::Write as _;
            let _ = writeln!(
                std::io::stderr().lock(),
                "first Keychain access by this build took {waited:?}"
            );
        }
        let err = reason(outcome.expect_err("this build is not on the access list"));
        assert!(err.contains("may not ask"), "{err}");
        assert!(err.contains("no dialog was shown"), "{err}");
        assert!(!err.contains("denied"), "nobody denied anything: {err}");
        assert!(
            waited < ah_vault::keystore_prompt::KEYSTORE_NON_INTERACTIVE_WAIT,
            "within the non-interactive bound: {waited:?}"
        );
        assert!(
            waited < Duration::from_secs(5),
            "no dialog wait: {waited:?}"
        );
        assert!(
            ah_vault::keystore_prompt::keystore_ui_allowed(),
            "the Keychain user interface is back on after the load"
        );
    }

    /// `ah-vault` keeps its own copy of the test-run keyring refusal (it
    /// cannot depend on `ah-domain-types`); the two must refuse the same
    /// environments with the same message, or the vault and the agents'
    /// keyring reads would disagree about whether a test may reach the
    /// developer's keyring.
    #[test]
    fn the_vaults_keyring_refusal_is_the_shared_one() {
        let names = [
            "NEXTEST",
            "AH_TEST_HARNESS",
            "AH_TEST_SUITE_RUN_ID",
            "AH_TEST_OS_KEYRING",
            "AH_TEST_ISOLATED_OS_STORE",
        ];
        let values = [
            None,
            Some(""),
            Some("0"),
            Some("1"),
            Some("yes"),
            Some("run-7"),
        ];
        // Every combination of the four variables over the six values.
        for index in 0..values.len().pow(names.len() as u32) {
            let mut digits = index;
            let assignment: Vec<Option<&str>> = names
                .iter()
                .map(|_| {
                    let value = values[digits % values.len()];
                    digits /= values.len();
                    value
                })
                .collect();
            let env = |name: &str| {
                names
                    .iter()
                    .position(|candidate| *candidate == name)
                    .and_then(|at| assignment[at])
                    .map(std::ffi::OsString::from)
            };
            assert_eq!(
                ah_vault::os_keyring_refusal_with(env),
                ah_domain_types::test_harness::os_keyring_refusal_with(env),
                "{assignment:?}"
            );
        }
    }
}
