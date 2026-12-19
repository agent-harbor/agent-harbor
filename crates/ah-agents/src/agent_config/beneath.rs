// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Files and directories reached from a delivery root without following a
//! symbolic link below it (SEC-899).
//!
//! Every write and every removal agent-config delivery makes starts at a
//! *root* it trusts (the workspace for rule 3, the managed home for rule 2,
//! the session directory's parent for rule 1, the directory holding the
//! repository's git directory for `info/exclude`) and goes down one path
//! component at a time:
//!
//! - each directory is opened relative to the directory above it, refusing a
//!   symbolic link ([`DeliveryError::SymbolicLink`]); a missing one is created
//!   in that directory and then opened the same way, when the caller asks for
//!   missing directories to be created;
//! - a new file is created exclusively in the last directory, and is never a
//!   symbolic link;
//! - an existing file is opened only when it is a regular file, and never
//!   through a symbolic link;
//! - a file or an empty directory is removed by its name in the directory
//!   above it, and a symbolic link found in its place is left where it is
//!   and reported.
//!
//! The root itself is opened as the operating system resolves it (a
//! workspace under macOS's `/tmp`, itself a symbolic link, keeps working).
//! Below it, only real directories are entered.
//!
//! On Unix every step works on directory descriptors (`openat(2)`,
//! `mkdirat(2)`, `unlinkat(2)`, `fstatat(2)` with `O_NOFOLLOW` and
//! `AT_SYMLINK_NOFOLLOW`;
//! <https://pubs.opengroup.org/onlinepubs/9799919799/functions/openat.html>).
//! On other platforms the same checks are made on paths.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Component, Path, PathBuf};

use super::delivery::DeliveryError;

/// The names below `root` that lead to `path`. `path` must lie lexically
/// under `root` with only ordinary components, and must not be `root`
/// itself.
fn names_below<'p>(root: &Path, path: &'p Path) -> Result<Vec<&'p OsStr>, DeliveryError> {
    let not_below = || DeliveryError::Io {
        path: path.to_path_buf(),
        source: std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("the path is not below {}", root.display()),
        ),
    };
    let relative = path.strip_prefix(root).map_err(|_| not_below())?;
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => names.push(name),
            _ => return Err(not_below()),
        }
    }
    if names.is_empty() {
        return Err(not_below());
    }
    Ok(names)
}

/// A directory reached from a root without following a symbolic link below
/// the root.
#[derive(Debug)]
pub struct Dir {
    inner: sys::Dir,
}

impl Dir {
    /// The directory `dir` below `root`. A missing directory on the way is
    /// created when `created` is given, and recorded in it (outermost first);
    /// otherwise a missing one is an error of kind `NotFound`. `dir` may be
    /// `root` itself.
    pub fn open(
        root: &Path,
        dir: &Path,
        mut created: Option<&mut Vec<PathBuf>>,
    ) -> Result<Self, DeliveryError> {
        let mut inner = sys::Dir::open_root(root)?;
        if dir == root {
            return Ok(Self { inner });
        }
        for name in names_below(root, dir)? {
            inner = inner.child(name, created.as_deref_mut())?;
        }
        Ok(Self { inner })
    }

    /// The directory holding `path` (below `root`), and `path`'s name in it.
    pub fn parent_of(
        root: &Path,
        path: &Path,
        created: Option<&mut Vec<PathBuf>>,
    ) -> Result<(Self, OsString), DeliveryError> {
        let names = names_below(root, path)?;
        let name = names[names.len() - 1].to_os_string();
        let parent = path.parent().unwrap_or(root);
        Ok((Self::open(root, parent, created)?, name))
    }

    /// The path this directory was reached by.
    pub fn path(&self) -> &Path {
        self.inner.path()
    }

