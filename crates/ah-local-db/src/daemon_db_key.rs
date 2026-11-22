// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon key a process holds for `daemon.sqlite` (SDS3 decision 3c,
//! `specs/Encrypted-Chat-History-Database.md` § "Encrypting `daemon.sqlite`
//! (SDS3)").
//!
//! Only the daemon loads the daemon key. Once its own open has keyed the file
//! ([`crate::Database::open_daemon_database`]), it installs the key here for
//! that file, and from then on every open of the same file in the process
//! ([`crate::Database::open`] and its variants, [`crate::open_sqlite_read_only`])
//! is keyed with it. The daemon's many in-process openers (the REST server's
//! stores, the lease store, the hub database, the account-limit import and the
//! rest of the inventory) therefore need no key plumbing of their own, and an
//! opener of another file is unaffected.
//!
//! A process the daemon starts receives the key from it rather than loading
//! it: the daemon writes it into a pipe whose read end the child inherits,
//! and names that descriptor in [`DAEMON_DB_KEY_FD_ENV`]. The child reads it
//! once at start ([`install_inherited_daemon_database_key`]), before it opens
//! anything; the key never appears in an environment, an argument or a file.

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

/// Whether the daemon keys `daemon.sqlite` at start (SDS3 step 4).
///
/// **False in every release build.** Keying is compiled in and tested, but
/// switching it on in production waits for the open items of the opener
/// inventory (`specs/Encrypted-Chat-History-Database.md` § "Encrypting
/// `daemon.sqlite` (SDS3)", "Openers outside the daemon"): until each of
/// those openers reaches the database through the daemon or is handed the
/// key, a keyed file would refuse them. Turning it on is a code change here,
/// never a configuration setting. A debug build reads
/// [`TEST_DAEMON_DB_KEYING_ENV`], so tests switch it on.
pub fn keying_enabled() -> bool {
    keying_enabled_in(cfg!(debug_assertions), |name| std::env::var_os(name))
}

/// [`keying_enabled`] for a `debug_build` (or release) process whose
/// environment is `var`.
pub fn keying_enabled_in(
    debug_build: bool,
    var: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    debug_build && var(TEST_DAEMON_DB_KEYING_ENV).is_some_and(|value| value == "1")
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
