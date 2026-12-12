// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded, kernel-held advisory locks for the installed-Extension store.
//!
//! Two locks exist, and they are always taken in this order:
//!
//! 1. the **Extension write lock** ([`ExtensionWriteLock`]), one per Extension
//!    name per store root, held by every writer of that name's installed tree
//!    from the moment it reads what is installed until its write is done, so
//!    that no other writer can replace the tree between the continuity check
//!    ([`crate::replacement::continuity_breaks`]) and the write that the check
//!    allowed (SEC-635);
//! 2. the fragment lock of [`crate::install::FileFragmentStore`], held only
//!    inside one fragment compare-and-swap.
//!
//! The fragment lock is never held while an Extension write lock is acquired,
//! and no writer takes two Extension write locks, so the order cannot be
//! violated. Both are `flock`-style locks ([`fs2::FileExt`]): the kernel
//! releases them when the holder's handle closes, including when the process
//! dies, so a crashed writer cannot wedge the store, and acquisition is bounded
//! so a wedged peer produces an error rather than an indefinite hang.

use std::fs::File;
use std::path::Path;
use std::time::{Duration, Instant};

/// The directory, under a store root, that holds the Extension write locks.
/// An Extension name never starts with a dot ([`crate::store`]), so this
/// cannot collide with an installed Extension.
pub(crate) const LOCK_DIR: &str = ".locks";

/// How long a writer waits for an Extension write lock before refusing.
pub(crate) const EXTENSION_LOCK_TIMEOUT: Duration = Duration::from_secs(30);

/// Poll interval while a lock is contended.
pub(crate) const LOCK_POLL: Duration = Duration::from_millis(20);

/// Why a lock was not acquired.
#[derive(Debug)]
pub(crate) enum LockFailure {
    /// Another holder kept the lock for the whole wait.
    Contended,
    /// The lock file could not be opened or locked.
    Io(std::io::Error),
}

/// Open (creating it if needed) `path` and take an exclusive lock on it,
/// polling every [`LOCK_POLL`] until `timeout` has passed.
pub(crate) fn lock_exclusive(path: &Path, timeout: Duration) -> Result<File, LockFailure> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .map_err(LockFailure::Io)?;
    let deadline = Instant::now() + timeout;
    loop {
        match fs2::FileExt::try_lock_exclusive(&file) {
            Ok(()) => return Ok(file),
            Err(error) if error.raw_os_error() == fs2::lock_contended_error().raw_os_error() => {
                if Instant::now() >= deadline {
                    return Err(LockFailure::Contended);
                }
                std::thread::sleep(LOCK_POLL);
            }
            Err(error) => return Err(LockFailure::Io(error)),
        }
    }
}

/// The exclusive right to replace or remove one Extension's installed tree
/// under one store root, held until dropped.
///
/// Every writer of an installed tree in this crate takes it: the install
/// transaction ([`crate::install::install_verified_extension`] and the update
/// that reaches it), `ah extensions install` from a registry or `--from`, `ah
/// extensions add --from` and `remove --purge` ([`crate::manage`]), and the
/// recovery sweep of interrupted installs
/// ([`crate::install::recover_interrupted_installs`]), one journal at a time.
/// Each holds it across its continuity check and its write, so two writers of
/// one name are serialized and neither can slip a tree in between the other's
/// check and its write.
#[derive(Debug)]
pub(crate) struct ExtensionWriteLock {
    file: File,
}

impl ExtensionWriteLock {
    /// Take the write lock of `name` under `store_root`, waiting at most
    /// [`EXTENSION_LOCK_TIMEOUT`].
    ///
    /// `name` must be an Extension name ([`crate::store::is_store_name`]): one
    /// path component, never absolute and never `..`. Anything else is refused
    /// with [`std::io::ErrorKind::InvalidInput`] before any directory or file
    /// is created, so a name from a request can never place a lock file, or
    /// hold a lock, outside `<store_root>/.locks`.
    pub(crate) fn acquire(store_root: &Path, name: &str) -> std::io::Result<Self> {
        if !crate::store::is_store_name(name) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                not_an_extension_name(name),
            ));
        }
        let dir = store_root.join(LOCK_DIR);
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("{name}.lock"));
        match lock_exclusive(&path, EXTENSION_LOCK_TIMEOUT) {
            Ok(file) => Ok(Self { file }),
            Err(LockFailure::Io(error)) => Err(error),
            Err(LockFailure::Contended) => Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                format!(
                    "another writer held the write lock of Extension '{name}' ({}) for {}s",
                    path.display(),
                    EXTENSION_LOCK_TIMEOUT.as_secs()
                ),
            )),
        }
    }
}

/// The refusal of a name that is not an Extension name: the one text every
/// writer reports, so a caller sees the same reason whichever path refused.
pub(crate) fn not_an_extension_name(name: &str) -> String {
    format!(
        "'{name}' is not an Extension name: a name is one path component of printable ASCII, \
         without '.', ':', a path separator or another character Windows reserves"
    )
}

impl Drop for ExtensionWriteLock {
    fn drop(&mut self) {
        // Best effort: closing the handle releases the lock regardless.
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_lock_serializes_writers_of_one_name_only() {
        let root = tempfile::tempdir().expect("tempdir");
        let held = ExtensionWriteLock::acquire(root.path(), "corrections").expect("first lock");
        let path = root.path().join(LOCK_DIR).join("corrections.lock");
        assert!(
            path.is_file(),
            "the lock file lives under the store's lock directory"
        );
        // A second handle on the same name is contended while the first lives.
        let contended = lock_exclusive(&path, Duration::from_millis(60));
        assert!(matches!(contended, Err(LockFailure::Contended)));
        // Another name is independent.
        let other = ExtensionWriteLock::acquire(root.path(), "other").expect("other name");
        drop(other);
        drop(held);
        ExtensionWriteLock::acquire(root.path(), "corrections").expect("released on drop");
    }

    /// A name from a request is refused before anything is created: no lock
    /// directory, and no lock file inside or outside the store (SEC-635).
    #[test]
    fn store_lock_refuses_a_name_that_is_not_an_extension_name() {
        let base = tempfile::tempdir().expect("tempdir");
        let root = base.path().join("store");
        std::fs::create_dir_all(&root).expect("store root");
        let outside = base.path().join("outside");
        std::fs::create_dir_all(&outside).expect("outside");
        let absolute = outside.join("victim");
        let crafted = [
            absolute.to_str().expect("utf-8 path").to_string(),
            "../escaped".to_string(),
            "../../escaped-further".to_string(),
            "a/b".to_string(),
            "with.dot".to_string(),
            String::new(),
        ];
        for name in &crafted {
            let error = ExtensionWriteLock::acquire(&root, name)
                .expect_err("a name that is not an Extension name has no lock");
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::InvalidInput,
                "{name}: {error}"
            );
            assert!(
                error.to_string().contains("is not an Extension name"),
                "{error}"
            );
        }
        assert!(
            !root.join(LOCK_DIR).exists(),
            "no lock directory was created"
        );
        assert!(!outside.join("victim.lock").exists());
        assert!(!root.join("escaped.lock").exists());
        assert!(!base.path().join("escaped-further.lock").exists());
        assert_eq!(std::fs::read_dir(&outside).expect("outside").count(), 0);
    }
}
