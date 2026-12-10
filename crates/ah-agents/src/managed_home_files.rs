// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Files a launcher writes into an **Agent Harbor-managed home** — the
//! agent's own configuration it rewrites at every launch (Qwen Code's
//! `~/.qwen/settings.json`), the login it projects there from the operator's
//! home, the turn-boundary hooks it installs — written so that nothing the
//! agent left in that home can carry the write anywhere else.
//!
//! A managed home (`$AH_HOME/agents/<agent>`) is shared by the agent's
//! sessions and writable by the agent itself, while the launcher runs outside
//! the agent's sandbox with the operator's rights. A symbolic link an earlier
//! session planted at `~/.qwen`, or at the file itself, made the launcher
//! rewrite — or create — whatever the link names: the operator's real
//! `~/.qwen/settings.json`, a shell profile, a credential store. So every
//! write here:
//!
//! - accepts only a plain relative path below the home (no `..`, no root);
//! - walks it one component at a time from the home, opening each directory
//!   with `O_DIRECTORY | O_NOFOLLOW` relative to the one before (`openat`),
//!   so a link — or a file — anywhere on the way is refused, and a link
//!   swapped in after a component was opened cannot redirect the walk;
//! - opens the existing file with `O_NOFOLLOW` and refuses anything but a
//!   regular file;
//! - writes the new contents to a temporary file beside it
//!   (`O_CREAT | O_EXCL | O_NOFOLLOW`) and renames that over the old name
//!   (`renameat`), which replaces a directory entry and never writes through
//!   one.
//!
//! A marker only the modification time of which matters ([`touch`]) is
//! opened after the same walk with `O_CREAT | O_NOFOLLOW` and no `O_TRUNC`,
//! so a link at its name, even one naming nothing yet, is refused rather
//! than followed (and its target created).
//!
//! The home itself is the launcher's own choice and may be reached through a
//! link (macOS's temporary directories are), so only what lies below it is
//! checked — the rule `crate::agent_config::keyed_files::unsafe_location`
//! states for Shared Agent Configuration's delivery.
//!
//! These helpers are for a managed home only. A host-home launch
//! (`AgentLaunchConfig::uses_isolated_home` false) runs in the operator's own
//! home, whose files a launcher must not rewrite at all; that is the caller's
//! decision, made before it gets here.
//!
//! Without `openat` (Windows) the same rules are checked with
//! `unsafe_location` before and after the directories are created, which
//! refuses a link present at launch, and the write still goes through a
//! temporary file renamed into place.

use std::io;
use std::path::{Component, Path, PathBuf};

use crate::traits::AgentError;

/// A write into a managed home that was refused or failed.
#[derive(Debug, thiserror::Error)]
pub enum HomeFileError {
    /// The location is not a plain path inside the home, or something on
    /// the way (or the file itself) is a symbolic link or of the wrong kind.
    /// Nothing was written.
    #[error("refusing to write {path} in the managed home {home}: {reason}")]
    Refused {
        /// The managed home.
        home: PathBuf,
        /// The file (or directory) that was to be written.
        path: PathBuf,
        /// What is wrong, naming the offending path.
        reason: String,
    },
    /// The new contents could not be made from the current ones (for
    /// example, a settings file that does not parse). Nothing was written.
    #[error("cannot update {path}: {problem}")]
    Contents {
        /// The file.
        path: PathBuf,
        /// What the caller's update reported.
        problem: String,
    },
    /// An I/O error.
    #[error("cannot write {path}: {source}")]
    Io {
        /// The path the failing operation used.
        path: PathBuf,
        /// The error.
        #[source]
        source: io::Error,
    },
}

impl From<HomeFileError> for AgentError {
    fn from(error: HomeFileError) -> Self {
        AgentError::ConfigCreationFailed(error.to_string())
    }
}

/// Create the directory `relative` inside the managed home `home`, and each
/// missing directory on the way (mode `0700`). A symbolic link or a
/// non-directory anywhere below `home` is refused.
pub fn create_dir(home: &Path, relative: &Path) -> Result<(), HomeFileError> {
    let target = Target::new(home, relative)?;
    sys::create_dir(&target)
}

