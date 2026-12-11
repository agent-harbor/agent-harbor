// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The trusted task root of an agent launch, resolved from the repository
//! root without following a symbolic link.
//!
//! # Why
//!
//! An agent launch trusts one directory whole. The sandbox makes it the
//! session's writable workspace (`ah_core::repository_isolation`), and the
//! session's Extensions are materialized into it. That directory is the
//! *task root*: the directory the user launched from, inside the repository
//! that holds it.
//!
//! Agents write the repository's tree. An earlier session's agent can
//! replace a subdirectory with a symbolic link to any directory it can name:
//! `$HOME`, another checkout, `/etc`. When the user next launches from inside
//! that subdirectory, a launcher that resolves the launch directory by its
//! path (`fs::canonicalize`, `getcwd`, `open` without `O_NOFOLLOW`) follows
//! the link, and the link's target becomes the next session's trusted task
//! root. The earlier agent has moved the next agent's trust boundary where
//! it wanted.
//!
//! # What this module does
//!
//! [`resolve_task_root`] starts at the repository root and opens it by its
//! path: links at or above the root belong to the user, since an agent
//! writes below the root, never in the directory that holds it. Below the
//! root, no path is resolved again. Each component of the launch directory
//! is examined with `fstatat(AT_SYMLINK_NOFOLLOW)` in the directory before
//! it, then opened with `O_NOFOLLOW | O_DIRECTORY`. A link met on the way is
//! refused, never followed, and the error names the link and where it
//! points. The returned [`TaskRoot`] keeps the directory the walk reached
//! open, so a caller can act on the very directory that was checked.
//!
//! The launch directory must be the path the user named, not the physical
//! one. `getcwd` resolves links, so a launch from `repo/sub`, where `sub`
//! links to `/elsewhere`, reports `/elsewhere`, and nothing in that path
//! shows the launch came through the repository. [`logical_current_dir`]
//! recovers the named path from `PWD`, as `pwd -L` does.
//!
//! [`resolve_launch_task_root`] also chooses the repository root: the
//! *outermost* ancestor of the launch directory that the caller recognizes
//! as a repository or workspace root. It takes the outermost, not the
//! nearest. A link planted at `repo/sub` to a directory with its own `.git`
//! (another checkout, a home directory kept in Git) makes `repo/sub` look
//! like the nearest repository root, and a walk from there would cross no
//! link.
//!
//! A link below the root is refused unless the kernel shows that it leads
//! to a directory inside the repository. On Linux the walk opens the path
//! through the link with `openat2(RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)`
//! from the repository root's descriptor, which fails (`EXDEV`) when the
//! resolution leaves the root, an absolute link included. Without `openat2`
//! (another platform, or Linux before 5.6) every link below the root is
//! refused.
//!
//! A launch directory with no repository root above it is refused as well
//! ([`TaskRootError::NoRepositoryRoot`]). An agent can delete a repository's
//! `.git` or workspace marker, and a missing marker must not mean that
//! nothing needs checking.
//!
//! POSIX: <https://pubs.opengroup.org/onlinepubs/9799919799/functions/openat.html>,
//! <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fstatat.html>,
//! <https://pubs.opengroup.org/onlinepubs/9799919799/functions/readlinkat.html>,
//! Linux `openat2`: <https://man7.org/linux/man-pages/man2/openat2.2.html>,
//! <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/pwd.html>
//! (`-L` and `PWD`),
//! <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/cd.html>
//! (a named path's `..`, [`logical_absolute`]).
//!
//! Windows has no `openat`. There, each component is examined with
//! `symlink_metadata`, and a symbolic link or a junction is refused (both
//! are name surrogates, which `FileType::is_symlink` reports). The path is
//! returned without a held directory, so a link put in place between that
//! check and the caller's use goes unseen.

use std::ffi::OsStr;
use std::io;
use std::path::{Component, Path, PathBuf};

/// The trusted task root of a launch: a directory inside a repository,
/// reached from the repository root without leaving it through a symbolic
/// link.
#[derive(Debug)]
pub struct TaskRoot {
    /// The repository root joined with the launch directory's components
    /// below it.
    path: PathBuf,
    /// The launch directory's components below the repository root.
    relative: PathBuf,
    /// The directory the walk reached, open.
    #[cfg(unix)]
    directory: std::os::fd::OwnedFd,
}

