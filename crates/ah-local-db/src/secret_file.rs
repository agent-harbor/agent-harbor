// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Owner-only secret files (key files) created atomically.
//!
//! Agent Harbor keeps a few raw keys on disk: the Linux file-backed chat
//! history master key (`chat-history.master.key`) and the sandbox-job
//! capability signing key (`sandbox-capability.key`). Before
//! `specs/Encrypted-Chat-History-Database.md` § Known Defects item 3 was fixed,
//! the history key file was written with the process umask and `chmod 0600`
//! afterwards, with a failed `chmod` ignored. For a moment (or forever, when
//! the `chmod` failed) the key was readable by other users.
//!
//! [`create_secret_file`] closes both gaps:
//!
//! 1. The file is created under a temporary name with `O_CREAT | O_EXCL` and
//!    mode `0600` passed to `open(2)` itself
//!    ([`std::os::unix::fs::OpenOptionsExt::mode`]), so it never exists with
//!    wider permissions. The mode is then set explicitly (the umask can only
//!    remove bits, so this is a no-op unless the umask removed owner bits) and
//!    verified; any failure removes the file and is returned as an error.
//! 2. The content is written and `fsync`ed before the file gets its final name,
//!    so no reader ever observes a partially written key.
//! 3. The final name is created with `link(2)`, which fails when the name
//!    already exists. Two processes provisioning the same key concurrently
//!    therefore cannot overwrite each other: the loser gets
//!    [`SecretFileCreation::AlreadyExists`] and reads the winner's key.
//!
//! On Windows there is no POSIX mode; the file inherits the ACL of its parent
//! directory under the user's profile, and the same link-based no-clobber
//! publication is used.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// The only permission bits a secret file may carry on Unix.
#[cfg(unix)]
pub const SECRET_FILE_MODE: u32 = 0o600;

/// The permission bits of a directory created to hold secret files on Unix.
#[cfg(unix)]
const SECRET_DIR_MODE: u32 = 0o700;

/// What [`create_secret_file`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretFileCreation {
    /// The file was created with the given content.
    Created,
    /// A file already existed at the path and was left untouched. The caller
    /// should read it: another process won the race to create it.
    AlreadyExists,
}

/// Create `path` holding `contents`, readable and writable by the owner only,
/// without ever exposing a partially written or wider-permission file.
///
/// Missing parent directories are created (mode `0700` on Unix). An existing
/// file at `path` is never overwritten; see [`SecretFileCreation::AlreadyExists`].
///
/// # Errors
///
/// Any I/O failure, including a failure to set or verify the owner-only mode.
/// On error no file is left at `path` by this call.
pub fn create_secret_file(path: &Path, contents: &[u8]) -> std::io::Result<SecretFileCreation> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    create_private_dir_all(&parent)?;

    let temp = temp_path_for(path);
    let result = write_private_temp(&temp, contents).and_then(|()| publish_no_clobber(&temp, path));
    // The temporary name is always removed: on success the content lives on
    // under `path` (a second hard link), on failure it must not linger.
    let _ = std::fs::remove_file(&temp);
    let outcome = result?;
    if outcome == SecretFileCreation::Created {
        sync_dir(&parent);
    }
    Ok(outcome)
}

/// Make sure an existing secret file carries owner-only permissions, tightening
/// it when it does not.
///
/// # Errors
///
/// When the permissions cannot be read or set. On Windows this is a no-op.
pub fn ensure_secret_file_private(path: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
        if mode & !SECRET_FILE_MODE != 0 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(SECRET_FILE_MODE))?;
            verify_private_mode(path)?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

fn create_private_dir_all(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(SECRET_DIR_MODE);
    }
    builder.create(dir)
}

/// A unique sibling of `path`, so the final `link(2)` stays on one filesystem.
fn temp_path_for(path: &Path) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let file_name = path.file_name().map_or_else(
        || "secret".to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    let unique = format!(
        ".{file_name}.{}.{nanos}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    path.with_file_name(unique)
}

fn write_private_temp(temp: &Path, contents: &[u8]) -> std::io::Result<()> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(SECRET_FILE_MODE);
    }
    let mut file = options.open(temp)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        // `open(2)` applied the umask to the requested mode. A umask can only
        // remove bits, so this restores owner read/write when an unusual umask
        // removed them, and never widens anything.
        file.set_permissions(std::fs::Permissions::from_mode(SECRET_FILE_MODE))?;
        verify_private_mode(temp)?;
    }
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(())
}

#[cfg(unix)]
fn verify_private_mode(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt as _;
    let mode = std::fs::metadata(path)?.permissions().mode() & 0o777;
    if mode == SECRET_FILE_MODE {
        Ok(())
    } else {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            format!(
                "{} has mode {mode:o} after setting {SECRET_FILE_MODE:o}; the filesystem does not \
                 honour owner-only permissions",
                path.display()
            ),
        ))
    }
}

