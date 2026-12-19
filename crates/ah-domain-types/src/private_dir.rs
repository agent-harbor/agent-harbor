// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Private, per-user directories and files.
//!
//! State that decides what a process of this user runs, signals, connects to
//! or serves (a registry entry naming an upstream socket, a configuration
//! naming a command, a pid file) must not live where another local user can
//! put it. The system temporary directory (`/tmp`) is shared by every user and
//! is world-writable with the sticky bit, so anyone may create a name there
//! first: a directory the victim then writes into, a symbolic link the victim
//! then follows, or a FIFO the victim then blocks on. Every function here
//! refuses those instead of using them.
//!
//! The rules, checked with `lstat(2)` (never following a symbolic link):
//!
//! - **A private directory** is a real directory (not a symbolic link to one),
//!   owned by this process's effective user, with no group or other permission
//!   bits (`0700`). [`check_private_dir`] checks one; [`ensure_private_dir`]
//!   creates one or verifies an existing one, and refuses anything else.
//! - **An owned file** is a regular file (not a symbolic link, FIFO, socket or
//!   device), owned by the effective user and writable by nobody else
//!   ([`open_owned_file`], checked on the opened descriptor, so nothing can be
//!   swapped in between the check and the read).
//! - **A new private file** is created exclusively, mode `0600`, without
//!   following a symbolic link (`O_CREAT|O_EXCL|O_NOFOLLOW`,
//!   [`write_new_private_file`]); [`replace_private_file`] writes one beside
//!   the target and renames it into place.
//!
//! Where state lives: the user's runtime directory (`$XDG_RUNTIME_DIR`, else
//! `/run/user/<euid>`), which the XDG Base Directory Specification requires
//! to be owned by the user and `0700`
//! (<https://specifications.freedesktop.org/basedir-spec/latest/#variables>).
//! A host without one falls back to `<temp>/ah-runtime-<euid>`, created
//! `0700` and refused when someone else made it first
//! ([`private_runtime_base`]): the fallback can be denied (a squatter makes the
//! feature fail), never subverted.
//!
//! On Windows there is no owner or mode to compare: the checks are reduced to
//! "a real directory / regular file, not a link", and the per-user profile
//! directories that hold such state are private by their default ACLs.
//!
//! This module has no dependency on the rest of the crate, so other crates
//! can use it for any per-user state (login surfaces, desktop sessions, the
//! remote-view hosts' state directories).

use std::io;
use std::path::{Path, PathBuf};

/// The environment variable naming the user's runtime directory.
pub const RUNTIME_DIR_ENV: &str = "XDG_RUNTIME_DIR";

/// The prefix of the fallback runtime base under the system temporary
/// directory (`<temp>/ah-runtime-<euid>`), used only when the user has no
/// runtime directory ([`private_runtime_base`]).
pub const FALLBACK_RUNTIME_PREFIX: &str = "ah-runtime-";

/// An error for `path` that is refused for `why`.
fn refused(path: &Path, why: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        format!("{} {why}", path.display()),
    )
}

/// This process's effective user id.
#[cfg(unix)]
pub fn effective_uid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    unsafe { libc::geteuid() }
}

/// Whether `name` is a single, ordinary path component (not empty, `.`,
/// `..`, and without a separator or NUL), so joining it cannot escape the
/// directory it is joined to.
pub fn is_single_component(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name
            .chars()
            .any(|c| c == '/' || c == '\\' || c == '\0' || c == std::path::MAIN_SEPARATOR)
}

fn check_component(name: &str) -> io::Result<()> {
    if is_single_component(name) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{name:?} is not a single path component"),
        ))
    }
}

// ---------------------------------------------------------------------------
// Directories