impl TaskRoot {
    /// The task root's path: the repository root as the caller named it,
    /// joined with the components the walk checked below it. After a link
    /// the walk admitted (one that stays inside the repository), the path
    /// names the link, not where it leads: [`Self::directory`] is the
    /// directory reached.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The task root's components below the repository root (empty for a
    /// launch at the root itself).
    #[must_use]
    pub fn relative(&self) -> &Path {
        &self.relative
    }

    /// The directory the walk reached, held open since it was checked. A link
    /// put at [`Self::path`] later does not change which directory this is.
    #[cfg(unix)]
    #[must_use]
    pub fn directory(&self) -> std::os::fd::BorrowedFd<'_> {
        use std::os::fd::AsFd as _;
        self.directory.as_fd()
    }

    /// Make `command`'s child start in the directory this task root holds
    /// open, not in whatever [`Self::path`] names when the child starts. The
    /// child calls `fchdir(2)` on a duplicate of [`Self::directory`] after
    /// any `Command::current_dir` and before `exec`, so a link an earlier
    /// agent puts at the path between the check and the start does not move
    /// the child out of the repository.
    ///
    /// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/fchdir.html>
    ///
    /// # Errors
    ///
    /// The held descriptor cannot be duplicated. A failing `fchdir` in the
    /// child fails the spawn.
    #[cfg(unix)]
    pub fn set_child_directory(&self, command: &mut std::process::Command) -> io::Result<()> {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::process::CommandExt as _;
        let directory = self.directory.try_clone()?;
        // SAFETY: the closure runs in the child between `fork` and `exec`
        // and calls only `fchdir`, which is async-signal-safe; the descriptor
        // it owns stays open as long as `command` does.
        unsafe {
            command.pre_exec(move || {
                if libc::fchdir(directory.as_raw_fd()) == 0 {
                    Ok(())
                } else {
                    Err(io::Error::last_os_error())
                }
            });
        }
        Ok(())
    }
}

/// Why a launch directory was refused as a task root.
#[derive(Debug, thiserror::Error)]
pub enum TaskRootError {
    /// The path is not absolute, so it would be resolved against the current
    /// directory, which the walk does not trust.
    #[error("refusing the task root: {} is not an absolute path", .path.display())]
    NotAbsolute {
        /// The relative path.
        path: PathBuf,
    },
    /// The path has a `..` component. Compared lexically it would stay in
    /// the repository, but resolved after a link it would not.
    #[error(
        "refusing the task root: {} has a `..` component; name the directory without one",
        .path.display()
    )]
    ParentComponent {
        /// The path with the `..` component.
        path: PathBuf,
    },
    /// The launch directory is not inside the repository root.
    #[error(
        "refusing the task root {}: it is not inside the repository {}",
        .launch_dir.display(),
        .repo_root.display()
    )]
    OutsideRepository {
        /// The launch directory.
        launch_dir: PathBuf,
        /// The repository root.
        repo_root: PathBuf,
    },
    /// A component between the repository root and the launch directory is
    /// a symbolic link (or, on Windows, a junction) that leaves the
    /// repository, or one this platform cannot show stays inside it.
    #[error(
        "refusing the task root {}: {} is a symbolic link{}, and the task root must not leave \
         the repository {} through a link (it was not followed). Remove the link, or launch \
         from a directory that is not reached through it",
        .launch_dir.display(),
        .link.display(),
        pointing_to(.target.as_deref()),
        .repo_root.display()
    )]
    ThroughALink {
        /// The launch directory.
        launch_dir: PathBuf,
        /// The repository root the walk started from.
        repo_root: PathBuf,
        /// The link, as a path below the repository root.
        link: PathBuf,
        /// Where the link points, as it reads (not resolved), when it could
        /// be read.
        target: Option<PathBuf>,
    },
    /// No ancestor of the launch directory is a repository or workspace
    /// root, so the walk has nowhere to start. An agent can delete a
    /// repository's markers, so this is refused rather than taken to mean
    /// that nothing needs checking.
    #[error(
        "refusing the task root {}: no repository or workspace root contains it, so it cannot \
         be checked for links",
        .launch_dir.display()
    )]
    NoRepositoryRoot {
        /// The launch directory.
        launch_dir: PathBuf,
    },
    /// A component between the repository root and the launch directory, or
    /// the repository root itself, is not a directory.
    #[error(
        "refusing the task root {}: {} is not a directory",
        .launch_dir.display(),
        .path.display()
    )]
    NotADirectory {
        /// The launch directory.
        launch_dir: PathBuf,
        /// The component that is not a directory.
        path: PathBuf,
    },
    /// A component could not be examined or opened.
    #[error(
        "cannot resolve the task root {}: {}: {}",
        .launch_dir.display(),
        .path.display(),
        .source
    )]
    Io {
        /// The launch directory.
        launch_dir: PathBuf,
        /// The component the call failed on.
        path: PathBuf,
        /// The failure.
        #[source]
        source: io::Error,
    },
}