/// Give the fully written temporary file its final name, refusing to replace
/// an existing file.
fn publish_no_clobber(temp: &Path, path: &Path) -> std::io::Result<SecretFileCreation> {
    match std::fs::hard_link(temp, path) {
        Ok(()) => Ok(SecretFileCreation::Created),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Ok(SecretFileCreation::AlreadyExists)
        }
        Err(link_err) => {
            // Filesystems without hard links (some network and FUSE mounts).
            // `create_new` keeps the no-clobber guarantee; only the
            // write-before-publish guarantee is weaker, and the content is a
            // fixed-size key written in one call.
            publish_by_exclusive_create(temp, path).map_err(|err| {
                std::io::Error::new(
                    err.kind(),
                    format!("{err} (after hard_link failed: {link_err})"),
                )
            })
        }
    }
}

fn publish_by_exclusive_create(temp: &Path, path: &Path) -> std::io::Result<SecretFileCreation> {
    let contents = std::fs::read(temp)?;
    match write_private_temp(path, &contents) {
        Ok(()) => Ok(SecretFileCreation::Created),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            Ok(SecretFileCreation::AlreadyExists)
        }
        Err(err) => {
            let _ = std::fs::remove_file(path);
            Err(err)
        }
    }
}

/// Persist the directory entry of a newly linked file. Best effort: a failure
/// here does not make the key less private, only less durable across a crash.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use ah_process_output::ReliableOutput;

    #[test]
    fn creates_owner_only_file_with_contents_and_no_temp_leftovers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("nested").join("k.key");
        let outcome = create_secret_file(&path, &[7u8; 32]).expect("create");
        assert_eq!(outcome, SecretFileCreation::Created);
        assert_eq!(std::fs::read(&path).expect("read"), vec![7u8; 32]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "key file must be owner-only");
            let dir_mode = std::fs::metadata(path.parent().expect("parent"))
                .expect("meta")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(
                dir_mode, 0o700,
                "a created key directory must be owner-only"
            );
        }
        let leftovers: Vec<_> = std::fs::read_dir(path.parent().expect("parent"))
            .expect("read_dir")
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary files left behind: {leftovers:?}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn mode_is_owner_only_even_under_a_permissive_umask() {
        // The mode must come from `open(2)` plus an explicit `fchmod`, never
        // from the umask. A zero umask is the worst case for a write-then-chmod
        // implementation. `umask` is process-wide and a plain `cargo test`
        // runs every test of the crate in one process, so the body runs in a
        // child copy of the test binary that runs only this test.
        const TEST_PATH: &str =
            "secret_file::tests::mode_is_owner_only_even_under_a_permissive_umask";
        const CHILD_ENV: &str = "AH_LOCAL_DB_PERMISSIVE_UMASK_TEST";
        const DONE_ENV: &str = "AH_LOCAL_DB_PERMISSIVE_UMASK_TEST_DONE";
        if std::env::var(CHILD_ENV).as_deref() == Ok(TEST_PATH) {
            // SAFETY: `umask` has no memory-safety preconditions; this process
            // runs this one test only.
            unsafe { libc::umask(0) };
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("k.key");
            create_secret_file(&path, b"secret").expect("create");
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
            let done = std::env::var_os(DONE_ENV).expect("done marker");
            std::fs::write(done, b"done").expect("write done marker");
            return;
        }
        let marker_dir = tempfile::tempdir().expect("marker dir");
        let done = marker_dir.path().join("done");
        let output = std::process::Command::new(std::env::current_exe().expect("current_exe"))
            .args(["--exact", TEST_PATH, "--nocapture", "--test-threads=1"])
            .env(CHILD_ENV, TEST_PATH)
            .env(DONE_ENV, &done)
            .reliable_output()
            .expect("spawn the permissive-umask child");
        assert!(
            output.status.success() && done.exists(),
            "the permissive-umask child failed (status {:?}, ran to completion: {}):\nstdout:\n{}\nstderr:\n{}",
            output.status,
            done.exists(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }

    #[test]
    fn never_overwrites_an_existing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("k.key");
        std::fs::write(&path, b"winner").expect("seed");
        let outcome = create_secret_file(&path, b"loser").expect("create");
        assert_eq!(outcome, SecretFileCreation::AlreadyExists);
        assert_eq!(std::fs::read(&path).expect("read"), b"winner");
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_tightens_a_world_readable_key_file() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("k.key");
        std::fs::write(&path, b"k").expect("seed");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");
        ensure_secret_file_private(&path).expect("tighten");
        let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
