// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon key a process holds for `daemon.sqlite`, and how it gets it
//! (SDS3; `specs/Encrypted-Chat-History-Database.md` § "Encrypting
//! `daemon.sqlite` (SDS3)", "Who loads the daemon key").
//!
//! The keys live in a process registry, by file. Once a key is installed for
//! a file ([`install_daemon_database_key`]), every open of that file in the
//! process ([`crate::Database::open`] and its variants,
//! [`crate::open_sqlite_read_only`], and the notification store through its
//! connect hook) is keyed with it, and an open of any other file is
//! unaffected. A key reaches the registry in one of three ways:
//!
//! - **The daemon** installs it after its own start-time open keyed the file
//!   ([`crate::Database::open_daemon_database`]).
//! - **A child the daemon starts** may be handed it: the daemon writes it into
//!   a pipe whose read end the child inherits, and names that descriptor in
//!   [`DAEMON_DB_KEY_FD_ENV`]. The child reads it once at start
//!   ([`install_inherited_daemon_database_key`]). This saves the child a
//!   keystore read; it is not the only route.
//! - **Any other process loads it itself** (operator decision 3c',
//!   2026-11-24) the first time an opener needs it ([`key_for_open`]): the
//!   file is a daemon database ([`is_daemon_database`]), it is encrypted, or
//!   it is being created while keying is on ([`keying_enabled`]), and the
//!   process does not run in an agent's sandbox
//!   ([`process_runs_in_agent_sandbox`]). The load uses the daemon's loader
//!   and storage policy
//!   ([`crate::history::migration::daemon_database_key_loader`], built by the
//!   factory the program installed with [`install_daemon_database_key_loader`]),
//!   happens at most once per file per process, and installs the key here.
//!   A plaintext file is opened without a key and without a load. No open
//!   converts a plaintext file, the daemon's included (SDS-AREQ14): that is
//!   the gated step, [`crate::daemon_db_conversion::convert_database`].
//!
//! The key never appears in an environment, an argument, a file this module
//! writes, or a log line.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_vault_crypto::SymmetricKey;

/// The environment variable naming the inherited descriptor that carries the
/// daemon key to a child of the daemon, and the file it is for (Unix only).
///
/// The value is `<fd>`; the descriptor holds the 32-byte key followed by the
/// UTF-8 path of the database, and is read to its end once.
pub const DAEMON_DB_KEY_FD_ENV: &str = "AH_DAEMON_DB_KEY_FD";

/// Test harnesses only: set to `1`, a debug build keys `daemon.sqlite` at
/// daemon start ([`keying_enabled`]). Ignored by release builds, as
/// [`crate::TEST_INJECTED_KEYS_DIR_ENV`] is (`TestKeyCustody`).
pub const TEST_DAEMON_DB_KEYING_ENV: &str = "AH_TEST_DAEMON_DB_KEYING";

/// Whether a release build of this platform keys `daemon.sqlite`
/// (`specs/Encrypted-Chat-History-Database.md` § "Plan: switching keying on
/// in release builds", step 6): Linux, since 2026-11-30; Windows, since
/// 2026-12-01, after steps 1 to 5 were built and run there (the operator's
/// decision to switch it on despite the Credential Manager reach gap,
/// `issues/2026-11-27-the-windows-sandbox-does-not-restrict-credential-manager-reach.org`);
/// macOS, since 2026-12-06, after SDS3's suites passed there and every macOS
/// sandbox profile was made to deny the user's Keychains, where the key is
/// kept (`specs/Sensitive-Data-Sources.md`, SDS-AREQ16).
pub const RELEASE_BUILD_KEYS_DAEMON_DATABASE: bool = cfg!(any(
    target_os = "linux",
    target_os = "windows",
    target_os = "macos"
));

/// Whether a new `daemon.sqlite` is created encrypted: the daemon's start
/// and an opener that creates the file create it under the daemon key (SDS3
/// step 4, [`key_for_open`]). It never converts an existing plaintext file
/// (SDS-AREQ14).
///
/// **On in a release build on Linux, Windows and macOS**
/// ([`RELEASE_BUILD_KEYS_DAEMON_DATABASE`], plan step 6), off in a release
/// build elsewhere. It is a code decision, never a configuration setting, so
/// no configuration scope can reach an encryption toggle. A debug build
/// ignores the platform and reads only [`TEST_DAEMON_DB_KEYING_ENV`], so a
/// test switches keying on explicitly
/// (with injected keys) and every other test runs unkeyed, never reaching the
/// OS keystore.
pub fn keying_enabled() -> bool {
    keying_enabled_in(
        cfg!(debug_assertions),
        RELEASE_BUILD_KEYS_DAEMON_DATABASE,
        |name| std::env::var_os(name),
    )
}

