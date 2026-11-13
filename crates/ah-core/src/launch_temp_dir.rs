// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A private temporary directory for one sandboxed launch.
//!
//! The macOS default sandbox gives every launch a temporary directory of its
//! own and points the workload's `TMPDIR`, `TMP` and `TEMP` at it, so the
//! workload's temporary files depend neither on the temporary directory of
//! the process that launched it nor on a Seatbelt grant of that directory
//! (`specs/Sandboxing/Local-Sandboxing-on-macOS.md`, MACSB-AREQ1). The Linux
//! sandbox gets the same from its private `/tmp` mount.
//!
//! The directory is created in this user's own temporary root
//! ([`user_temp_root`]), is a fresh directory with mode `0700` owned by this
//! user and an unpredictable name, and is removed when the launch ends
//! ([`PrivateLaunchTempDir::remove`], or on drop).

use std::io;
use std::path::{Path, PathBuf};

/// The environment variables that name a process's temporary directory,
/// all of which a launch with a private temporary directory points at it:
/// `TMPDIR` (POSIX, Darwin), and `TMP`/`TEMP` (read by tools with Windows
/// heritage, e.g. Python's `tempfile`, Node's `os.tmpdir()` fallbacks).
pub const TEMP_DIR_ENV_VARS: [&str; 3] = ["TMPDIR", "TMP", "TEMP"];

/// The prefix of every private launch directory's name, so a stale one (left
/// by a launcher that was killed) is recognisable.
pub const PRIVATE_LAUNCH_TEMP_DIR_PREFIX: &str = "ah-launch-";

/// This user's temporary root, independent of `TMPDIR`: on macOS the
/// per-user directory `confstr(_CS_DARWIN_USER_TEMP_DIR)` names
/// (`/var/folders/…/T/`), which the system creates for this user alone;
/// elsewhere [`std::env::temp_dir`].
pub fn user_temp_root() -> io::Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        darwin_user_temp_dir()
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(std::env::temp_dir())
    }
}

/// This user's temporary directory as `confstr(_CS_DARWIN_USER_TEMP_DIR)`
/// reports it, which ignores `TMPDIR`.
///
/// <https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/confstr.3.html>
#[cfg(target_os = "macos")]
pub fn darwin_user_temp_dir() -> io::Result<PathBuf> {
    use std::os::unix::ffi::OsStringExt as _;

    let unavailable = || {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "confstr(_CS_DARWIN_USER_TEMP_DIR) gave no directory: {}",
                io::Error::last_os_error()
            ),
        )
    };
    // SAFETY: a null buffer of length 0 only asks for the size the value
    // needs, terminating NUL included.
    let needed = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, std::ptr::null_mut(), 0) };
    if needed <= 1 {
        return Err(unavailable());
    }
    let mut buffer = vec![0_u8; needed];
    // SAFETY: `buffer` is writable for `buffer.len()` bytes.
    let written = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_TEMP_DIR,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
        )
    };
    if written <= 1 || written > buffer.len() {
        return Err(unavailable());
    }
    buffer.truncate(written - 1);
    Ok(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
}

/// One launch's private temporary directory. Removed by
/// [`PrivateLaunchTempDir::remove`], or, best effort, when dropped.
#[derive(Debug)]
pub struct PrivateLaunchTempDir {
    /// The directory, canonical: Seatbelt matches the resolved path
    /// (`/private/var/folders/…`, not `/var/folders/…`), and the workload is
    /// told this same path.
    path: Option<PathBuf>,
}

impl PrivateLaunchTempDir {
    /// Create a private directory for one launch in [`user_temp_root`].
    pub fn create() -> io::Result<Self> {
        Self::create_in(&user_temp_root()?)
    }

    /// Create a private directory for one launch in `root`: a new directory
    /// with an unpredictable name, mode `0700`, owned by this user. `root`
    /// must be an existing directory owned by this user (or by root, like a
    /// sticky shared `/tmp`), so nobody else can replace what is created in
    /// it.
    pub fn create_in(root: &Path) -> io::Result<Self> {
        let root = root.canonicalize()?;
        check_root(&root)?;
        let dir = tempfile::Builder::new()
            .prefix(&format!(
                "{PRIVATE_LAUNCH_TEMP_DIR_PREFIX}{}-",
                std::process::id()
            ))
            .tempdir_in(&root)?
            // Removal is this type's, at the end of the launch; a launcher
            // that `exec`s or `process::exit`s skips every destructor.
            .keep();
        let created = Self { path: Some(dir) };
        created.make_private()?;
        Ok(created)
    }