    /// Create the new directory `name` here; one that exists already (a
    /// symbolic link included) is an error.
    pub fn create_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.create_dir(name)
    }

    /// Create the new file `name` here for writing; one that exists already
    /// (a symbolic link included) is an error.
    pub fn create_file(&self, name: &OsStr) -> Result<File, DeliveryError> {
        self.inner.create_file(name)
    }

    /// Open the regular file `name` here for reading and appending, creating
    /// it when it is missing; `true` with the file when it was created.
    pub fn open_append(&self, name: &OsStr) -> Result<(File, bool), DeliveryError> {
        self.inner.open_append(name)
    }

    /// Open the existing regular file `name` here for reading and writing,
    /// or `None` when it does not exist.
    pub fn open_existing(&self, name: &OsStr) -> Result<Option<File>, DeliveryError> {
        self.inner.open_existing(name)
    }

    /// Remove the file `name` here. A missing file is not an error; a
    /// symbolic link in its place is refused and left.
    pub fn remove_file(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.remove_file(name)
    }

    /// Remove the directory `name` here when it is empty. A missing or
    /// non-empty directory is not an error and stays; a symbolic link in its
    /// place is refused and left.
    pub fn remove_empty_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.remove_empty_dir(name)
    }
}

/// Create the new file `path` below `root`, creating the directories missing
/// on the way and recording each in `created` (outermost first).
pub fn create_file(
    root: &Path,
    path: &Path,
    created: &mut Vec<PathBuf>,
) -> Result<File, DeliveryError> {
    let (dir, name) = Dir::parent_of(root, path, Some(created))?;
    dir.create_file(&name)
}

/// Create the new directory `path` below `root`, whose parent must exist.
pub fn create_dir(root: &Path, path: &Path) -> Result<(), DeliveryError> {
    let (dir, name) = Dir::parent_of(root, path, None)?;
    dir.create_dir(&name)
}

/// Whether `error` is a refusal of a symbolic link.
pub fn is_symbolic_link(error: &DeliveryError) -> bool {
    matches!(error, DeliveryError::SymbolicLink { .. })
}

/// Whether `error` says something on the way does not exist.
pub fn is_not_found(error: &DeliveryError) -> bool {
    matches!(error, DeliveryError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound)
}

fn io_error(path: PathBuf, source: std::io::Error) -> DeliveryError {
    DeliveryError::Io { path, source }
}

fn not_regular(path: PathBuf) -> DeliveryError {
    io_error(
        path,
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a regular file"),
    )
}