/// [`keying_enabled`] for a `debug_build` (or release) process on a platform
/// whose release builds key the file (`release_build_keys`), with the
/// environment `var`. A release build follows the platform alone: the test
/// hook neither turns keying on nor off there.
pub fn keying_enabled_in(
    debug_build: bool,
    release_build_keys: bool,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    if debug_build {
        var(TEST_DAEMON_DB_KEYING_ENV).is_some_and(|value| value == "1")
    } else {
        release_build_keys
    }
}

/// The keys this process holds, by file. One entry in production (the
/// daemon's database); tests run several daemons in one process.
static KEYS: Mutex<Vec<(PathBuf, Arc<SymmetricKey>)>> = Mutex::new(Vec::new());

/// The form a path is compared in: absolute, with its directory resolved
/// through symbolic links when it exists, so two spellings of the same file
/// find the same key. The file itself is not resolved: conversion replaces
/// it.
fn identity(path: &Path) -> PathBuf {
    let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    match (absolute.parent(), absolute.file_name()) {
        (Some(parent), Some(name)) => std::fs::canonicalize(parent)
            .map(|parent| parent.join(name))
            .unwrap_or(absolute),
        _ => absolute,
    }
}

fn keys() -> std::sync::MutexGuard<'static, Vec<(PathBuf, Arc<SymmetricKey>)>> {
    // A panic while holding the lock leaves the list intact (every write is a
    // single push or retain), so a poisoned lock is still usable.
    KEYS.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Key every later open of `database` in this process with `key`.
///
/// Called by the daemon after [`crate::Database::open_daemon_database`] keyed
/// the file, and by a child of the daemon with the key it was handed. A
/// second install for the same file replaces the first.
pub fn install_daemon_database_key(database: &Path, key: SymmetricKey) {
    let identity = identity(database);
    let mut keys = keys();
    keys.retain(|(path, _)| *path != identity);
    keys.push((identity, Arc::new(key)));
}

/// Forget the key of `database` (a test daemon that stops).
pub fn forget_daemon_database_key(database: &Path) {
    let identity = identity(database);
    keys().retain(|(path, _)| *path != identity);
}

/// The key this process holds for `database`, if any.
pub fn daemon_database_key(database: &Path) -> Option<Arc<SymmetricKey>> {
    let identity = identity(database);
    keys()
        .iter()
        .find(|(path, _)| *path == identity)
        .map(|(_, key)| Arc::clone(key))
}

/// Errors of the key handoff.
#[derive(Debug, thiserror::Error)]
pub enum KeyHandoffError {
    /// [`DAEMON_DB_KEY_FD_ENV`] is set but does not name a descriptor.
    #[error("{DAEMON_DB_KEY_FD_ENV} is not a file descriptor number: {0:?}")]
    BadDescriptor(String),
    /// The descriptor could not be read, or holds no key and path.
    #[error("cannot read the daemon key from descriptor {fd}: {reason}")]
    Unreadable {
        /// The descriptor.
        fd: i32,
        /// Why.
        reason: String,
    },
    /// The platform has no descriptor handoff (Windows, for now).
    #[error("the daemon key handoff is not supported on this platform")]
    Unsupported,
}

/// Read the daemon key a parent daemon handed this process, when
/// [`DAEMON_DB_KEY_FD_ENV`] names one, and install it for its database.
/// Removes the variable, so a grandchild does not try to read the closed
/// descriptor. Returns the database the key was installed for, or `None`
/// when no key was handed.
///
/// Call it at process start, before any thread that could open the database.
///
/// # Errors
///
/// [`KeyHandoffError`] when the variable is set but no key can be read; the
/// process then holds no key, and its opens of an encrypted file fail
/// clearly ([`crate::Error::EncryptedWithoutKey`]).
pub fn install_inherited_daemon_database_key() -> Result<Option<PathBuf>, KeyHandoffError> {
    let Some(value) = ah_proc_contain::server_secrets::var_os(DAEMON_DB_KEY_FD_ENV) else {
        return Ok(None);
    };
    // At process start, before other threads exist (the documented
    // precondition), so nothing reads the environment concurrently.
    std::env::remove_var(DAEMON_DB_KEY_FD_ENV);
    let text = value.to_string_lossy().into_owned();
    let fd: i32 = text.trim().parse().map_err(|_| KeyHandoffError::BadDescriptor(text.clone()))?;
    let (key, database) = read_handoff(fd)?;
    install_daemon_database_key(&database, key);
    Ok(Some(database))
}