    /// The directory.
    pub fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("a private launch directory is present until removed")
    }

    /// The `(variable, value)` pairs that point a workload's temporary
    /// directory at this one ([`TEMP_DIR_ENV_VARS`]).
    pub fn env_vars(&self) -> Vec<(&'static str, PathBuf)> {
        TEMP_DIR_ENV_VARS
            .iter()
            .map(|name| (*name, self.path().to_path_buf()))
            .collect()
    }

    /// Remove the directory and everything the workload left in it. Entries
    /// the workload made unwritable (a `chmod 0500` directory) are made
    /// writable first; symbolic links are removed, never followed.
    pub fn remove(mut self) -> io::Result<()> {
        match self.path.take() {
            Some(path) => remove_tree(&path),
            None => Ok(()),
        }
    }

    #[cfg(unix)]
    fn make_private(&self) -> io::Result<()> {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let path = self.path();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        let metadata = std::fs::symlink_metadata(path)?;
        // SAFETY: `geteuid` has no preconditions and cannot fail.
        let euid = unsafe { libc::geteuid() };
        if !metadata.is_dir() || metadata.uid() != euid || metadata.mode() & 0o777 != 0o700 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "the private launch directory {} is not a 0700 directory owned by this user",
                    path.display()
                ),
            ));
        }
        Ok(())
    }

    #[cfg(not(unix))]
    fn make_private(&self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for PrivateLaunchTempDir {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            if let Err(error) = remove_tree(&path) {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "failed to remove a launch's private temporary directory"
                );
            }
        }
    }
}

/// Refuse a root this user does not control: one owned by another account
/// that is not the superuser.
#[cfg(unix)]
fn check_root(root: &Path) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt as _;
    let metadata = std::fs::metadata(root)?;
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    if !metadata.is_dir() || (metadata.uid() != euid && metadata.uid() != 0) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "the temporary root {} is not a directory owned by this user",
                root.display()
            ),
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_root(_root: &Path) -> io::Result<()> {
    Ok(())
}

/// `remove_dir_all`, retried once after making every directory in the tree
/// writable by its owner, for a workload that left a read-only directory.
fn remove_tree(path: &Path) -> io::Result<()> {
    match std::fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(first) => {
            make_tree_writable(path);
            std::fs::remove_dir_all(path).map_err(|_| first)
        }
    }
}

/// Give the owner full access to every directory in the tree at `path`, so
/// that `remove_dir_all` can empty them. The walk goes through directory
/// descriptors opened with `O_NOFOLLOW` and changes each mode relative to its
/// parent's descriptor without following a symbolic link, so a process of the
/// workload that outlived it and swaps a directory for a link while this
/// runs cannot make it change the mode of anything outside the tree.
#[cfg(unix)]
fn make_tree_writable(path: &Path) {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return;
    };
    make_directory_writable_at(libc::AT_FDCWD, &path, 0);
}

/// The deepest directory [`make_tree_writable`] descends to; a workload's
/// temporary tree is far shallower, and the bound keeps a hostile one from
/// exhausting descriptors or the stack.
#[cfg(unix)]
const MAX_WRITABLE_DEPTH: usize = 64;