/// ` to <target>` for [`TaskRootError::ThroughALink`]'s message, or nothing
/// when the link could not be read.
fn pointing_to(target: Option<&Path>) -> String {
    target.map_or_else(String::new, |target| format!(" to {}", target.display()))
}

/// Resolve the task root of a launch from `launch_dir` inside the repository
/// rooted at `repo_root`, without following a link below the repository
/// root.
///
/// Both paths must be absolute and free of `..` components. `launch_dir` is
/// the directory as the user named it (`--cwd`, or [`logical_current_dir`]),
/// not as `getcwd` resolves it: the walk can refuse only a link that is on
/// the path it is given.
///
/// `repo_root` is opened by its path (links at or above it are followed: they
/// belong to the user). Each component of `launch_dir` below it is opened
/// relative to the directory before it, without following a link. A link is
/// followed only by Linux's `openat2(RESOLVE_BENEATH | RESOLVE_NO_MAGICLINKS)`
/// from the repository root, which refuses one that leaves the root.
///
/// # Errors
///
/// [`TaskRootError::ThroughALink`] when a component below the repository
/// root is a symbolic link that leaves the repository, or any link where
/// `openat2` is unavailable. The other variants: a relative path or a `..`
/// component, a launch directory outside the repository, a component that
/// is not a directory, or a failed call.
pub fn resolve_task_root(repo_root: &Path, launch_dir: &Path) -> Result<TaskRoot, TaskRootError> {
    check_plain_absolute(repo_root)?;
    check_plain_absolute(launch_dir)?;
    let relative =
        launch_dir
            .strip_prefix(repo_root)
            .map_err(|_| TaskRootError::OutsideRepository {
                launch_dir: launch_dir.to_path_buf(),
                repo_root: repo_root.to_path_buf(),
            })?;
    // `check_plain_absolute` refused `..`; `strip_prefix` left no root or
    // prefix; `components` already dropped every `.` but a leading one,
    // which a relative remainder never has. So every component is a name.
    let names: Vec<&OsStr> = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name),
            _ => None,
        })
        .collect();
    no_follow::walk(repo_root, launch_dir, &names)
}

/// Resolve the task root of a launch from `launch_dir`, walking from the
/// outermost of its ancestors (itself included) for which
/// `is_repository_root` holds, without following a link below that root.
///
/// The outermost root, not the nearest: a link planted inside a repository
/// can point at a directory with its own `.git`, which makes the link
/// itself look like the nearest repository root. Links at or above the
/// outermost root are followed, since they belong to the user.
/// `is_repository_root` is asked about paths as named, and it may follow
/// links to answer.
///
/// # Errors
///
/// [`TaskRootError::NoRepositoryRoot`] when no ancestor is a repository
/// root: an agent can delete a repository's markers, so a launch directory
/// with no root above it is refused, not taken as having nothing to check.
/// Otherwise as [`resolve_task_root`], from the outermost root.
pub fn resolve_launch_task_root(
    launch_dir: &Path,
    mut is_repository_root: impl FnMut(&Path) -> bool,
) -> Result<TaskRoot, TaskRootError> {
    check_plain_absolute(launch_dir)?;
    let Some(repo_root) = launch_dir.ancestors().filter(|dir| is_repository_root(dir)).last()
    else {
        return Err(TaskRootError::NoRepositoryRoot {
            launch_dir: launch_dir.to_path_buf(),
        });
    };
    resolve_task_root(repo_root, launch_dir)
}