#[cfg(unix)]
fn read_handoff(fd: i32) -> Result<(SymmetricKey, PathBuf), KeyHandoffError> {
    use std::io::Read as _;
    use std::os::fd::FromRawFd as _;
    use std::os::unix::ffi::OsStringExt as _;
    use zeroize::Zeroize as _;

    if fd < 0 {
        return Err(KeyHandoffError::BadDescriptor(fd.to_string()));
    }
    let unreadable = |reason: String| KeyHandoffError::Unreadable { fd, reason };
    // SAFETY: the descriptor was named by our parent for this purpose and is
    // read and closed here exactly once (the variable is already removed).
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let mut bytes = Vec::with_capacity(32 + 256);
    file.by_ref()
        .take(32 + 4096)
        .read_to_end(&mut bytes)
        .map_err(|error| unreadable(error.to_string()))?;
    drop(file);
    if bytes.len() <= 32 {
        bytes.zeroize();
        return Err(unreadable("it holds no key and database path".into()));
    }
    let mut key = [0u8; 32];
    key.copy_from_slice(&bytes[..32]);
    let database = PathBuf::from(std::ffi::OsString::from_vec(bytes[32..].to_vec()));
    bytes.zeroize();
    let symmetric = SymmetricKey::from_bytes(key);
    key.zeroize();
    Ok((symmetric, database))
}

#[cfg(not(unix))]
fn read_handoff(_fd: i32) -> Result<(SymmetricKey, PathBuf), KeyHandoffError> {
    Err(KeyHandoffError::Unsupported)
}

/// What this process hands a child for `database`: the key followed by the
/// file's identity path, the payload of the handoff pipe the child reads
/// under [`DAEMON_DB_KEY_FD_ENV`]. `None` when this process holds no key for
/// `database` (a plaintext database, or not the daemon).
///
/// The pipe and the descriptor's inheritance are the spawning crate's
/// (`ah_core::daemon_db_key_handoff`), so this crate, which the platform
/// workspace also resolves, needs no `libc`.
pub fn daemon_database_key_handoff_payload(database: &Path) -> Option<zeroize::Zeroizing<Vec<u8>>> {
    #[cfg(unix)]
    use std::os::unix::ffi::OsStrExt as _;

    let key = daemon_database_key(database)?;
    let path = identity(database);
    #[cfg(unix)]
    let path_bytes = path.as_os_str().as_bytes().to_vec();
    #[cfg(not(unix))]
    let path_bytes = path.to_string_lossy().into_owned().into_bytes();
    let mut payload = zeroize::Zeroizing::new(Vec::with_capacity(32 + path_bytes.len()));
    payload.extend_from_slice(key.as_bytes());
    payload.extend_from_slice(&path_bytes);
    Some(payload)
}

// ---------------------------------------------------------------------------
// Loading the key in a process the daemon did not hand it to (decision 3c').
// ---------------------------------------------------------------------------

/// What builds the loader of the daemon key for a database: given the file,
/// the [`crate::ChatHistoryMasterKeyLoader`] the daemon itself would use for
/// it. A program installs one at start ([`install_daemon_database_key_loader`])
/// because the storage policy (`[history] key-storage`) is configuration,
/// which this crate does not read.
pub type DaemonKeyLoaderFactory = fn(&Path) -> crate::ChatHistoryMasterKeyLoader;

static LOADER_FACTORY: std::sync::OnceLock<DaemonKeyLoaderFactory> = std::sync::OnceLock::new();

/// Install the factory of this process's daemon-key loader, once; a second
/// install is ignored. `ah` installs one at start that applies the host's
/// `[history] key-storage` and lets the keystore ask a person at a terminal,
/// exactly as its daemon does.
///
/// A process without a factory still loads the key, with the default storage
/// policy, but only an existing key ([`crate::ChatHistoryMasterKeyLoader::existing_only`]):
/// without the configuration it cannot know where the daemon would keep a new
/// one, so it never creates one, and a database it creates while no key
/// exists yet is created plaintext (the daemon converts it at its next start).
pub fn install_daemon_database_key_loader(factory: DaemonKeyLoaderFactory) {
    let _ = LOADER_FACTORY.set(factory);
}