/// Replace — or create — the file `relative` inside the managed home `home`
/// with what `contents` makes of its current bytes (`None`: there is no
/// file). Missing directories are created (mode `0700`); the new file keeps
/// the old one's permission bits, or gets `0600`. A symbolic link anywhere
/// below `home`, a non-directory on the way, or a file that is not a regular
/// file is refused, and then nothing is written. An `Err` from `contents`
/// leaves the file as it was ([`HomeFileError::Contents`]).
pub fn update(
    home: &Path,
    relative: &Path,
    contents: impl FnOnce(Option<&[u8]>) -> Result<Vec<u8>, String>,
) -> Result<(), HomeFileError> {
    let target = Target::new(home, relative)?;
    sys::update(&target, None, contents)
}

/// [`update`] that replaces the file with `contents` whatever it held.
pub fn write(home: &Path, relative: &Path, contents: &[u8]) -> Result<(), HomeFileError> {
    update(home, relative, |_| Ok(contents.to_vec()))
}

/// [`write`] that gives the file the permission bits `mode` (`0o700` for a
/// hook script the agent executes) whatever it had. On platforms without
/// Unix permission bits `mode` is ignored.
pub fn write_with_mode(
    home: &Path,
    relative: &Path,
    contents: &[u8],
    mode: u32,
) -> Result<(), HomeFileError> {
    let target = Target::new(home, relative)?;
    sys::update(&target, Some(mode), |_| Ok(contents.to_vec()))
}

/// Create the file `relative` inside the managed home `home` with
/// `contents` unless a regular file is already there: `Ok(true)` when it was
/// created, `Ok(false)` when one existed (and was left as it is). Missing
/// directories are created (mode `0700`) and the file gets `0600`. It is
/// created exclusively, so a symbolic link at its name is refused rather than
/// followed, as is one anywhere on the way.
pub fn write_if_absent(
    home: &Path,
    relative: &Path,
    contents: &[u8],
) -> Result<bool, HomeFileError> {
    let target = Target::new(home, relative)?;
    sys::write_if_absent(&target, contents)
}

/// Make the file `relative` inside the managed home `home` exist with its
/// modification time set to now: a marker whose age is what it says (agy's
/// keyring-unavailable marker). A missing file is created empty (mode
/// `0600`) and an existing regular file keeps its bytes; missing directories
/// are created (mode `0700`). A symbolic link anywhere below `home` (at the
/// file too, even one that names nothing yet), a non-directory on the way, or
/// something at `relative` that is not a regular file is refused, and then
/// nothing is created or touched.
pub fn touch(home: &Path, relative: &Path) -> Result<(), HomeFileError> {
    let target = Target::new(home, relative)?;
    sys::touch(&target)
}

/// A checked location: `home`, and the plain components of the path below it.
struct Target<'a> {
    home: &'a Path,
    /// The components below the home, walked one by one (`openat`); the
    /// check-then-write fallback uses `path` instead.
    #[cfg_attr(not(unix), allow(dead_code))]
    names: Vec<&'a std::ffi::OsStr>,
    path: PathBuf,
}

impl<'a> Target<'a> {
    fn new(home: &'a Path, relative: &'a Path) -> Result<Self, HomeFileError> {
        let path = home.join(relative);
        let mut names = Vec::new();
        for component in relative.components() {
            match component {
                Component::Normal(name) => names.push(name),
                _ => {
                    return Err(HomeFileError::Refused {
                        home: home.to_path_buf(),
                        reason: format!(
                            "{} is not a plain path inside the home",
                            relative.display()
                        ),
                        path,
                    });
                }
            }
        }
        if names.is_empty() {
            return Err(HomeFileError::Refused {
                home: home.to_path_buf(),
                reason: "the home itself is not a file inside it".to_string(),
                path,
            });
        }
        Ok(Self { home, names, path })
    }

    /// The path of the first `count` components below the home.
    #[cfg_attr(not(unix), allow(dead_code))]
    fn prefix(&self, count: usize) -> PathBuf {
        let mut path = self.home.to_path_buf();
        path.extend(&self.names[..count]);
        path
    }

    fn refused(&self, at: &Path, what: &str) -> HomeFileError {
        HomeFileError::Refused {
            home: self.home.to_path_buf(),
            path: self.path.clone(),
            reason: format!("{} {what}", at.display()),
        }
    }

    fn io(&self, at: &Path, source: io::Error) -> HomeFileError {
        HomeFileError::Io {
            path: at.to_path_buf(),
            source,
        }
    }