/// The current directory as the user named it: POSIX `pwd -L`.
///
/// `getcwd` gives the physical path, with links resolved. The shell keeps
/// the path the user named in `PWD` (`cd` defaults to `-L`). As `pwd -L`
/// does, `PWD` is used when it is an absolute path with no `.` or `..`
/// components that names the current directory (the same device and inode).
/// Otherwise, and always off Unix, the physical path is used.
///
/// # Errors
///
/// The current directory cannot be read ([`std::env::current_dir`]).
pub fn logical_current_dir() -> io::Result<PathBuf> {
    let physical = std::env::current_dir()?;
    Ok(logical_dir(std::env::var_os("PWD").as_deref(), &physical))
}

/// `path` made absolute as `cd -L` names a directory, with no link resolved.
///
/// A relative `path` (a `--cwd sub`) is taken relative to
/// [`logical_current_dir`], the directory as the user named it. Then each
/// `.` component is dropped and each `..` removes the name before it, by
/// the path's text, as `cd` does without `-P`
/// (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/cd.html>),
/// never by asking the file system where a link leads. The result is the input
/// [`resolve_task_root`] and [`resolve_launch_task_root`] need. A launcher
/// that checks it must also *use* it as its working directory: resolved by
/// the kernel instead, a `..` after a link leads somewhere else.
///
/// # Errors
///
/// The current directory cannot be read, for a relative `path`.
pub fn logical_absolute(path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        return Ok(lexical_absolute(path, Path::new("")));
    }
    Ok(lexical_absolute(path, &logical_current_dir()?))
}

/// [`logical_absolute`] over a given base: `path` joined to `base` (unless
/// it is absolute), with `.` dropped and each `..` removing the name before
/// it. A `..` at the root stays at the root, as `/..` is `/`.
#[must_use]
pub fn lexical_absolute(path: &Path, base: &Path) -> PathBuf {
    let mut absolute = PathBuf::new();
    for component in base.join(path).components() {
        match component {
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                absolute.push(component);
            }
            Component::CurDir => {}
            Component::ParentDir => {
                // `pop` leaves the root (and a Windows prefix) in place.
                absolute.pop();
            }
        }
    }
    absolute
}

/// [`logical_current_dir`] over given values: `pwd` (the `PWD` variable)
/// when it names `physical` as `pwd -L` requires, else `physical`.
#[must_use]
pub fn logical_dir(pwd: Option<&OsStr>, physical: &Path) -> PathBuf {
    match pwd.map(Path::new) {
        Some(pwd) if names_the_same_directory(pwd, physical) => pwd.to_path_buf(),
        _ => physical.to_path_buf(),
    }
}

/// Whether `pwd` is an absolute path without `.` or `..` components that
/// names the same directory as `physical` (`pwd -L`'s condition).
#[cfg(unix)]
fn names_the_same_directory(pwd: &Path, physical: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    use std::os::unix::fs::MetadataExt as _;
    // `Path::components` hides `.` components, so look at the bytes.
    let plain = pwd.is_absolute()
        && pwd
            .as_os_str()
            .as_bytes()
            .split(|byte| *byte == b'/')
            .all(|name| name != b"." && name != b"..");
    if !plain {
        return false;
    }
    match (std::fs::metadata(pwd), std::fs::metadata(physical)) {
        (Ok(named), Ok(current)) => {
            named.is_dir() && named.dev() == current.dev() && named.ino() == current.ino()
        }
        _ => false,
    }
}

/// Off Unix there is no `PWD` to trust: the physical path is used.
#[cfg(not(unix))]
fn names_the_same_directory(_pwd: &Path, _physical: &Path) -> bool {
    false
}