/// The environment variable that marks a process, and every process it
/// starts, as running in an agent's sandbox
/// ([`ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV`]). Every
/// launcher of a sandboxed workload sets it; a process that sees it never
/// loads the daemon key ([`process_runs_in_agent_sandbox`]).
///
/// It is a courtesy marker, not the protection: the sandbox hides the key's
/// storage (the Linux key file `daemon-db.key` beside `daemon.sqlite`) and
/// its profile does not reach the OS keystore, so a workload that clears the
/// variable still finds no key. The marker spares such a process a futile
/// keystore call (and, on macOS, a Keychain prompt the user would be asked to
/// approve for an agent).
pub use ah_domain_types::agent_harbor_state::AGENT_SANDBOX_ENV;

/// The identity marker the Linux sandbox has always set in its workload
/// (`container=agent-harbor-sandbox`, `sandbox_core`'s setup helper), also
/// read as the sandbox marker: it predates [`AGENT_SANDBOX_ENV`].
const LINUX_SANDBOX_CONTAINER_MARKER: (&str, &str) = ("container", "agent-harbor-sandbox");

/// Whether this process runs in an agent's sandbox: [`AGENT_SANDBOX_ENV`] is
/// set to anything but empty or `0`, or the Linux sandbox's
/// `container=agent-harbor-sandbox` marker is present.
pub fn process_runs_in_agent_sandbox() -> bool {
    runs_in_agent_sandbox_in(|name| std::env::var_os(name))
}

/// [`process_runs_in_agent_sandbox`] for an environment `var`.
pub fn runs_in_agent_sandbox_in(var: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let (container, sandbox) = LINUX_SANDBOX_CONTAINER_MARKER;
    var(AGENT_SANDBOX_ENV).is_some_and(|value| !value.is_empty() && value != "0")
        || var(container).is_some_and(|value| value == sandbox)
}

/// Databases this process named as daemon databases besides its own
/// ([`declare_daemon_database`]).
static DECLARED: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Treat `database` as a daemon database in this process
/// ([`is_daemon_database`]), so an open of it loads that daemon's key when it
/// needs one: the database of another isolated daemon, which the installer
/// reads (item 10 of the opener inventory), or a test's fixture.
pub fn declare_daemon_database(database: &Path) {
    let identity = identity(database);
    let mut declared = DECLARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if !declared.contains(&identity) {
        declared.push(identity);
    }
}

/// Whether `database` is a daemon database: this process's own
/// ([`crate::Database::default_daemon_path`]: `AH_DAEMON_DB_PATH`, else
/// `$AH_HOME/daemon.sqlite`, else the platform's daemon directory with the
/// dev-build worktree suffix), one it declared ([`declare_daemon_database`]),
/// or one it holds a key for. Only a daemon database ever has its key
/// loaded: an encrypted file elsewhere is refused without a keystore call.
///
/// The test is by identity (absolute path, directory resolved through
/// symbolic links), never by file name: a `daemon.sqlite` a test or a tool
/// keeps elsewhere is not the daemon's, and loading a key for it would reach
/// for the user's real keystore entry.
pub fn is_daemon_database(database: &Path) -> bool {
    let identity = identity(database);
    if keys().iter().any(|(path, _)| *path == identity) {
        return true;
    }
    if DECLARED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .contains(&identity)
    {
        return true;
    }
    crate::Database::default_daemon_path().is_ok_and(|own| self::identity(&own) == identity)
}

/// What an opener finds on disk, before it opens anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileState {
    /// Missing or empty: the open creates it.
    Absent,
    /// A plaintext SQLite database.
    Plaintext,
    /// Neither: a SQLCipher file, or not a database at all.
    Encrypted,
}

fn file_state(path: &Path) -> crate::Result<FileState> {
    let length = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(FileState::Absent),
        Err(error) => return Err(crate::Error::Io(error)),
    };
    if length == 0 {
        return Ok(FileState::Absent);
    }
    // Through SQLite's file layer: a plain descriptor closed here would drop
    // this process's locks on a file it has open (`sqlite_file_is_plaintext`).
    if crate::connection::sqlite_file_is_plaintext(path).map_err(crate::Error::Io)? {
        Ok(FileState::Plaintext)
    } else {
        Ok(FileState::Encrypted)
    }
}

/// The outcome of this process's one load per file: the reason it failed.
/// A failed load is not retried by later opens in the same process, so a
/// process that opens the file many times asks the keystore once.
static FAILED_LOADS: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// One load at a time: concurrent opens of the file wait for the first
/// load and then find its key installed (or its failure recorded).
static LOADING: Mutex<()> = Mutex::new(());