/// Check that `dir` is a private directory: a real directory (`lstat`, so a
/// symbolic link is refused even when it points at one), owned by this
/// process's effective user, with no group or other permission bits.
///
/// Connecting to a Unix-domain socket needs search permission on every
/// directory above it (<https://man7.org/linux/man-pages/man7/unix.7.html>,
/// "Pathname socket ownership and permissions"), so a socket in such a
/// directory is reachable by this user only.
pub fn check_private_dir(dir: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(dir)?;
    if metadata.file_type().is_symlink() {
        return Err(refused(dir, "is a symbolic link, not a private directory"));
    }
    if !metadata.is_dir() {
        return Err(refused(dir, "is not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != effective_uid() {
            return Err(refused(
                dir,
                &format!(
                    "is owned by uid {}, not by this user (uid {})",
                    metadata.uid(),
                    effective_uid()
                ),
            ));
        }
        if metadata.mode() & 0o077 != 0 {
            return Err(refused(
                dir,
                &format!(
                    "is open to other users (mode {:o}; it must be 0700)",
                    metadata.mode() & 0o7777
                ),
            ));
        }
    }
    Ok(())
}

/// Check that `dir` is a real directory owned by this process's effective
/// user that nobody else can write into (no group or other *write* bit).
///
/// Weaker than [`check_private_dir`]: what it guarantees is integrity (no
/// other user can create, replace or remove a name in it), which is what a
/// reader of entries this user wrote needs; it does not keep the names
/// secret.
pub fn check_owned_dir(dir: &Path) -> io::Result<()> {
    let metadata = std::fs::symlink_metadata(dir)?;
    if metadata.file_type().is_symlink() {
        return Err(refused(dir, "is a symbolic link, not a directory"));
    }
    if !metadata.is_dir() {
        return Err(refused(dir, "is not a directory"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != effective_uid() {
            return Err(refused(
                dir,
                &format!(
                    "is owned by uid {}, not by this user (uid {})",
                    metadata.uid(),
                    effective_uid()
                ),
            ));
        }
        if metadata.mode() & 0o022 != 0 {
            return Err(refused(
                dir,
                &format!(
                    "is writable by other users (mode {:o})",
                    metadata.mode() & 0o7777
                ),
            ));
        }
    }
    Ok(())
}

/// Create `dir` as a private directory (`0700`; its parent must exist), or
/// verify an existing one ([`check_private_dir`]). Anything else at that path
/// (a symbolic link, a file, a directory another user owns, or one of this
/// user's open to others) is refused with an error naming what is wrong; it is
/// never used, changed or removed.
pub fn ensure_private_dir(dir: &Path) -> io::Result<()> {
    create_dir_0700(dir)?;
    check_private_dir(dir)
}

/// [`ensure_private_dir`], except that an existing directory this user owns
/// whose mode lets others **read or search** it, but not write into it (such
/// as `0755`), is closed (`chmod 0700`) instead of refused.
///
/// Closing such a directory loses nothing: no other user could have created,
/// replaced or removed a name in it while it was open, whatever its parent.
/// A directory any other user could **write** into (a group or other write
/// bit) is refused, as by [`ensure_private_dir`]: something may have been
/// planted while it was open. It exists for directories an older version, or
/// a plain `create_dir_all` under the umask, created `0755`.
pub fn ensure_private_dir_tightened(dir: &Path) -> io::Result<()> {
    create_dir_0700(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let metadata = std::fs::symlink_metadata(dir)?;
        if metadata.is_dir()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == effective_uid()
            && metadata.mode() & 0o022 == 0
            && metadata.mode() & 0o077 != 0
        {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    check_private_dir(dir)
}

/// `mkdir(dir, 0700)`, where an existing name is left for the caller to check.
fn create_dir_0700(dir: &Path) -> io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(dir) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// The runtime base

/// The user's runtime directory, when it exists and is private: an absolute
/// `$XDG_RUNTIME_DIR`, else `/run/user/<euid>` (Unix). `None` otherwise, and
/// on a host where the named directory is not this user's own `0700`
/// directory.
pub fn user_runtime_dir() -> Option<PathBuf> {
    let named = std::env::var_os(RUNTIME_DIR_ENV)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    #[cfg(unix)]
    let named = named.or_else(|| {
        let dir = PathBuf::from(format!("/run/user/{}", effective_uid()));
        dir.is_dir().then_some(dir)
    });
    let dir = named?;
    check_private_dir(&dir).ok()?;
    Some(dir)
}

/// The fallback runtime base, `<temp>/ah-runtime-<euid>` (not created).
fn fallback_runtime_base() -> PathBuf {
    #[cfg(unix)]
    let owner = effective_uid().to_string();
    #[cfg(not(unix))]
    let owner = std::env::var("USERNAME").unwrap_or_else(|_| "user".to_string());
    std::env::temp_dir().join(format!("{FALLBACK_RUNTIME_PREFIX}{owner}"))
}

/// Where this user's private runtime state lives ([`user_runtime_dir`], else
/// `<temp>/ah-runtime-<euid>`), without creating anything: the path a reader
/// looks under. A reader must still check what it finds there.
pub fn private_runtime_base_path() -> PathBuf {
    user_runtime_dir().unwrap_or_else(fallback_runtime_base)
}

/// The private runtime base, created if needed: [`user_runtime_dir`], else
/// `<temp>/ah-runtime-<euid>` made with [`ensure_private_dir`], so a name
/// another user created there first is refused, not used.
pub fn private_runtime_base() -> io::Result<PathBuf> {
    if let Some(dir) = user_runtime_dir() {
        return Ok(dir);
    }
    let dir = fallback_runtime_base();
    ensure_private_dir(&dir)?;
    Ok(dir)
}

/// `<private runtime base>/<components…>` (not created): the path a reader
/// looks under. Each component must be a single path component.
pub fn private_runtime_path(components: &[&str]) -> io::Result<PathBuf> {
    let mut dir = private_runtime_base_path();
    for component in components {
        check_component(component)?;
        dir.push(component);
    }
    Ok(dir)
}

/// `<private runtime base>/<components…>`, each directory created or verified
/// private; a directory of this user's an older version left readable (not
/// writable) by others is closed ([`ensure_private_dir_tightened`]).
pub fn private_runtime_subdir(components: &[&str]) -> io::Result<PathBuf> {
    let mut dir = private_runtime_base()?;
    for component in components {
        check_component(component)?;
        dir.push(component);
        ensure_private_dir_tightened(&dir)?;
    }
    Ok(dir)
}

// ---------------------------------------------------------------------------
// Files

/// Create `path` exclusively and write `contents` to it: `O_CREAT|O_EXCL`
/// (an existing name of any kind, a symbolic link included, is an error) and
/// `O_NOFOLLOW`, mode `0600`.
pub fn write_new_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = options.open(path)?;
    let written = file.write_all(contents).and_then(|()| file.sync_all());
    if let Err(error) = written {
        drop(file);
        let _ = std::fs::remove_file(path);
        return Err(error);
    }
    Ok(())
}

/// Replace `path` with a private file holding `contents`: the bytes are
/// written to a new exclusive file beside it ([`write_new_private_file`]) and
/// renamed over it, so a reader sees the old file or the new one, and a
/// symbolic link at `path` is replaced, never followed. The directory should
/// be private ([`check_private_dir`]); this does not check it.
pub fn replace_private_file(path: &Path, contents: &[u8]) -> io::Result<()> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no file name"))?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no parent directory"))?;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or_default();
    let staging = parent.join(format!(".{name}.{}.{nanos}.tmp", std::process::id()));
    write_new_private_file(&staging, contents)?;
    std::fs::rename(&staging, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&staging);
    })
}