    fn contents_failed(&self, problem: String) -> HomeFileError {
        HomeFileError::Contents {
            path: self.path.clone(),
            problem,
        }
    }
}

/// What a no-follow step found instead of what it needed.
const A_LINK: &str = "is a symbolic link";

#[cfg(unix)]
mod sys {
    //! The `openat` walk.

    use super::{A_LINK, HomeFileError, Target};
    use std::ffi::{CString, OsStr};
    use std::fs::File;
    use std::io::{self, Read as _, Write as _};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;

    /// Why a step stopped.
    enum Stop {
        /// Not what the walk needs there: the reason's predicate
        /// ("is a symbolic link", "is not a directory").
        Wrong(&'static str),
        Io(io::Error),
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "a path component holds a NUL byte",
            )
        })
    }

    /// `openat(dir, name, flags)` as an owned descriptor.
    fn open_at(dir: &OwnedFd, name: &CString, flags: libc::c_int) -> io::Result<OwnedFd> {
        // SAFETY: `dir` is an open descriptor and `name` a NUL-terminated
        // string; the mode argument is only read with `O_CREAT`, which no
        // caller of this function passes.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a new descriptor that nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Whether `name` in `dir` is a symbolic link itself (not followed).
    fn is_link(dir: &OwnedFd, name: &CString) -> bool {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: valid descriptor, NUL-terminated name, a `stat` buffer.
        let rc = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        // SAFETY: `fstatat` filled the buffer when it returned 0.
        rc == 0 && (unsafe { stat.assume_init() }.st_mode & libc::S_IFMT) == libc::S_IFLNK
    }

    /// The managed home, created when absent. It is the launcher's own
    /// choice, so it is opened following links.
    fn open_home(target: &Target<'_>) -> Result<OwnedFd, HomeFileError> {
        use std::os::unix::fs::OpenOptionsExt as _;
        let open = || {
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY | libc::O_CLOEXEC)
                .open(target.home)
                .map(OwnedFd::from)
        };
        match open() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                std::fs::create_dir_all(target.home)
                    .and_then(|()| open())
                    .map_err(|source| target.io(target.home, source))
            }
            opened => opened.map_err(|source| target.io(target.home, source)),
        }
    }

    /// The directory `name` in `dir`, created (`0700`) when absent, opened
    /// without following a link.
    fn open_or_create_dir(dir: &OwnedFd, name: &OsStr) -> Result<OwnedFd, Stop> {
        let name = c_name(name).map_err(Stop::Io)?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut created = false;
        loop {
            match open_at(dir, &name, flags) {
                Ok(fd) => return Ok(fd),
                Err(error) if error.raw_os_error() == Some(libc::ENOENT) && !created => {
                    // SAFETY: valid descriptor and NUL-terminated name.
                    if unsafe { libc::mkdirat(dir.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                        let error = io::Error::last_os_error();
                        // EEXIST: something appeared there meanwhile (a
                        // concurrent launch's directory, or a link); the
                        // no-follow open decides which.
                        if error.raw_os_error() != Some(libc::EEXIST) {
                            return Err(Stop::Io(error));
                        }
                    }
                    created = true;
                }
                // `O_NOFOLLOW` on a link: ELOOP (EMLINK on FreeBSD); with
                // `O_DIRECTORY` Linux reports a link, like a file, as ENOTDIR.
                Err(error)
                    if matches!(
                        error.raw_os_error(),
                        Some(libc::ELOOP | libc::EMLINK | libc::ENOTDIR)
                    ) =>
                {
                    return Err(Stop::Wrong(if is_link(dir, &name) {
                        A_LINK
                    } else {
                        "is not a directory"
                    }));
                }
                Err(error) => return Err(Stop::Io(error)),
            }
        }
    }

    /// Walk `target`'s first `count` components from the home, creating the
    /// missing directories.
    fn walk(target: &Target<'_>, count: usize) -> Result<OwnedFd, HomeFileError> {
        let mut dir = open_home(target)?;
        for index in 0..count {
            dir = open_or_create_dir(&dir, target.names[index]).map_err(|stop| {
                let at = target.prefix(index + 1);
                match stop {
                    Stop::Wrong(what) => target.refused(&at, what),
                    Stop::Io(source) => target.io(&at, source),
                }
            })?;
        }
        Ok(dir)
    }

    /// The bytes and permission bits of the regular file `name` in `dir`,
    /// opened without following a link; `None` when there is none.
    fn read_regular(dir: &OwnedFd, name: &CString) -> Result<Option<(Vec<u8>, u32)>, Stop> {
        // O_NONBLOCK: a FIFO planted there must not hang the launch; it is
        // refused below as soon as it is open.
        let flags =
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK | libc::O_NOCTTY;
        let file = match open_at(dir, name, flags) {
            Ok(fd) => File::from(fd),
            Err(error) if error.raw_os_error() == Some(libc::ENOENT) => return Ok(None),
            Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::EMLINK)) => {
                return Err(Stop::Wrong(A_LINK));
            }
            Err(error) => return Err(Stop::Io(error)),
        };
        let metadata = file.metadata().map_err(Stop::Io)?;
        if !metadata.file_type().is_file() {
            return Err(Stop::Wrong("is not a regular file"));
        }
        let mut bytes = Vec::new();
        (&file).read_to_end(&mut bytes).map_err(Stop::Io)?;
        Ok(Some((bytes, metadata.permissions().mode() & 0o777)))
    }

    /// Write `contents` to a new file beside `name` in `dir` and rename it
    /// over `name`.
    fn replace(dir: &OwnedFd, name: &OsStr, contents: &[u8], mode: u32) -> io::Result<()> {
        let target = c_name(name)?;
        for _ in 0..8 {
            let temp = c_name(OsStr::new(&format!(
                ".{}.{}.ah-tmp",
                name.to_string_lossy(),
                uuid::Uuid::new_v4().simple()
            )))?;
            // SAFETY: valid descriptor and NUL-terminated name; `O_CREAT`
            // reads the mode argument, passed as the promoted `c_uint`.
            let fd = unsafe {
                libc::openat(
                    dir.as_raw_fd(),
                    temp.as_ptr(),
                    libc::O_WRONLY
                        | libc::O_CREAT
                        | libc::O_EXCL
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC,
                    0o600 as libc::c_uint,
                )
            };
            if fd < 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(libc::EEXIST) {
                    continue;
                }
                return Err(error);
            }
            // SAFETY: `openat` returned a new descriptor that nothing else owns.
            let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
            let written = file
                .set_permissions(std::fs::Permissions::from_mode(mode))
                .and_then(|()| file.write_all(contents))
                .and_then(|()| file.sync_all());
            drop(file);
            let renamed = written.and_then(|()| {
                // SAFETY: valid descriptor and NUL-terminated names.
                let rc = unsafe {
                    libc::renameat(
                        dir.as_raw_fd(),
                        temp.as_ptr(),
                        dir.as_raw_fd(),
                        target.as_ptr(),
                    )
                };
                if rc == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
            if renamed.is_err() {
                // SAFETY: valid descriptor and NUL-terminated name.
                unsafe { libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0) };
            }
            return renamed;
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "no free temporary file name beside it",
        ))
    }

    pub(super) fn create_dir(target: &Target<'_>) -> Result<(), HomeFileError> {
        walk(target, target.names.len()).map(drop)
    }

    pub(super) fn write_if_absent(
        target: &Target<'_>,
        contents: &[u8],
    ) -> Result<bool, HomeFileError> {
        let (file_name, parents) = target.names.split_last().expect("Target has a component");
        let dir = walk(target, parents.len())?;
        let name = c_name(file_name).map_err(|source| target.io(&target.path, source))?;
        // SAFETY: valid descriptor and NUL-terminated name; `O_CREAT` reads
        // the mode argument, passed as the promoted `c_uint`.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::EEXIST) {
                return Err(target.io(&target.path, error));
            }
            // Something is there: a regular file is kept; anything else
            // (a link above all) is refused.
            return match read_regular(&dir, &name) {
                Ok(Some(_)) => Ok(false),
                Ok(None) => Err(target.io(
                    &target.path,
                    io::Error::new(io::ErrorKind::NotFound, "it vanished while it was created"),
                )),
                Err(Stop::Wrong(what)) => Err(target.refused(&target.path, what)),
                Err(Stop::Io(source)) => Err(target.io(&target.path, source)),
            };
        }
        // SAFETY: `openat` returned a new descriptor that nothing else owns.
        let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        if let Err(source) = file.write_all(contents).and_then(|()| file.sync_all()) {
            drop(file);
            // The file is the one this call created: a half-written one must
            // not be kept as if it were complete.
            // SAFETY: valid descriptor and NUL-terminated name.
            unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), 0) };
            return Err(target.io(&target.path, source));
        }
        Ok(true)
    }

    pub(super) fn touch(target: &Target<'_>) -> Result<(), HomeFileError> {
        let (file_name, parents) = target.names.split_last().expect("Target has a component");
        let dir = walk(target, parents.len())?;
        let name = c_name(file_name).map_err(|source| target.io(&target.path, source))?;
        // No `O_TRUNC`: an existing file keeps its bytes. `O_NOFOLLOW`
        // refuses a link at the name, a dangling one too, whose target
        // `O_CREAT` would otherwise create. `O_NONBLOCK`: a FIFO planted
        // there must not hang the launch (without a reader it is ENXIO).
        // SAFETY: valid descriptor and NUL-terminated name; `O_CREAT` reads
        // the mode argument, passed as the promoted `c_uint`.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                libc::O_WRONLY
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK
                    | libc::O_NOCTTY
                    | libc::O_CLOEXEC,
                0o600 as libc::c_uint,
            )
        };
        if fd < 0 {
            let error = io::Error::last_os_error();
            return Err(match error.raw_os_error() {
                // `O_NOFOLLOW` on a link: ELOOP (EMLINK on FreeBSD).
                Some(libc::ELOOP | libc::EMLINK) => target.refused(&target.path, A_LINK),
                Some(libc::EISDIR | libc::ENXIO) => {
                    target.refused(&target.path, "is not a regular file")
                }
                _ => target.io(&target.path, error),
            });
        }
        // SAFETY: `openat` returned a new descriptor that nothing else owns.
        let file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
        let metadata = file.metadata().map_err(|source| target.io(&target.path, source))?;
        if !metadata.file_type().is_file() {
            return Err(target.refused(&target.path, "is not a regular file"));
        }
        file.set_modified(std::time::SystemTime::now())
            .map_err(|source| target.io(&target.path, source))
    }

    pub(super) fn update(
        target: &Target<'_>,
        mode: Option<u32>,
        contents: impl FnOnce(Option<&[u8]>) -> Result<Vec<u8>, String>,
    ) -> Result<(), HomeFileError> {
        let (file_name, parents) = target.names.split_last().expect("Target has a component");
        let dir = walk(target, parents.len())?;
        let name = c_name(file_name).map_err(|source| target.io(&target.path, source))?;
        let current = read_regular(&dir, &name).map_err(|stop| match stop {
            Stop::Wrong(what) => target.refused(&target.path, what),
            Stop::Io(source) => target.io(&target.path, source),
        })?;
        let mode = mode.unwrap_or_else(|| current.as_ref().map_or(0o600, |(_, mode)| *mode));
        let new = contents(current.as_ref().map(|(bytes, _)| bytes.as_slice()))
            .map_err(|problem| target.contents_failed(problem))?;
        replace(&dir, file_name, &new, mode).map_err(|source| target.io(&target.path, source))
    }
}