/// The key an open of the SQLite file `path` must use, deciding before
/// anything touches the file. Blocking: it may wait (bounded) for the
/// keystore; async openers call [`key_for_open_async`].
///
/// - A key this process holds for the file is used, unless the file is
///   plaintext: an installed or loaded key never converts a plaintext file
///   (only the daemon converts, at its start, with the key passed
///   explicitly).
/// - A plaintext file is opened without a key, and nothing is loaded.
/// - A missing or empty file is created without a key unless keying is on
///   ([`keying_enabled`]); with keying on, the key is loaded (and, through an
///   installed factory, created where the policy keeps it) and the file is
///   created encrypted. A failed load then creates it plaintext, as the
///   daemon does, and logs why.
/// - An encrypted file (or a non-empty file that is not a database) is
///   opened under the daemon key, loaded once if this process does not hold
///   it. The load happens only for a daemon database
///   ([`is_daemon_database`]) in a process outside an agent's sandbox
///   ([`process_runs_in_agent_sandbox`]), and only reads an existing key.
///
/// # Errors
///
/// [`crate::Error::EncryptedWithoutKey`] when the file is encrypted and no
/// key could be had, with the reason; nothing was created or changed.
/// [`crate::Error::Io`] when the file's header cannot be read.
pub fn key_for_open(path: &Path) -> crate::Result<Option<Arc<SymmetricKey>>> {
    let state = file_state(path)?;
    if let Some(key) = daemon_database_key(path) {
        return Ok((state != FileState::Plaintext).then_some(key));
    }
    let creating = match state {
        FileState::Plaintext => return Ok(None),
        FileState::Absent if !keying_enabled() => return Ok(None),
        FileState::Absent => true,
        FileState::Encrypted => false,
    };
    let refused = |reason: String| {
        if creating {
            Ok(None)
        } else {
            Err(crate::Error::EncryptedWithoutKey {
                path: path.to_path_buf(),
                reason,
            })
        }
    };
    if process_runs_in_agent_sandbox() {
        return refused(format!(
            "this process runs in an agent's sandbox ({AGENT_SANDBOX_ENV}), which never holds the \
             daemon key; it reaches the database through the daemon"
        ));
    }
    if !is_daemon_database(path) {
        return refused(
            "it is not this process's daemon database, so its key is not loaded".to_string(),
        );
    }
    match load_once(path, creating) {
        Ok(key) => Ok(Some(key)),
        Err(reason) if creating => {
            tracing::warn!(
                path = %path.display(),
                %reason,
                "the daemon key cannot be loaded; the daemon database is created plaintext, \
                 and the daemon encrypts it at its next start (SDS3)"
            );
            Ok(None)
        }
        Err(reason) => refused(reason),
    }
}

/// [`key_for_open`] for an async opener: the decision runs on the blocking
/// pool, since a load may wait for the keystore.
pub async fn key_for_open_async(path: &Path) -> crate::Result<Option<Arc<SymmetricKey>>> {
    // The common cases decide without a keystore call: hold a key, or the
    // file needs none. Only a load leaves the async context.
    if !needs_a_load(path) {
        return key_for_open(path);
    }
    let owned = path.to_path_buf();
    tokio::task::spawn_blocking(move || key_for_open(&owned))
        .await
        .map_err(|error| crate::Error::generic(format!("the daemon key load stopped: {error}")))?
}

/// [`key_for_open`] for a synchronous caller that may be on an async
/// runtime's worker (the notification store's connect hook): a load there
/// moves the worker's other tasks off it first
/// ([`tokio::task::block_in_place`]) on a multi-threaded runtime.
pub fn key_for_open_blocking(path: &Path) -> crate::Result<Option<Arc<SymmetricKey>>> {
    if !needs_a_load(path) {
        return key_for_open(path);
    }
    match tokio::runtime::Handle::try_current() {
        Ok(handle) if handle.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => {
            tokio::task::block_in_place(|| key_for_open(path))
        }
        _ => key_for_open(path),
    }
}

/// Whether [`key_for_open`] may call the loader for `path`: a conservative
/// cheap pre-check (no key held, no failure recorded, and the file is not
/// plaintext).
fn needs_a_load(path: &Path) -> bool {
    if daemon_database_key(path).is_some() {
        return false;
    }
    let identity = identity(path);
    if FAILED_LOADS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .any(|(failed, _)| *failed == identity)
    {
        return false;
    }
    !matches!(file_state(path), Ok(FileState::Plaintext))
}