/// Refuse a path that is relative or has a `..` component.
fn check_plain_absolute(path: &Path) -> Result<(), TaskRootError> {
    if !path.is_absolute() {
        return Err(TaskRootError::NotAbsolute {
            path: path.to_path_buf(),
        });
    }
    if path.components().any(|component| component == Component::ParentDir) {
        return Err(TaskRootError::ParentComponent {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

#[cfg(unix)]
mod no_follow {
    //! The walk on Unix: `openat` and `fstatat` from the directory before.

    use super::{TaskRoot, TaskRootError};
    use std::ffi::{CString, OsStr};
    use std::io;
    use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::{Path, PathBuf};

    /// What stands at a name: the link itself, not its target.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Kind {
        Link,
        Directory,
        Other,
    }

    pub(super) fn walk(
        repo_root: &Path,
        launch_dir: &Path,
        names: &[&OsStr],
    ) -> Result<TaskRoot, TaskRootError> {
        let io_error = |path: &Path, source: io::Error| TaskRootError::Io {
            launch_dir: launch_dir.to_path_buf(),
            path: path.to_path_buf(),
            source,
        };
        let not_a_directory = |path: &Path| TaskRootError::NotADirectory {
            launch_dir: launch_dir.to_path_buf(),
            path: path.to_path_buf(),
        };
        let through_a_link = |link: &Path, target: Option<PathBuf>| TaskRootError::ThroughALink {
            launch_dir: launch_dir.to_path_buf(),
            repo_root: repo_root.to_path_buf(),
            link: link.to_path_buf(),
            target,
        };

        // The repository root by its path: a link at or above it is the
        // user's own, and is followed.
        let root_name =
            c_name(repo_root.as_os_str()).map_err(|error| io_error(repo_root, error))?;
        let root = open_directory(None, &root_name, false).map_err(|error| {
            if error.raw_os_error() == Some(libc::ENOTDIR) {
                not_a_directory(repo_root)
            } else {
                io_error(repo_root, error)
            }
        })?;
        let mut directory = root.try_clone().map_err(|error| io_error(repo_root, error))?;
        let mut at = repo_root.to_path_buf();
        let mut relative = PathBuf::new();
        for name in names {
            at.push(name);
            relative.push(name);
            let entry = c_name(name).map_err(|error| io_error(&at, error))?;
            match kind_at(&directory, &entry).map_err(|error| io_error(&at, error))? {
                Kind::Directory => {}
                Kind::Link => {
                    // Admitted only where the kernel resolves the path from
                    // the repository root and shows it stays beneath it.
                    directory = match within_root(&root, &relative) {
                        Ok(next) => next,
                        Err(error) if error.raw_os_error() == Some(libc::ENOTDIR) => {
                            return Err(not_a_directory(&at));
                        }
                        Err(_) => return Err(through_a_link(&at, link_target(&directory, &entry))),
                    };
                    continue;
                }
                Kind::Other => return Err(not_a_directory(&at)),
            }
            // `O_NOFOLLOW` again: a link put at the name since `kind_at`
            // looked is refused (`ELOOP`; `EMLINK` on FreeBSD, `EFTYPE` on
            // NetBSD), not followed. Look again to say why.
            directory = match open_directory(Some(&directory), &entry, true) {
                Ok(next) => next,
                Err(error) => {
                    return Err(match kind_at(&directory, &entry) {
                        Ok(Kind::Link) => through_a_link(&at, link_target(&directory, &entry)),
                        Ok(Kind::Other) => not_a_directory(&at),
                        _ => io_error(&at, error),
                    });
                }
            };
        }
        Ok(TaskRoot {
            path: at,
            relative,
            directory,
        })
    }

    fn c_name(name: &OsStr) -> io::Result<CString> {
        CString::new(name.as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "a path component holds NUL"))
    }

    /// Open the directory `name` (relative to `directory`, or to the
    /// working directory for an absolute `name` when `directory` is `None`);
    /// with `no_follow`, a link at `name` is refused, not followed.
    fn open_directory(
        directory: Option<&OwnedFd>,
        name: &CString,
        no_follow: bool,
    ) -> io::Result<OwnedFd> {
        let mut flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
        if no_follow {
            flags |= libc::O_NOFOLLOW;
        }
        let at = directory.map_or(libc::AT_FDCWD, |directory| directory.as_raw_fd());
        // SAFETY: `name` is NUL-terminated and `at` is `AT_FDCWD` or an open
        // descriptor; without `O_CREAT`, `openat` reads no mode argument.
        let fd = unsafe { libc::openat(at, name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `openat` returned a new descriptor that nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Open `relative` (a path below the repository root, through a link) as
    /// a directory from `root` with `openat2(2)`, following links only while
    /// the resolution stays beneath `root`. `RESOLVE_BENEATH` fails with
    /// `EXDEV` on a link that leaves it, an absolute one included, and
    /// `RESOLVE_NO_MAGICLINKS` refuses `/proc` magic links.
    /// <https://man7.org/linux/man-pages/man2/openat2.2.html>
    #[cfg(target_os = "linux")]
    fn within_root(root: &OwnedFd, relative: &Path) -> io::Result<OwnedFd> {
        let path = c_name(relative.as_os_str())?;
        // SAFETY: `open_how` holds only integers, for which all-zero is
        // valid; it is `non_exhaustive`, so it cannot be built field by field.
        let mut how: libc::open_how = unsafe { std::mem::zeroed() };
        how.flags = (libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC) as u64;
        how.resolve = libc::RESOLVE_BENEATH | libc::RESOLVE_NO_MAGICLINKS;
        // SAFETY: `path` is NUL-terminated, `root` is open, and `how` is an
        // `open_how` of the size passed.
        let fd = unsafe {
            libc::syscall(
                libc::SYS_openat2,
                root.as_raw_fd(),
                path.as_ptr(),
                std::ptr::addr_of!(how),
                std::mem::size_of::<libc::open_how>(),
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let fd = i32::try_from(fd)
            .map_err(|_| io::Error::other("openat2 returned an out-of-range descriptor"))?;
        // SAFETY: `openat2` returned a new descriptor that nothing else owns.
        Ok(unsafe { OwnedFd::from_raw_fd(fd) })
    }

    /// Off Linux there is no `openat2`, so no link is shown to stay inside
    /// the repository, and every link below the root is refused.
    #[cfg(not(target_os = "linux"))]
    fn within_root(_root: &OwnedFd, _relative: &Path) -> io::Result<OwnedFd> {
        Err(io::Error::from_raw_os_error(libc::ENOSYS))
    }

    /// What `name` in `directory` is, without following a link.
    fn kind_at(directory: &OwnedFd, name: &CString) -> io::Result<Kind> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `name` is NUL-terminated, `directory` is open, and `stat`
        // is a buffer of the type `fstatat` fills.
        let status = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `fstatat` succeeded, so it filled `stat`.
        let mode = unsafe { stat.assume_init() }.st_mode & libc::S_IFMT;
        Ok(match mode {
            libc::S_IFLNK => Kind::Link,
            libc::S_IFDIR => Kind::Directory,
            _ => Kind::Other,
        })
    }

    /// Where the link `name` in `directory` points, as it reads, for the
    /// error message. `None` when it cannot be read.
    fn link_target(directory: &OwnedFd, name: &CString) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStringExt as _;
        let mut buffer = vec![0_u8; libc::PATH_MAX as usize];
        // SAFETY: `name` is NUL-terminated, `directory` is open, and
        // `buffer` has the length passed.
        let length = unsafe {
            libc::readlinkat(
                directory.as_raw_fd(),
                name.as_ptr(),
                buffer.as_mut_ptr().cast(),
                buffer.len(),
            )
        };
        let length = usize::try_from(length).ok()?;
        buffer.truncate(length);
        Some(PathBuf::from(std::ffi::OsString::from_vec(buffer)))
    }
}

#[cfg(not(unix))]
mod no_follow {
    //! The walk off Unix: `symlink_metadata` on each component's path.

    use super::{TaskRoot, TaskRootError};
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    pub(super) fn walk(
        repo_root: &Path,
        launch_dir: &Path,
        names: &[&OsStr],
    ) -> Result<TaskRoot, TaskRootError> {
        // The repository root by its path: a link at or above it is the
        // user's own, and is followed.
        match std::fs::metadata(repo_root) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => {
                return Err(TaskRootError::NotADirectory {
                    launch_dir: launch_dir.to_path_buf(),
                    path: repo_root.to_path_buf(),
                });
            }
            Err(source) => {
                return Err(TaskRootError::Io {
                    launch_dir: launch_dir.to_path_buf(),
                    path: repo_root.to_path_buf(),
                    source,
                });
            }
        }
        let mut at = repo_root.to_path_buf();
        let mut relative = PathBuf::new();
        for name in names {
            at.push(name);
            relative.push(name);
            let metadata = std::fs::symlink_metadata(&at).map_err(|source| TaskRootError::Io {
                launch_dir: launch_dir.to_path_buf(),
                path: at.clone(),
                source,
            })?;
            // `is_symlink` holds for every name surrogate: a symbolic link
            // and a junction alike.
            if metadata.file_type().is_symlink() {
                return Err(TaskRootError::ThroughALink {
                    launch_dir: launch_dir.to_path_buf(),
                    repo_root: repo_root.to_path_buf(),
                    link: at.clone(),
                    target: std::fs::read_link(&at).ok(),
                });
            }
            if !metadata.is_dir() {
                return Err(TaskRootError::NotADirectory {
                    launch_dir: launch_dir.to_path_buf(),
                    path: at,
                });
            }
        }
        Ok(TaskRoot { path: at, relative })
    }
}