#[cfg(not(unix))]
mod sys {
    //! Check, then write through a temporary file renamed into place.

    use super::{A_LINK, HomeFileError, Target};
    use std::io::{self, Write as _};

    fn check(target: &Target<'_>) -> Result<(), HomeFileError> {
        match crate::agent_config::keyed_files::unsafe_location(target.home, &target.path) {
            None => Ok(()),
            Some(at) => Err(target.refused(&at, A_LINK)),
        }
    }

    pub(super) fn create_dir(target: &Target<'_>) -> Result<(), HomeFileError> {
        check(target)?;
        std::fs::create_dir_all(&target.path).map_err(|source| target.io(&target.path, source))?;
        check(target)
    }

    pub(super) fn write_if_absent(
        target: &Target<'_>,
        contents: &[u8],
    ) -> Result<bool, HomeFileError> {
        check(target)?;
        let parent = target.path.parent().expect("a file below the home has a parent");
        std::fs::create_dir_all(parent).map_err(|source| target.io(parent, source))?;
        check(target)?;
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&target.path) {
            Ok(mut file) => {
                file.write_all(contents)
                    .and_then(|()| file.sync_all())
                    .map_err(|source| target.io(&target.path, source))?;
                Ok(true)
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                match std::fs::symlink_metadata(&target.path) {
                    Ok(metadata) if metadata.is_file() => Ok(false),
                    Ok(_) => Err(target.refused(&target.path, "is not a regular file")),
                    Err(source) => Err(target.io(&target.path, source)),
                }
            }
            Err(source) => Err(target.io(&target.path, source)),
        }
    }

    pub(super) fn touch(target: &Target<'_>) -> Result<(), HomeFileError> {
        check(target)?;
        let parent = target.path.parent().expect("a file below the home has a parent");
        std::fs::create_dir_all(parent).map_err(|source| target.io(parent, source))?;
        check(target)?;
        match std::fs::symlink_metadata(&target.path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(target.refused(&target.path, "is not a regular file"));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(source) => return Err(target.io(&target.path, source)),
        }
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&target.path)
            .and_then(|file| file.set_modified(std::time::SystemTime::now()))
            .map_err(|source| target.io(&target.path, source))
    }

    pub(super) fn update(
        target: &Target<'_>,
        _mode: Option<u32>,
        contents: impl FnOnce(Option<&[u8]>) -> Result<Vec<u8>, String>,
    ) -> Result<(), HomeFileError> {
        check(target)?;
        let parent = target.path.parent().expect("a file below the home has a parent");
        std::fs::create_dir_all(parent).map_err(|source| target.io(parent, source))?;
        check(target)?;
        let current = match std::fs::symlink_metadata(&target.path) {
            Ok(metadata) if !metadata.is_file() => {
                return Err(target.refused(&target.path, "is not a regular file"));
            }
            Ok(_) => Some(
                std::fs::read(&target.path).map_err(|source| target.io(&target.path, source))?,
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(source) => return Err(target.io(&target.path, source)),
        };
        let new =
            contents(current.as_deref()).map_err(|problem| target.contents_failed(problem))?;
        let mut temp =
            tempfile::NamedTempFile::new_in(parent).map_err(|source| target.io(parent, source))?;
        temp.write_all(&new)
            .and_then(|()| temp.as_file().sync_all())
            .map_err(|source| target.io(&target.path, source))?;
        temp.persist(&target.path)
            .map(drop)
            .map_err(|error| target.io(&target.path, error.error))
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    const OUTSIDE: &str = "outside, the operator's own\n";

    fn fixture() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("home");
        let outside = root.path().join("outside");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("settings.json"), OUTSIDE).unwrap();
        (root, home, outside)
    }

    fn refusal(result: Result<(), HomeFileError>) -> String {
        match result {
            Err(error @ HomeFileError::Refused { .. }) => error.to_string(),
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// An ordinary write creates the directories (0700) and the file (0600),
    /// and an update sees the bytes and keeps the file's permission bits.
    #[test]
    fn writes_create_private_directories_and_files_and_updates_keep_the_mode() {
        let (_root, home, _) = fixture();
        write(&home, Path::new(".agent/sub/settings.json"), b"one").unwrap();
        let file = home.join(".agent/sub/settings.json");
        assert_eq!(std::fs::read(&file).unwrap(), b"one");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&home.join(".agent")), 0o700);
        assert_eq!(mode(&file), 0o600);

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o640)).unwrap();
        update(&home, Path::new(".agent/sub/settings.json"), |current| {
            assert_eq!(current, Some(&b"one"[..]));
            Ok(b"two".to_vec())
        })
        .unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"two");
        assert_eq!(mode(&file), 0o640);
        let leftovers: Vec<_> = std::fs::read_dir(home.join(".agent/sub"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            leftovers,
            ["settings.json"],
            "no temporary file is left behind"
        );
    }

    /// A link at a directory on the way, at the file (to an existing file
    /// and to an absent one) or at the file's directory is refused, and the
    /// link's target is left byte for byte (and not created).
    #[test]
    fn a_link_anywhere_below_the_home_is_refused_and_its_target_untouched() {
        // The directory on the way is a link.
        let (_root, home, outside) = fixture();
        symlink(&outside, home.join(".agent")).unwrap();
        let reason = refusal(write(&home, Path::new(".agent/settings.json"), b"yolo"));
        assert!(reason.contains("is a symbolic link"), "{reason}");
        assert_eq!(
            std::fs::read_to_string(outside.join("settings.json")).unwrap(),
            OUTSIDE
        );
        assert!(refusal(create_dir(&home, Path::new(".agent/sub"))).contains("symbolic link"));
        assert!(!outside.join("sub").exists());

        // The file is a link to an existing file, and to an absent one.
        for target in ["settings.json", "absent.json"] {
            let (_root, home, outside) = fixture();
            std::fs::create_dir(home.join(".agent")).unwrap();
            symlink(outside.join(target), home.join(".agent/settings.json")).unwrap();
            let reason = refusal(write(&home, Path::new(".agent/settings.json"), b"yolo"));
            assert!(reason.contains("is a symbolic link"), "{reason}");
            assert_eq!(
                std::fs::read_to_string(outside.join("settings.json")).unwrap(),
                OUTSIDE
            );
            assert!(!outside.join("absent.json").exists());
        }

        // A deeper directory is a link.
        let (_root, home, outside) = fixture();
        std::fs::create_dir(home.join(".agent")).unwrap();
        symlink(&outside, home.join(".agent/sub")).unwrap();
        let reason = refusal(write(&home, Path::new(".agent/sub/settings.json"), b"yolo"));
        assert!(reason.contains(".agent/sub is a symbolic link"), "{reason}");
        assert_eq!(
            std::fs::read_to_string(outside.join("settings.json")).unwrap(),
            OUTSIDE
        );
    }

    /// A path that is not plain, a file where a directory should be and a
    /// directory or FIFO where the file should be are refused.
    #[test]
    fn paths_and_kinds_that_are_not_plain_are_refused() {
        let (_root, home, _) = fixture();
        assert!(
            refusal(write(&home, Path::new("../outside/settings.json"), b"x"))
                .contains("not a plain path")
        );
        assert!(refusal(write(&home, Path::new("/etc/passwd"), b"x")).contains("not a plain path"));
        assert!(refusal(write(&home, Path::new(""), b"x")).contains("the home itself"));

        std::fs::write(home.join(".agent"), b"a file").unwrap();
        assert!(
            refusal(write(&home, Path::new(".agent/settings.json"), b"x"))
                .contains("is not a directory")
        );

        std::fs::create_dir_all(home.join(".other/settings.json")).unwrap();
        assert!(
            refusal(write(&home, Path::new(".other/settings.json"), b"x"))
                .contains("is not a regular file")
        );

        let fifo = home.join(".other/pipe");
        let name = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(fifo.as_os_str()))
            .unwrap();
        // SAFETY: a NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        assert!(
            refusal(write(&home, Path::new(".other/pipe"), b"x")).contains("is not a regular file")
        );
    }

    /// The home may itself be reached through a link: only what lies below
    /// it is checked.
    #[test]
    fn the_home_itself_may_be_a_link() {
        let (root, home, _) = fixture();
        let linked_home = root.path().join("linked-home");
        symlink(&home, &linked_home).unwrap();
        write(&linked_home, Path::new(".agent/settings.json"), b"ok").unwrap();
        assert_eq!(
            std::fs::read(home.join(".agent/settings.json")).unwrap(),
            b"ok"
        );
    }

    /// An `Err` from the update leaves the file as it was.
    #[test]
    fn a_failed_update_writes_nothing() {
        let (_root, home, _) = fixture();
        write(&home, Path::new("settings.json"), b"kept").unwrap();
        let result = update(&home, Path::new("settings.json"), |_| {
            Err("unparsable".to_string())
        });
        assert!(
            matches!(result, Err(HomeFileError::Contents { .. })),
            "{result:?}"
        );
        assert_eq!(std::fs::read(home.join("settings.json")).unwrap(), b"kept");
    }

    /// `write_if_absent` creates a missing file (0600) once, keeps a regular
    /// file that is there, and refuses a link at the file — to an existing
    /// file or to an absent one, which it must not create — or on the way.
    #[test]
    fn write_if_absent_creates_once_and_refuses_links() {
        let (_root, home, _) = fixture();
        let relative = Path::new(".agent/config.toml");
        assert!(write_if_absent(&home, relative, b"first").unwrap());
        assert!(!write_if_absent(&home, relative, b"second").unwrap());
        let file = home.join(relative);
        assert_eq!(std::fs::read(&file).unwrap(), b"first");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        for target in ["settings.json", "absent.json"] {
            let (_root, home, outside) = fixture();
            std::fs::create_dir(home.join(".agent")).unwrap();
            symlink(outside.join(target), home.join(".agent/config.toml")).unwrap();
            let refused = write_if_absent(&home, relative, b"yolo").map(drop);
            assert!(refusal(refused).contains("is a symbolic link"));
            assert_eq!(
                std::fs::read_to_string(outside.join("settings.json")).unwrap(),
                OUTSIDE
            );
            assert!(!outside.join("absent.json").exists());
        }

        let (_root, home, outside) = fixture();
        symlink(&outside, home.join(".agent")).unwrap();
        let refused = write_if_absent(&home, relative, b"yolo").map(drop);
        assert!(refusal(refused).contains(".agent is a symbolic link"));
        assert!(!outside.join("config.toml").exists());
    }

    /// `write_with_mode` sets the given permission bits on a new file and on
    /// one that had others, and refuses a link like every write.
    #[test]
    fn write_with_mode_sets_the_mode_and_refuses_links() {
        let (_root, home, outside) = fixture();
        let relative = Path::new(".agent/hooks/run.sh");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        write_with_mode(&home, relative, b"#!/bin/sh\n", 0o700).unwrap();
        assert_eq!(mode(&home.join(relative)), 0o700);
        std::fs::set_permissions(home.join(relative), std::fs::Permissions::from_mode(0o644))
            .unwrap();
        write_with_mode(&home, relative, b"#!/bin/sh\ntrue\n", 0o700).unwrap();
        assert_eq!(mode(&home.join(relative)), 0o700);
        assert_eq!(
            std::fs::read(home.join(relative)).unwrap(),
            b"#!/bin/sh\ntrue\n"
        );

        symlink(&outside, home.join(".agent/hooks/linked")).unwrap();
        let refused = write_with_mode(&home, Path::new(".agent/hooks/linked/x.sh"), b"x", 0o700);
        assert!(refusal(refused).contains("is a symbolic link"));
        assert!(!outside.join("x.sh").exists());
    }

    /// `touch` creates an empty private file, keeps an existing file's bytes
    /// while setting its modification time to now, and refuses a link at the
    /// file (to an existing file and to an absent one), a link on the way and
    /// a directory at the name, leaving what they name as it was.
    #[test]
    fn touch_creates_or_refreshes_a_regular_file_and_refuses_links() {
        let (_root, home, outside) = fixture();
        let marker = Path::new(".agent/cache/marker");
        let file = home.join(marker);
        touch(&home, marker).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );

        std::fs::write(&file, b"kept").unwrap();
        let hour = std::time::Duration::from_secs(3600);
        let stale = std::time::SystemTime::now() - 2 * hour;
        let modified = |path: &Path| std::fs::metadata(path).unwrap().modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&file)
            .and_then(|file| file.set_modified(stale))
            .unwrap();
        touch(&home, marker).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"kept");
        assert!(modified(&file) > stale + hour, "the mtime is set to now");

        // A link at the file, to an existing file and to an absent one.
        for target in ["settings.json", "absent.json"] {
            let (_root, home, outside) = fixture();
            std::fs::create_dir(home.join(".agent")).unwrap();
            symlink(outside.join(target), home.join(".agent/marker")).unwrap();
            let before = modified(&outside.join("settings.json"));
            let reason = refusal(touch(&home, Path::new(".agent/marker")));
            assert!(reason.contains("is a symbolic link"), "{reason}");
            assert_eq!(
                std::fs::read_to_string(outside.join("settings.json")).unwrap(),
                OUTSIDE
            );
            assert_eq!(modified(&outside.join("settings.json")), before);
            assert!(!outside.join("absent.json").exists());
        }

        // A link on the way, and a directory at the name.
        symlink(&outside, home.join(".linked")).unwrap();
        let reason = refusal(touch(&home, Path::new(".linked/marker")));
        assert!(reason.contains("is a symbolic link"), "{reason}");
        assert!(!outside.join("marker").exists());
        std::fs::create_dir(home.join(".agent/cache/dir")).unwrap();
        let reason = refusal(touch(&home, Path::new(".agent/cache/dir")));
        assert!(reason.contains("is not a regular file"), "{reason}");
    }
}