/// Open `path` for reading if it is an owned file: a regular file (a
/// symbolic link fails to open, `O_NOFOLLOW`; a FIFO opens without blocking,
/// `O_NONBLOCK`, and is then refused), owned by this process's effective user
/// and writable by nobody else. Checked on the opened descriptor (`fstat`).
pub fn open_owned_file(path: &Path) -> io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(not(unix))]
    {
        let metadata = std::fs::symlink_metadata(path)?;
        if metadata.file_type().is_symlink() {
            return Err(refused(path, "is a symbolic link"));
        }
    }
    let file = options.open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(refused(path, "is not a regular file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.uid() != effective_uid() {
            return Err(refused(
                path,
                &format!("is owned by uid {}, not by this user", metadata.uid()),
            ));
        }
        if metadata.mode() & 0o022 != 0 {
            return Err(refused(
                path,
                &format!(
                    "is writable by other users (mode {:o})",
                    metadata.mode() & 0o7777
                ),
            ));
        }
    }
    Ok(file)
}

/// Read an owned file ([`open_owned_file`]) whole, refusing one longer than
/// `max_len` bytes.
pub fn read_owned_file(path: &Path, max_len: u64) -> io::Result<Vec<u8>> {
    use std::io::Read;
    let file = open_owned_file(path)?;
    let mut contents = Vec::new();
    file.take(max_len.saturating_add(1)).read_to_end(&mut contents)?;
    if contents.len() as u64 > max_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} is longer than {max_len} bytes", path.display()),
        ));
    }
    Ok(contents)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    /// A private directory is created `0700`; an existing one is verified.
    #[test]
    fn a_private_directory_is_created_owner_only_and_reused() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("state");
        ensure_private_dir(&dir).unwrap();
        assert_eq!(mode(&dir), 0o700);
        ensure_private_dir(&dir).expect("an existing private directory is reused");
        check_private_dir(&dir).unwrap();
    }

    /// What another user could plant under a shared parent is refused, never
    /// used: a symbolic link to a directory, a file, a FIFO, and a directory
    /// left open to others (standing in for one another user created: a test
    /// cannot chown, but the open mode is refused by the same check).
    #[test]
    fn a_planted_name_is_refused_not_used() {
        let temp = tempfile::tempdir().unwrap();
        let real = temp.path().join("real");
        std::fs::create_dir(&real).unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o700)).unwrap();

        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let err = ensure_private_dir(&link).expect_err("a symlink");
        assert!(err.to_string().contains("symbolic link"), "{err}");

        let file = temp.path().join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(ensure_private_dir(&file).is_err(), "a file");

        let fifo = temp.path().join("fifo");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        assert!(ensure_private_dir(&fifo).is_err(), "a FIFO");

        let open = temp.path().join("open");
        std::fs::create_dir(&open).unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o777)).unwrap();
        let err = ensure_private_dir(&open).expect_err("an open directory");
        assert!(err.to_string().contains("open to other users"), "{err}");
        assert_eq!(mode(&open), 0o777, "a refused directory is left as it was");
        // A directory others could write into is refused by the tightening
        // variant too; one they could only read (0755) is closed.
        assert!(ensure_private_dir_tightened(&open).is_err());
        assert_eq!(mode(&open), 0o777);
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir_tightened(&open).unwrap();
        assert_eq!(mode(&open), 0o700);
    }

    /// A directory owned by another user is refused. Root owns `/`, so it is
    /// the other user here, unless the test runs as root.
    #[test]
    fn a_directory_of_another_user_is_refused() {
        if effective_uid() == 0 {
            return;
        }
        let err = check_private_dir(Path::new("/")).expect_err("root's directory");
        assert!(err.to_string().contains("not by this user"), "{err}");
        let err = check_owned_dir(Path::new("/")).expect_err("root's directory");
        assert!(err.to_string().contains("not by this user"), "{err}");
    }

    /// A new private file is created `0600` and never over an existing name:
    /// not a file, not a symbolic link (whose target is left untouched).
    #[test]
    fn a_new_private_file_is_exclusive_and_follows_no_link() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("config.json");
        write_new_private_file(&path, b"{}").unwrap();
        assert_eq!(mode(&path), 0o600);
        assert!(write_new_private_file(&path, b"again").is_err());

        let target = temp.path().join("target");
        std::fs::write(&target, b"victim").unwrap();
        let link = temp.path().join("link.json");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(write_new_private_file(&link, b"attacker").is_err());
        assert_eq!(std::fs::read(&target).unwrap(), b"victim");

        replace_private_file(&link, b"replaced").unwrap();
        assert!(!std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read(&link).unwrap(), b"replaced");
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"victim",
            "the link was not followed"
        );
        assert_eq!(mode(&link), 0o600);
    }

    /// An owned file is read; a symbolic link, a FIFO (without blocking) and a
    /// file writable by others are refused.
    #[test]
    fn only_an_owned_regular_file_is_read() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("entry.json");
        write_new_private_file(&path, b"entry").unwrap();
        assert_eq!(read_owned_file(&path, 1024).unwrap(), b"entry");
        assert!(read_owned_file(&path, 2).is_err(), "longer than the bound");

        let link = temp.path().join("link.json");
        std::os::unix::fs::symlink(&path, &link).unwrap();
        assert!(open_owned_file(&link).is_err(), "a symlink");

        let fifo = temp.path().join("fifo.json");
        let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
        let err = open_owned_file(&fifo).expect_err("a FIFO");
        assert!(err.to_string().contains("not a regular file"), "{err}");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o666)).unwrap();
        let err = open_owned_file(&path).expect_err("world-writable");
        assert!(err.to_string().contains("writable by other users"), "{err}");
    }

    /// The runtime path joins single components only.
    #[test]
    fn runtime_paths_take_single_components() {
        assert!(private_runtime_path(&["ah", "login-surfaces"]).is_ok());
        for bad in ["", ".", "..", "a/b"] {
            assert!(private_runtime_path(&["ah", bad]).is_err(), "{bad:?}");
        }
    }
}