#[cfg(unix)]
fn make_directory_writable_at(parent: libc::c_int, name: &std::ffi::CStr, depth: usize) {
    if depth > MAX_WRITABLE_DEPTH {
        return;
    }
    // SAFETY: `stat` is written by `fstatat` before it is read; `name` is a
    // NUL-terminated string and `parent` a directory descriptor (or
    // `AT_FDCWD`).
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatat(parent, name.as_ptr(), &mut stat, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return;
    }
    if stat.st_mode & libc::S_IFMT != libc::S_IFDIR {
        return;
    }
    let mode = (stat.st_mode & 0o7777) | 0o700;
    // SAFETY: as above. `AT_SYMLINK_NOFOLLOW` changes a link (were `name`
    // swapped for one since the `fstatat`) rather than its target; where the
    // platform refuses the flag the mode is not changed.
    unsafe {
        libc::fchmodat(parent, name.as_ptr(), mode, libc::AT_SYMLINK_NOFOLLOW);
    }
    // SAFETY: as above; the descriptor is closed by `closedir` below, or
    // here if `fdopendir` fails.
    let fd = unsafe {
        libc::openat(
            parent,
            name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        return;
    }
    // SAFETY: `fd` is an open directory descriptor this function owns.
    let dir = unsafe { libc::fdopendir(fd) };
    if dir.is_null() {
        // SAFETY: `fdopendir` failed, so `fd` is still this function's.
        unsafe { libc::close(fd) };
        return;
    }
    let mut children: Vec<std::ffi::CString> = Vec::new();
    loop {
        // SAFETY: `dir` is an open directory stream; the entry is valid
        // until the next `readdir` and is copied out before it.
        let entry = unsafe { libc::readdir(dir) };
        if entry.is_null() {
            break;
        }
        // SAFETY: `d_name` is NUL-terminated.
        let child = unsafe { std::ffi::CStr::from_ptr((*entry).d_name.as_ptr()) };
        if child.to_bytes() != b"." && child.to_bytes() != b".." {
            children.push(child.to_owned());
        }
    }
    // SAFETY: `dir` is an open directory stream; its descriptor stays valid
    // until `closedir`.
    let dir_fd = unsafe { libc::dirfd(dir) };
    for child in &children {
        make_directory_writable_at(dir_fd, child, depth + 1);
    }
    // SAFETY: closes the stream and its descriptor, once.
    unsafe { libc::closedir(dir) };
}

#[cfg(not(unix))]
fn make_tree_writable(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_launch_gets_a_distinct_private_directory_that_is_removed() {
        let root = tempfile::tempdir().expect("root");
        let first = PrivateLaunchTempDir::create_in(root.path()).expect("first");
        let second = PrivateLaunchTempDir::create_in(root.path()).expect("second");
        assert_ne!(
            first.path(),
            second.path(),
            "every launch has its own directory"
        );
        for dir in [&first, &second] {
            assert!(dir.path().is_dir());
            assert!(
                dir.path()
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(PRIVATE_LAUNCH_TEMP_DIR_PREFIX)),
                "{}",
                dir.path().display()
            );
            assert_eq!(
                dir.path(),
                dir.path().canonicalize().unwrap(),
                "canonical path"
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
            let metadata = std::fs::metadata(first.path()).unwrap();
            assert_eq!(metadata.permissions().mode() & 0o777, 0o700, "owner-only");
            assert_eq!(
                metadata.uid(),
                unsafe { libc::geteuid() },
                "owned by this user"
            );
        }
        std::fs::write(first.path().join("a-file"), "x").unwrap();
        assert!(
            !second.path().join("a-file").exists(),
            "nothing shared between launches"
        );
        let env = first.env_vars();
        assert_eq!(
            env.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            vec!["TMPDIR", "TMP", "TEMP"]
        );
        assert!(env.iter().all(|(_, value)| value == first.path()));

        let (first_path, second_path) = (first.path().to_path_buf(), second.path().to_path_buf());
        first.remove().expect("remove");
        assert!(!first_path.exists(), "removed with the launch");
        drop(second);
        assert!(!second_path.exists(), "removed on drop");
    }

    #[cfg(unix)]
    #[test]
    fn removal_survives_a_read_only_tree_and_does_not_follow_symlinks() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::tempdir().expect("root");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("keep"), "x").unwrap();
        let dir = PrivateLaunchTempDir::create_in(root.path()).expect("dir");
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        std::fs::write(locked.join("inner"), "x").unwrap();
        std::os::unix::fs::symlink(outside.path(), dir.path().join("link")).unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        // A read-only directory outside the tree, linked from inside it: the
        // removal must neither enter it nor make it writable.
        let outside_locked = outside.path().join("locked");
        std::fs::create_dir(&outside_locked).unwrap();
        std::fs::set_permissions(&outside_locked, std::fs::Permissions::from_mode(0o500)).unwrap();
        std::os::unix::fs::symlink(&outside_locked, dir.path().join("locked-link")).unwrap();
        let path = dir.path().to_path_buf();
        dir.remove().expect("remove a tree with a read-only directory");
        assert!(!path.exists());
        assert!(
            outside.path().join("keep").exists(),
            "a symlink's target is untouched"
        );
        let outside_mode = std::fs::metadata(&outside_locked).unwrap().permissions().mode();
        std::fs::set_permissions(&outside_locked, std::fs::Permissions::from_mode(0o700)).unwrap();
        assert_eq!(
            outside_mode & 0o777,
            0o500,
            "a linked directory outside the tree keeps its mode"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_default_root_ignores_tmpdir() {
        let root = user_temp_root().expect("user temp root");
        assert!(root.starts_with("/var/folders") || root.starts_with("/private/var/folders"));
        let dir = PrivateLaunchTempDir::create().expect("create");
        assert!(dir.path().starts_with(root.canonicalize().unwrap()));
    }
}