#[cfg(unix)]
mod sys {
    //! The descriptor walk.
    use std::ffi::{CString, OsStr};
    use std::fs::File;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};

    use super::{DeliveryError, io_error, not_regular};

    #[derive(Debug)]
    pub struct Dir {
        fd: OwnedFd,
        path: PathBuf,
    }

    fn c_name(name: &OsStr, at: &Path) -> Result<CString, DeliveryError> {
        CString::new(name.as_bytes()).map_err(|_| {
            io_error(
                at.to_path_buf(),
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "a NUL byte in the path"),
            )
        })
    }

    /// Own a descriptor a successful call returned, or take `errno`.
    fn owned(fd: libc::c_int) -> std::io::Result<OwnedFd> {
        if fd < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            // SAFETY: `fd` was just returned by a successful open call and
            // nothing else owns it.
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    fn check(result: libc::c_int) -> std::io::Result<()> {
        if result < 0 {
            Err(std::io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    impl Dir {
        pub fn open_root(root: &Path) -> Result<Self, DeliveryError> {
            let c_root = c_name(root.as_os_str(), root)?;
            // The root is opened as the system resolves it: it is the
            // caller's trusted starting point.
            // SAFETY: `c_root` is a valid NUL-terminated string for the call.
            let fd = owned(unsafe {
                libc::open(
                    c_root.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
                )
            })
            .map_err(|source| io_error(root.to_path_buf(), source))?;
            Ok(Self {
                fd,
                path: root.to_path_buf(),
            })
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        fn openat(&self, name: &CString, flags: libc::c_int) -> std::io::Result<OwnedFd> {
            // SAFETY: `self.fd` is an open directory descriptor and `name` a
            // valid NUL-terminated string; the mode is read only with
            // `O_CREAT`.
            owned(unsafe {
                libc::openat(
                    self.fd.as_raw_fd(),
                    name.as_ptr(),
                    flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                    0o666 as libc::c_uint,
                )
            })
        }

        /// Whether `name` here is a symbolic link (not followed).
        fn is_link(&self, name: &CString) -> bool {
            let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
            // SAFETY: `stat` is a writable buffer of the right type, the
            // descriptor is open and `name` is NUL-terminated.
            let result = unsafe {
                libc::fstatat(
                    self.fd.as_raw_fd(),
                    name.as_ptr(),
                    stat.as_mut_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if result != 0 {
                return false;
            }
            // SAFETY: `fstatat` succeeded, so it filled `stat`.
            let stat = unsafe { stat.assume_init() };
            stat.st_mode & libc::S_IFMT == libc::S_IFLNK
        }

        /// The error for a failed step at `name`: a refusal when a symbolic
        /// link is there, otherwise the system's error.
        fn refusal(&self, name: &CString, os: &OsStr, source: std::io::Error) -> DeliveryError {
            let path = self.path.join(os);
            if self.is_link(name) {
                DeliveryError::SymbolicLink { path }
            } else {
                io_error(path, source)
            }
        }

        pub fn child(
            self,
            name: &OsStr,
            created: Option<&mut Vec<PathBuf>>,
        ) -> Result<Self, DeliveryError> {
            let c = c_name(name, &self.path)?;
            let flags = libc::O_RDONLY | libc::O_DIRECTORY;
            let fd = match self.openat(&c, flags) {
                Ok(fd) => fd,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let Some(created) = created else {
                        return Err(io_error(self.path.join(name), error));
                    };
                    match self.mkdirat(&c) {
                        Ok(()) => created.push(self.path.join(name)),
                        // Already there: open whatever is there,
                        // with the same refusal of a link.
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(self.refusal(&c, name, error)),
                    }
                    self.openat(&c, flags).map_err(|error| self.refusal(&c, name, error))?
                }
                Err(error) => return Err(self.refusal(&c, name, error)),
            };
            Ok(Self {
                fd,
                path: self.path.join(name),
            })
        }

        fn mkdirat(&self, name: &CString) -> std::io::Result<()> {
            // SAFETY: the descriptor is open and `name` is NUL-terminated.
            check(unsafe { libc::mkdirat(self.fd.as_raw_fd(), name.as_ptr(), 0o777) })
        }

        pub fn create_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            self.mkdirat(&c).map_err(|error| self.refusal(&c, name, error))
        }

        pub fn create_file(&self, name: &OsStr) -> Result<File, DeliveryError> {
            let c = c_name(name, &self.path)?;
            self.openat(&c, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
                .map(File::from)
                .map_err(|error| self.refusal(&c, name, error))
        }

        /// `file`, when it is a regular file.
        fn regular(&self, name: &OsStr, file: File) -> Result<File, DeliveryError> {
            let path = self.path.join(name);
            let metadata = file.metadata().map_err(|error| io_error(path.clone(), error))?;
            if metadata.is_file() {
                Ok(file)
            } else {
                Err(not_regular(path))
            }
        }

        pub fn open_append(&self, name: &OsStr) -> Result<(File, bool), DeliveryError> {
            let c = c_name(name, &self.path)?;
            // `O_NONBLOCK`: a FIFO in the file's place must not block the
            // open; it is refused below as not a regular file.
            let flags = libc::O_RDWR | libc::O_APPEND | libc::O_NONBLOCK;
            match self.openat(&c, flags | libc::O_CREAT | libc::O_EXCL) {
                Ok(fd) => Ok((self.regular(name, File::from(fd))?, true)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let fd =
                        self.openat(&c, flags).map_err(|error| self.refusal(&c, name, error))?;
                    Ok((self.regular(name, File::from(fd))?, false))
                }
                Err(error) => Err(self.refusal(&c, name, error)),
            }
        }

        pub fn open_existing(&self, name: &OsStr) -> Result<Option<File>, DeliveryError> {
            let c = c_name(name, &self.path)?;
            match self.openat(&c, libc::O_RDWR | libc::O_NONBLOCK) {
                Ok(fd) => Ok(Some(self.regular(name, File::from(fd))?)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(self.refusal(&c, name, error)),
            }
        }

        fn unlinkat(&self, name: &CString, flags: libc::c_int) -> std::io::Result<()> {
            // SAFETY: the descriptor is open and `name` is NUL-terminated.
            check(unsafe { libc::unlinkat(self.fd.as_raw_fd(), name.as_ptr(), flags) })
        }

        pub fn remove_file(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            // `unlinkat` would remove a link itself without following it;
            // delivery leaves one, because it did not create it.
            if self.is_link(&c) {
                return Err(DeliveryError::SymbolicLink {
                    path: self.path.join(name),
                });
            }
            match self.unlinkat(&c, 0) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(self.refusal(&c, name, error)),
            }
        }

        pub fn remove_empty_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            match self.unlinkat(&c, libc::AT_REMOVEDIR) {
                Ok(()) => Ok(()),
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::ENOENT | libc::ENOTEMPTY | libc::EEXIST)
                    ) =>
                {
                    Ok(())
                }
                Err(error) => Err(self.refusal(&c, name, error)),
            }
        }
    }
}

#[cfg(not(unix))]
mod sys {
    //! The same checks on paths: each component is examined with
    //! `symlink_metadata` before it is entered, and files are created with
    //! `create_new`, which never opens an existing file or link.
    use std::ffi::OsStr;
    use std::fs::{File, OpenOptions};
    use std::path::{Path, PathBuf};

    use super::{DeliveryError, io_error, not_regular};

    #[derive(Debug)]
    pub struct Dir {
        path: PathBuf,
    }

    fn refuse_link(path: &Path) -> Result<(), DeliveryError> {
        match path.symlink_metadata() {
            Ok(metadata) if metadata.file_type().is_symlink() => Err(DeliveryError::SymbolicLink {
                path: path.to_path_buf(),
            }),
            _ => Ok(()),
        }
    }

    impl Dir {
        pub fn open_root(root: &Path) -> Result<Self, DeliveryError> {
            match std::fs::metadata(root) {
                Ok(metadata) if metadata.is_dir() => Ok(Self {
                    path: root.to_path_buf(),
                }),
                Ok(_) => Err(io_error(
                    root.to_path_buf(),
                    std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a directory"),
                )),
                Err(error) => Err(io_error(root.to_path_buf(), error)),
            }
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        pub fn child(
            self,
            name: &OsStr,
            created: Option<&mut Vec<PathBuf>>,
        ) -> Result<Self, DeliveryError> {
            let path = self.path.join(name);
            match path.symlink_metadata() {
                Ok(metadata) if metadata.file_type().is_symlink() => {
                    return Err(DeliveryError::SymbolicLink { path });
                }
                Ok(metadata) if metadata.is_dir() => {}
                Ok(_) => {
                    return Err(io_error(
                        path,
                        std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a directory"),
                    ));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    let Some(created) = created else {
                        return Err(io_error(path, error));
                    };
                    match std::fs::create_dir(&path) {
                        Ok(()) => created.push(path.clone()),
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            refuse_link(&path)?;
                        }
                        Err(error) => return Err(io_error(path, error)),
                    }
                }
                Err(error) => return Err(io_error(path, error)),
            }
            Ok(Self { path })
        }

        pub fn create_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            std::fs::create_dir(&path).map_err(|error| io_error(path, error))
        }

        pub fn create_file(&self, name: &OsStr) -> Result<File, DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
                .map_err(|error| io_error(path, error))
        }

        fn regular(path: PathBuf, file: File) -> Result<File, DeliveryError> {
            let metadata = file.metadata().map_err(|error| io_error(path.clone(), error))?;
            if metadata.is_file() {
                Ok(file)
            } else {
                Err(not_regular(path))
            }
        }

        pub fn open_append(&self, name: &OsStr) -> Result<(File, bool), DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            match OpenOptions::new().read(true).append(true).create_new(true).open(&path) {
                Ok(file) => Ok((Self::regular(path, file)?, true)),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                    let file = OpenOptions::new()
                        .read(true)
                        .append(true)
                        .open(&path)
                        .map_err(|error| io_error(path.clone(), error))?;
                    Ok((Self::regular(path, file)?, false))
                }
                Err(error) => Err(io_error(path, error)),
            }
        }

        pub fn open_existing(&self, name: &OsStr) -> Result<Option<File>, DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            match OpenOptions::new().read(true).write(true).open(&path) {
                Ok(file) => Ok(Some(Self::regular(path, file)?)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(io_error(path, error)),
            }
        }

        pub fn remove_file(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error(path, error)),
            }
        }

        pub fn remove_empty_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            match std::fs::read_dir(&path) {
                Ok(mut entries) if entries.next().is_none() => {
                    std::fs::remove_dir(&path).map_err(|error| io_error(path, error))
                }
                Ok(_) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error(path, error)),
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    //! The walk on a real filesystem in temporary directories; nothing is
    //! mocked.
    use super::*;
    use std::io::{Read as _, Write as _};

    /// SEC-899: a link below the root is never entered, whichever step meets
    /// it; the root itself may be reached through a link.
    #[test]
    fn the_walk_refuses_a_symbolic_link_below_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root.join("real")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::fs::write(outside.join("f"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.join("f"), root.join("real/f")).unwrap();

        let mut created = Vec::new();
        let refused = create_file(&root, &root.join("link/new/f"), &mut created).unwrap_err();
        assert!(is_symbolic_link(&refused), "{refused}");
        assert!(refused.to_string().contains("symbolic link"), "{refused}");
        assert!(created.is_empty());
        assert!(!outside.join("new").exists());

        let refused = create_file(&root, &root.join("real/f"), &mut created).unwrap_err();
        assert!(is_symbolic_link(&refused), "{refused}");
        let (dir, name) = Dir::parent_of(&root, &root.join("real/f"), None).unwrap();
        assert!(is_symbolic_link(&dir.open_append(&name).unwrap_err()));
        assert!(is_symbolic_link(&dir.open_existing(&name).unwrap_err()));
        assert!(is_symbolic_link(&dir.remove_file(&name).unwrap_err()));
        let root_dir = Dir::open(&root, &root, None).unwrap();
        assert!(is_symbolic_link(
            &root_dir.remove_empty_dir(OsStr::new("link")).unwrap_err()
        ));
        assert_eq!(std::fs::read(outside.join("f")).unwrap(), b"outside");
        assert!(root.join("real/f").symlink_metadata().unwrap().file_type().is_symlink());

        // A root reached through a link is the caller's choice.
        let via = tmp.path().join("via");
        std::os::unix::fs::symlink(&root, &via).unwrap();
        let mut file = create_file(&via, &via.join("real/a/b"), &mut created).unwrap();
        file.write_all(b"ok").unwrap();
        assert_eq!(created, vec![via.join("real/a")]);
        assert_eq!(std::fs::read(root.join("real/a/b")).unwrap(), b"ok");
    }

    /// An appended file is created once and read through the same handle;
    /// removal takes only a file or an empty directory.
    #[test]
    fn append_reads_and_removes_through_the_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let mut created = Vec::new();
        let dir = Dir::open(root, &root.join("a/b"), Some(&mut created)).unwrap();
        assert_eq!(created, vec![root.join("a"), root.join("a/b")]);
        let (mut file, made) = dir.open_append(OsStr::new("x")).unwrap();
        assert!(made);
        file.write_all(b"one").unwrap();
        let (mut file, made) = dir.open_append(OsStr::new("x")).unwrap();
        assert!(!made);
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "one");
        file.write_all(b"two").unwrap();
        assert_eq!(std::fs::read(root.join("a/b/x")).unwrap(), b"onetwo");

        let top = Dir::open(root, root, None).unwrap();
        top.remove_empty_dir(OsStr::new("a")).unwrap();
        assert!(root.join("a/b/x").exists(), "a non-empty directory stays");
        dir.remove_file(OsStr::new("x")).unwrap();
        dir.remove_file(OsStr::new("x")).unwrap();
        assert!(dir.open_existing(OsStr::new("x")).unwrap().is_none());
        Dir::open(root, &root.join("a"), None)
            .unwrap()
            .remove_empty_dir(OsStr::new("b"))
            .unwrap();
        assert!(!root.join("a/b").exists());
        let missing = Dir::open(root, &root.join("a/b"), None).unwrap_err();
        assert!(is_not_found(&missing), "{missing}");
        assert!(create_file(root, &root.join("../escape"), &mut created).is_err());
        assert!(create_file(root, root, &mut created).is_err());
    }
}