/// Load the key of the daemon database `path` once in this process and
/// install it; a failure is remembered and returned by later calls.
/// `creating`: the open creates the file, so an installed factory's loader
/// may create the key where the policy keeps it.
fn load_once(path: &Path, creating: bool) -> Result<Arc<SymmetricKey>, String> {
    thread_local! {
        /// Set while this thread runs a load: the factory reads
        /// configuration, and an open of the daemon database from inside it
        /// must fail rather than wait on [`LOADING`], which this thread holds.
        static LOADING_HERE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            LOADING_HERE.with(|flag| flag.set(false));
        }
    }
    if LOADING_HERE.with(std::cell::Cell::get) {
        return Err("the daemon key is still being loaded by this thread".to_string());
    }
    let identity = identity(path);
    let _loading = LOADING.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    LOADING_HERE.with(|flag| flag.set(true));
    let _reset = Reset;
    if let Some(key) = daemon_database_key(path) {
        return Ok(key);
    }
    if let Some((_, reason)) = FAILED_LOADS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .find(|(failed, _)| *failed == identity)
    {
        return Err(reason.clone());
    }
    let loader = match LOADER_FACTORY.get() {
        Some(factory) if creating => factory(&identity),
        Some(factory) => factory(&identity).existing_only(),
        None => crate::history::migration::daemon_database_key_loader(
            crate::ChatHistoryKeyStorage::default(),
            &identity,
        )
        .existing_only(),
    };
    match loader.load_or_provision() {
        Ok(key) => {
            install_daemon_database_key(&identity, key);
            tracing::info!(path = %identity.display(), "loaded the daemon key (SDS3)");
            daemon_database_key(&identity)
                .ok_or_else(|| "the loaded daemon key was not installed".to_string())
        }
        Err(error) => {
            let reason = error.to_string();
            FAILED_LOADS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((identity, reason.clone()));
            Err(reason)
        }
    }
}

/// `options` for the SQLite file `path`, keyed with the daemon key when the
/// file needs it ([`key_for_open_async`]): for an opener that builds its own
/// `sqlx` SQLite pool or connection rather than going through
/// [`crate::Database::open`] (the agent monitor's queue pool, the
/// notification drain's write probe). Key material goes into the `PRAGMA
/// key` that SQLx sends first on every connection, with statement logging
/// off ([`crate::sqlcipher::daemon_keyed_sqlite_connect_options`]).
///
/// # Errors
///
/// As [`key_for_open`]: [`crate::Error::EncryptedWithoutKey`] for an
/// encrypted file this process has no key for.
pub async fn keyed_sqlite_connect_options(
    path: &Path,
    options: sqlx::sqlite::SqliteConnectOptions,
) -> crate::Result<sqlx::sqlite::SqliteConnectOptions> {
    Ok(apply_key(options, key_for_open_async(path).await?))
}

/// [`keyed_sqlite_connect_options`] for a synchronous caller
/// ([`key_for_open_blocking`]).
///
/// # Errors
///
/// As [`key_for_open`].
pub fn keyed_sqlite_connect_options_blocking(
    path: &Path,
    options: sqlx::sqlite::SqliteConnectOptions,
) -> crate::Result<sqlx::sqlite::SqliteConnectOptions> {
    Ok(apply_key(options, key_for_open_blocking(path)?))
}

/// A connect hook of the shape the notification store takes
/// (`ah_notification_routing::store::install_sqlite_connect_hook`): `options`
/// keyed for `path` when it needs the daemon key. A hook cannot fail, so when
/// no key can be had the options are returned as they are, the reason is
/// logged, and SQLite then refuses the encrypted file ("file is not a
/// database"); nothing is created or changed.
pub fn key_sqlite_connect_options_or_log(
    path: &Path,
    options: sqlx::sqlite::SqliteConnectOptions,
) -> sqlx::sqlite::SqliteConnectOptions {
    match key_for_open_blocking(path) {
        Ok(key) => apply_key(options, key),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "opening without the daemon key");
            options
        }
    }
}

fn apply_key(
    options: sqlx::sqlite::SqliteConnectOptions,
    key: Option<Arc<SymmetricKey>>,
) -> sqlx::sqlite::SqliteConnectOptions {
    match key {
        Some(key) => crate::sqlcipher::daemon_keyed_sqlite_connect_options(options, &key),
        None => options,
    }
}
