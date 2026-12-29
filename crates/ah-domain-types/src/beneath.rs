// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Files and directories reached from a delivery root without following a
//! symbolic link below it (SEC-899).
//!
//! Every write and every removal agent-config delivery makes starts at a
//! *root* it trusts (the workspace for rule 3, the managed home for rule 2
//! and for the settings files rule 2 merges into
//! (agent-config delivery's `keyed_files`), the session directory's parent for rule 1, the
//! directory holding the repository's git directory for `info/exclude`) and
//! goes down one path component at a time. The settings merge reads through
//! the same walk too.
//!
//! The root must be the directory delivery planned for ([`Root`]): its
//! identity (device and inode) is recorded when the plan is made, or when
//! delivery creates a root that did not exist then, and every step opens
//! the root without following a symbolic link in its place and compares it
//! with that record. A root that is a symbolic link, or another directory,
//! is refused ([`DeliveryError::SymbolicLink`],
//! [`DeliveryError::NotPlannedRoot`]). The root's ancestors are resolved by
//! the operating system: the root path is trusted only as far as the caller
//! that supplies it (a workspace under macOS's `/tmp`, itself a symbolic
//! link, keeps working). Below the root:
//!
//! - each directory is opened relative to the directory above it, refusing a
//!   symbolic link ([`DeliveryError::SymbolicLink`]); a missing one is created
//!   in that directory and then opened the same way, when the caller asks for
//!   missing directories to be created;
//! - a new file is created exclusively in the last directory, and is never a
//!   symbolic link;
//! - an existing file is opened only when it is a regular file, and never
//!   through a symbolic link;
//! - an existing file is never written through: it is replaced as a whole by
//!   a new file created exclusively in the same directory and renamed over
//!   its name ([`Dir::replace`]), keeping its read, write and execute
//!   permission bits (`0o777`) and dropping the set-user-ID, set-group-ID and
//!   sticky bits;
//! - a file with more than one hard link is neither rewritten nor removed
//!   ([`DeliveryError::HardLinked`]), because its other names are not
//!   delivery's;
//! - an existing file is opened only when what is under its name is a
//!   regular file or a symbolic link (which the open then refuses), and the
//!   descriptor must show a regular file ([`DeliveryError::NotRegularFile`]);
//! - a file is rewritten only while the current user owns it, as `fstat(2)`
//!   on the descriptor it was read through reports
//!   ([`DeliveryError::NotOwned`]);
//! - a file or an empty directory is removed by its name in the directory
//!   above it, and a symbolic link found in its place is left where it is
//!   and reported;
//! - a file delivery created is removed only while it is still that file:
//!   its identity (device and inode) is read from the descriptor it was
//!   created through ([`FileIdentity`]), and a different file found under
//!   its name is left where it is ([`Dir::remove_created_file`],
//!   [`DeliveryError::NotDeliveredFile`]);
//! - a directory delivery owns as a whole (the session directory) is removed
//!   with everything in it ([`remove_tree`]), one directory at a time from
//!   the directory above it: a symbolic link inside it is removed itself and
//!   never followed, while a symbolic link in the directory's own place is
//!   left and reported. The removal is a loop, not a recursion, and keeps a
//!   bounded number of directories open, so a tree of any depth is removed;
//! - a change to a file several sessions rewrite (the repository's
//!   `info/exclude`) is made under an exclusive lock on the directory
//!   holding it ([`Dir::lock`]), so that one session's rewrite never drops
//!   another's; a lock still held after a bounded wait is an error
//!   ([`DeliveryError::Busy`]).
//!
//! On Unix every step works on directory descriptors (`openat(2)`,
//! `mkdirat(2)`, `unlinkat(2)`, `renameat(2)`, `fstatat(2)` with
//! `O_NOFOLLOW` and `AT_SYMLINK_NOFOLLOW`;
//! <https://pubs.opengroup.org/onlinepubs/9799919799/functions/openat.html>;
//! the lock is `flock(2)`, <https://man7.org/linux/man-pages/man2/flock.2.html>).
//! On other platforms the same checks are made on paths.

use std::ffi::{OsStr, OsString};
use std::fs::{File, Permissions};
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Errors writing a plan, or removing it again at teardown.
#[derive(Debug, thiserror::Error)]
pub enum DeliveryError {
    /// A file or directory could not be created.
    #[error("agent-config delivery could not write {path}: {source}")]
    Io {
        /// The path.
        path: PathBuf,
        /// The cause.
        #[source]
        source: std::io::Error,
    },
    /// A path component below a delivery root is a symbolic link, so nothing
    /// is written, removed or rewritten through it (SEC-899); the link is
    /// left where it is.
    #[error("agent-config delivery refused {path}: location-unsafe: it is a symbolic link")]
    SymbolicLink {
        /// The component that is a symbolic link.
        path: PathBuf,
    },
    /// A delivery root is no longer the directory delivery planned for, or
    /// wrote into (SEC-899): nothing below it is written or removed.
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it is not the planned delivery root"
    )]
    NotPlannedRoot {
        /// The root.
        path: PathBuf,
    },
    /// A file delivery would rewrite or remove has another name too, so it
    /// is left as it is (SEC-899).
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it has more than one hard link"
    )]
    HardLinked {
        /// The file.
        path: PathBuf,
    },
    /// The file teardown finds under the name of a file delivery created is
    /// another file (its device and inode differ from those delivery
    /// recorded when it created the file), so it is left where it is.
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it is not the file delivery created"
    )]
    NotDeliveredFile {
        /// The path.
        path: PathBuf,
    },
    /// What is under the name of a file delivery reads, rewrites or removes
    /// is not a regular file (a directory, a device, a FIFO, a socket), so
    /// it is left where it is, unopened when it can be told by its name
    /// (SEC-899).
    #[error("agent-config delivery refused {path}: location-unsafe: it is not a regular file")]
    NotRegularFile {
        /// The path.
        path: PathBuf,
    },
    /// A file delivery would rewrite belongs to another user (its owner, read
    /// from the descriptor it was opened through, is not the current user),
    /// so it is left as it is (SEC-899).
    #[error(
        "agent-config delivery refused {path}: location-unsafe: it is not owned by the current user"
    )]
    NotOwned {
        /// The file.
        path: PathBuf,
    },
    /// Another session held the lock on a directory whose file delivery
    /// rewrites (the repository's `info` directory, for `info/exclude`, and
    /// the directory of a managed home's settings file) for longer than
    /// delivery waits (agent-config delivery's `EXCLUDE_LOCK_WAIT`); the file is
    /// left as it is.
    #[error(
        "agent-config delivery could not change {path}: another session held its lock for {waited:?}"
    )]
    Busy {
        /// The locked directory.
        path: PathBuf,
        /// How long delivery waited.
        waited: std::time::Duration,
    },
    /// A managed home's settings file already has an entry of the name of
    /// one delivery would write whole (an MCP server in Cursor's
    /// `~/.cursor/mcp.json`): another session's or the user's. The file is
    /// left as it is.
    #[error(
        "agent-config delivery refused {path}: location-occupied: it already has an entry named {entry:?}"
    )]
    EntryOccupied {
        /// The file.
        path: PathBuf,
        /// The entry's name.
        entry: String,
    },
    /// Entries delivery wrote whole into a managed home's settings file
    /// were changed after delivery wrote them, so teardown left them; the
    /// session's other entries were removed.
    #[error("agent-config teardown left {entries:?} in {path}: changed after delivery wrote them")]
    EntriesChanged {
        /// The file.
        path: PathBuf,
        /// The names of the entries left.
        entries: Vec<String>,
    },
}

/// A delivery root: a directory path, and the identity of the directory it
/// named when delivery planned for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    path: PathBuf,
    /// `None` when the root did not exist as a directory when it was
    /// planned (delivery creates it, and [`Self::pin`] records it then).
    identity: Option<sys::Identity>,
}

impl Root {
    /// The root `path` as it is now, for a plan: its identity when it is a
    /// directory (not a symbolic link to one). Reads only.
    pub fn planned(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let identity = sys::identity_of(&path);
        Self { path, identity }
    }

    /// The root's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The root `path` as it was when its identity `identity` was recorded
    /// ([`Self::identity`]): every step refuses another directory in its
    /// place ([`DeliveryError::NotPlannedRoot`]).
    #[cfg(unix)]
    pub fn recorded(path: impl Into<PathBuf>, identity: DirIdentity) -> Self {
        Self {
            path: path.into(),
            identity: Some(sys::Identity::from_parts(identity.device, identity.inode)),
        }
    }

    /// The identity recorded for the root, if it was a directory when it
    /// was planned.
    #[cfg(unix)]
    pub fn identity(&self) -> Option<DirIdentity> {
        self.identity.map(|identity| {
            let (device, inode) = identity.parts();
            DirIdentity { device, inode }
        })
    }

    /// Open the root as delivery does and return it with the identity it
    /// has now, refusing a symbolic link in its place and, when an identity
    /// was recorded, another directory. Delivery pins each root before its
    /// first write below it, so that teardown compares with what delivery
    /// wrote into, including a root delivery created itself.
    pub fn pin(&self) -> Result<Self, DeliveryError> {
        let (_, identity) = sys::Dir::open_root(&self.path, self.identity)?;
        Ok(Self {
            path: self.path.clone(),
            identity,
        })
    }
}

/// A directory's identity (device and inode numbers), as [`Root::identity`]
/// reports it and [`Root::recorded`] checks it.
#[cfg(unix)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct DirIdentity {
    /// The device number.
    pub device: u64,
    /// The inode number.
    pub inode: u64,
}

/// The roots one delivery has pinned (SEC-899). Each root is pinned once,
/// at its first use in the delivery (a root delivery creates, as it creates
/// it), and every later file and directory delivered below it records that
/// same pin. So one delivery records one directory for each root, and
/// teardown compares each item with the directory delivery wrote into.
#[derive(Debug, Default)]
pub struct Pins {
    roots: Vec<Root>,
}

impl Pins {
    /// `planned` pinned: the pin this delivery already made for its path, or
    /// a new one ([`Root::pin`]). A planned identity that differs from the
    /// pin's is refused ([`DeliveryError::NotPlannedRoot`]).
    pub fn pin(&mut self, planned: &Root) -> Result<Root, DeliveryError> {
        if let Some(pinned) = self.pinned(planned)? {
            return Ok(pinned);
        }
        let pinned = planned.pin()?;
        self.roots.push(pinned.clone());
        Ok(pinned)
    }

    /// The pin this delivery made for `planned`'s path, if it made one; a
    /// planned identity that differs from the pin's is refused.
    pub fn pinned(&self, planned: &Root) -> Result<Option<Root>, DeliveryError> {
        let Some(pinned) = self.roots.iter().find(|root| root.path == planned.path) else {
            return Ok(None);
        };
        if planned.identity.is_some_and(|identity| Some(identity) != pinned.identity) {
            return Err(DeliveryError::NotPlannedRoot {
                path: planned.path.clone(),
            });
        }
        Ok(Some(pinned.clone()))
    }
}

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

/// An existing file read for a rewrite: its bytes and its permissions, which
/// [`Dir::replace`] gives the file that replaces it.
#[derive(Debug)]
pub struct ExistingFile {
    /// The file's contents.
    pub contents: Vec<u8>,
    /// The file's permissions.
    pub permissions: Permissions,
}

/// The identity of a file delivery created: its device and inode numbers,
/// read from the descriptor the file was created through, so that teardown
/// removes that file and no other one later found under its name
/// ([`Dir::remove_created_file`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity(sys::FileId);

impl FileIdentity {
    /// The identity of `file`, a file delivery has just created at `path`
    /// and still holds open (`fstat(2)` on its descriptor).
    pub fn of(file: &File, path: &Path) -> Result<Self, DeliveryError> {
        let metadata = file.metadata().map_err(|error| io_error(path.to_path_buf(), error))?;
        Ok(Self(sys::file_id(&metadata)))
    }
}

/// What an entry of a [`Dir`] is ([`Dir::entries`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum EntryKind {
    /// A directory.
    Directory,
    /// A regular file.
    File,
    /// A symbolic link, never followed.
    SymbolicLink,
    /// Anything else (a device, a FIFO, a socket), or an entry that could not
    /// be examined.
    Other,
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
    /// the root itself.
    pub fn open(
        root: &Root,
        dir: &Path,
        mut created: Option<&mut Vec<PathBuf>>,
    ) -> Result<Self, DeliveryError> {
        let (mut inner, _) = sys::Dir::open_root(&root.path, root.identity)?;
        if dir == root.path {
            return Ok(Self { inner });
        }
        for name in names_below(&root.path, dir)? {
            inner = inner.child(name, created.as_deref_mut())?;
        }
        Ok(Self { inner })
    }

    /// The directory holding `path` (below `root`), and `path`'s name in it.
    pub fn parent_of(
        root: &Root,
        path: &Path,
        created: Option<&mut Vec<PathBuf>>,
    ) -> Result<(Self, OsString), DeliveryError> {
        let names = names_below(&root.path, path)?;
        let name = names[names.len() - 1].to_os_string();
        let parent = path.parent().unwrap_or(&root.path);
        Ok((Self::open(root, parent, created)?, name))
    }

    /// [`Self::parent_of`] without creating anything, or `None` when a
    /// directory on the way does not exist (so neither does `path`).
    pub fn existing_parent_of(
        root: &Root,
        path: &Path,
    ) -> Result<Option<(Self, OsString)>, DeliveryError> {
        match Self::parent_of(root, path, None) {
            Ok(found) => Ok(Some(found)),
            Err(error) if is_not_found(&error) => Ok(None),
            Err(error) => Err(error),
        }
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

    /// Open the existing regular file `name` here for reading only, or
    /// `None` when it does not exist.
    pub fn open_existing_read_only(&self, name: &OsStr) -> Result<Option<File>, DeliveryError> {
        self.inner.open_existing(name)
    }

    /// Read the existing regular file `name` here before it is replaced
    /// ([`Self::replace`]) or removed, or `None` when it does not exist. It
    /// is opened without following a symbolic link and read only through
    /// that descriptor. A symbolic link, anything but a regular file, a file
    /// with more than one hard link ([`DeliveryError::HardLinked`]) and a
    /// file the current user does not own ([`DeliveryError::NotOwned`]) are
    /// refused and left as they are.
    pub fn read_for_rewrite(&self, name: &OsStr) -> Result<Option<ExistingFile>, DeliveryError> {
        self.read_for_rewrite_owned_by(name, sys::current_uid())
    }

    /// [`Self::read_for_rewrite`], with the file required to belong to the
    /// user `owner`: the current user's id there, another one in a test,
    /// which cannot give a file another owner. `None` checks no owner, on a
    /// system without file owners.
    fn read_for_rewrite_owned_by(
        &self,
        name: &OsStr,
        owner: Option<u32>,
    ) -> Result<Option<ExistingFile>, DeliveryError> {
        let Some(mut file) = self.inner.open_existing(name)? else {
            return Ok(None);
        };
        let path = self.path().join(name);
        // `fstat(2)` on the descriptor just opened: what is read below is
        // this file, whatever is under the name by then.
        let metadata = file.metadata().map_err(|error| io_error(path.clone(), error))?;
        if sys::has_other_names(&metadata) {
            return Err(DeliveryError::HardLinked { path });
        }
        if let Some(owner) = owner {
            if sys::owner_of(&metadata) != Some(owner) {
                return Err(DeliveryError::NotOwned { path });
            }
        }
        let mut contents = Vec::new();
        file.read_to_end(&mut contents).map_err(|error| io_error(path, error))?;
        Ok(Some(ExistingFile {
            contents,
            permissions: metadata.permissions(),
        }))
    }

    /// Replace the file `name` here with a new file holding `contents`, with
    /// the read, write and execute bits of `permissions` (never the
    /// set-user-ID, set-group-ID or sticky bit): the new file is created
    /// exclusively under a temporary name in this directory and renamed over
    /// `name`, so nothing is written through the file that was there. The
    /// temporary file is removed again on any error.
    pub fn replace(
        &self,
        name: &OsStr,
        contents: &[u8],
        permissions: &Permissions,
    ) -> Result<(), DeliveryError> {
        let mut temporary = OsString::from(".");
        temporary.push(name);
        temporary.push(format!(".ah-{}.tmp", uuid::Uuid::new_v4().simple()));
        self.inner.replace(name, &temporary, contents, permissions)
    }

    /// Remove the file `name` here. A missing file is not an error; a
    /// symbolic link in its place, or a file with more than one hard link,
    /// is refused and left.
    pub fn remove_file(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.remove_file(name, None)
    }

    /// Remove the file `name` here only while it is the file delivery
    /// created, `created` ([`FileIdentity::of`]): what is under the name is
    /// examined without following a symbolic link (`fstatat(2)` with
    /// `AT_SYMLINK_NOFOLLOW`), and a different file is left where it is and
    /// refused ([`DeliveryError::NotDeliveredFile`]). Otherwise as
    /// [`Self::remove_file`].
    pub fn remove_created_file(
        &self,
        name: &OsStr,
        created: FileIdentity,
    ) -> Result<(), DeliveryError> {
        self.inner.remove_file(name, Some(created.0))
    }

    /// Remove the directory `name` here when it is empty. A missing or
    /// non-empty directory is not an error and stays; a symbolic link in its
    /// place is refused and left.
    pub fn remove_empty_dir(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.remove_empty_dir(name)
    }

    /// Remove the directory `name` here with everything in it. A missing
    /// directory is not an error; a symbolic link in its place is refused
    /// and left. See [`remove_tree`].
    pub fn remove_tree(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.remove_tree(name)
    }

    /// Hold an exclusive lock on this directory until the returned guard is
    /// dropped, waiting at most `wait` for another holder to release it
    /// ([`DeliveryError::Busy`] after that). Every reader-and-rewriter of a
    /// file in this directory that takes the lock first sees the others'
    /// changes: the lock is on the directory, which stays the same while a
    /// file in it is replaced by a rename.
    pub fn lock(&self, wait: Duration) -> Result<DirLock<'_>, DeliveryError> {
        self.inner.lock(wait)?;
        Ok(DirLock { dir: self })
    }

    /// What the entry `name` here is, as `fstatat(2)` with
    /// `AT_SYMLINK_NOFOLLOW` sees it, and, for a regular file, whether it has
    /// another name (a hard link) besides this one (`false` for anything
    /// else); `None` when there is no such entry or it cannot be examined.
    #[cfg(unix)]
    pub fn entry(&self, name: &OsStr) -> Result<Option<(EntryKind, bool)>, DeliveryError> {
        self.inner.entry(name)
    }

    /// Remove the name `name` here when it is not a directory
    /// (`unlinkat(2)` without `AT_REMOVEDIR`): a symbolic link itself, never
    /// what it names, or one name of a file, its other names left. A missing
    /// name is not an error; a directory is refused and left.
    #[cfg(unix)]
    pub fn unlink(&self, name: &OsStr) -> Result<(), DeliveryError> {
        self.inner.unlink(name)
    }

    /// The entries here (without `.` and `..`), each with what it is as
    /// `fstatat(2)` with `AT_SYMLINK_NOFOLLOW` sees it.
    #[cfg(unix)]
    pub fn entries(&self) -> Result<Vec<(OsString, EntryKind)>, DeliveryError> {
        self.inner.entries()
    }

    /// Move the entry `name` here, whatever it is, to the same name in the
    /// directory `to` (a rename between the two descriptors that refuses to
    /// replace), unless `to` already has an entry by that name: then nothing
    /// moves and the answer is `false`. A symbolic link is moved as the link
    /// itself, and nothing is followed on either side. Where the system has
    /// no rename that refuses to replace, nothing moves and the error is of
    /// kind `Unsupported`.
    #[cfg(unix)]
    pub fn move_entry(&self, name: &OsStr, to: &Dir) -> Result<bool, DeliveryError> {
        self.inner.move_entry(name, &to.inner)
    }
}

/// An exclusive lock on a [`Dir`], released when it is dropped (and, should
/// the process end first, by the system).
#[derive(Debug)]
#[must_use = "the lock is released as soon as the guard is dropped"]
pub struct DirLock<'d> {
    dir: &'d Dir,
}

impl Drop for DirLock<'_> {
    fn drop(&mut self) {
        self.dir.inner.unlock();
    }
}

/// Remove the directory `path` below `root` and everything in it, without
/// leaving the directory: each directory inside is opened from the one
/// above it without following a symbolic link, emptied, then removed by its
/// name there; every other entry, a symbolic link included, is removed by
/// its name and never followed (`unlinkat(2)`). A symbolic link in `path`'s
/// own place, or on the way to it, is refused and left, as is a root that
/// is not the planned one. A missing directory is not an error.
///
/// A file in the directory with other hard links is removed like any other
/// entry: the directory is delivery's as a whole, so its names go with it,
/// and removing one leaves the file's other names and its contents as they
/// are. This differs from [`Dir::remove_file`], which removes a single file
/// delivery put in a directory it shares and leaves one with other names.
pub fn remove_tree(root: &Root, path: &Path) -> Result<(), DeliveryError> {
    match Dir::existing_parent_of(root, path)? {
        Some((parent, name)) => parent.remove_tree(&name),
        None => Ok(()),
    }
}

/// Create the new file `path` below `root`, creating the directories missing
/// on the way and recording each in `created` (outermost first).
pub fn create_file(
    root: &Root,
    path: &Path,
    created: &mut Vec<PathBuf>,
) -> Result<File, DeliveryError> {
    let (dir, name) = Dir::parent_of(root, path, Some(created))?;
    dir.create_file(&name)
}

/// Create the new directory `path` below `root`, whose parent must exist.
pub fn create_dir(root: &Root, path: &Path) -> Result<(), DeliveryError> {
    let (dir, name) = Dir::parent_of(root, path, None)?;
    dir.create_dir(&name)
}

/// The longest pause between two attempts to take a [`Dir::lock`].
#[cfg(unix)]
const LOCK_POLL_MAX: Duration = Duration::from_millis(20);

/// Try `try_lock` until it succeeds or `wait` has passed, pausing briefly
/// (from 1 ms, doubling up to [`LOCK_POLL_MAX`]) between attempts.
/// `try_lock` answers `Ok(true)` when it took the lock and `Ok(false)` when
/// another holder has it. `path` names the locked directory in the error.
#[cfg(unix)]
fn wait_for_lock(
    path: &Path,
    wait: Duration,
    mut try_lock: impl FnMut() -> std::io::Result<bool>,
) -> Result<(), DeliveryError> {
    let start = std::time::Instant::now();
    let mut pause = Duration::from_millis(1);
    loop {
        if try_lock().map_err(|error| io_error(path.to_path_buf(), error))? {
            return Ok(());
        }
        let waited = start.elapsed();
        if waited >= wait {
            return Err(DeliveryError::Busy {
                path: path.to_path_buf(),
                waited,
            });
        }
        std::thread::sleep(pause.min(wait - waited));
        pause = (pause * 2).min(LOCK_POLL_MAX);
    }
}

/// Whether `error` is one of the walk's refusals: a symbolic link, a root
/// that is not the planned one, a file with more than one hard link, a file
/// that is not the one delivery created, something that is not a regular
/// file, or a file another user owns.
pub fn is_refusal(error: &DeliveryError) -> bool {
    matches!(
        error,
        DeliveryError::SymbolicLink { .. }
            | DeliveryError::NotPlannedRoot { .. }
            | DeliveryError::HardLinked { .. }
            | DeliveryError::NotDeliveredFile { .. }
            | DeliveryError::NotRegularFile { .. }
            | DeliveryError::NotOwned { .. }
    )
}

/// Whether `error` says something on the way does not exist.
pub fn is_not_found(error: &DeliveryError) -> bool {
    matches!(error, DeliveryError::Io { source, .. } if source.kind() == std::io::ErrorKind::NotFound)
}

/// The mode [`Dir::replace`] gives the file that replaces one with `mode`:
/// its read, write and execute bits for the owner, the group and others
/// only. A rewritten file never gains, or keeps, the set-user-ID,
/// set-group-ID or sticky bit (`chmod(2)`,
/// <https://pubs.opengroup.org/onlinepubs/9799919799/functions/chmod.html>).
#[cfg(unix)]
fn rewrite_mode(mode: u32) -> u32 {
    mode & 0o777
}

fn io_error(path: PathBuf, source: std::io::Error) -> DeliveryError {
    DeliveryError::Io { path, source }
}

fn not_regular(path: PathBuf) -> DeliveryError {
    DeliveryError::NotRegularFile { path }
}

#[cfg(unix)]
mod sys {
    //! The descriptor walk.
    use std::ffi::{CStr, CString, OsStr};
    use std::fs::{File, Metadata, Permissions};
    use std::io::Write as _;
    use std::os::fd::{
        AsFd as _, AsRawFd as _, BorrowedFd, FromRawFd as _, IntoRawFd as _, OwnedFd,
    };
    use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
    use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
    use std::path::{Path, PathBuf};

    use super::{DeliveryError, EntryKind, io_error, not_regular};

    /// A directory's or a file's identity: its device and inode numbers.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Identity {
        dev: u64,
        ino: u64,
    }

    impl Identity {
        pub fn from_parts(dev: u64, ino: u64) -> Self {
            Self { dev, ino }
        }

        pub fn parts(self) -> (u64, u64) {
            (self.dev, self.ino)
        }

        fn of(metadata: &Metadata) -> Self {
            Self {
                dev: metadata.dev(),
                ino: metadata.ino(),
            }
        }

        /// The identity `fstatat(2)` reported in `stat`, in the same units
        /// as [`Self::of`]: `MetadataExt::dev` and `ino` widen `st_dev` and
        /// `st_ino` to `u64` the same way. Their C types differ between
        /// systems (`st_dev` is a signed 32-bit `dev_t` on macOS and a `u64`
        /// on Linux), so a cast is needed on some and redundant on others.
        #[allow(clippy::unnecessary_cast)]
        fn of_stat(stat: &libc::stat) -> Self {
            Self {
                dev: stat.st_dev as u64,
                ino: stat.st_ino as u64,
            }
        }
    }

    /// A file's identity.
    pub type FileId = Identity;

    /// The identity of the file `metadata` describes.
    pub fn file_id(metadata: &Metadata) -> FileId {
        Identity::of(metadata)
    }

    /// The identity of the directory at `path` (not followed when it is a
    /// symbolic link), or `None` when there is none.
    pub fn identity_of(path: &Path) -> Option<Identity> {
        std::fs::symlink_metadata(path)
            .ok()
            .filter(Metadata::is_dir)
            .map(|metadata| Identity::of(&metadata))
    }

    /// Whether a file has a hard link other than the name it was opened by.
    pub fn has_other_names(metadata: &Metadata) -> bool {
        metadata.nlink() > 1
    }

    /// The real user id of this process (`getuid(2)`).
    pub fn current_uid() -> Option<u32> {
        // SAFETY: `getuid` takes no arguments and cannot fail.
        Some(unsafe { libc::getuid() })
    }

    /// The owner of the file `metadata` describes (`st_uid`).
    pub fn owner_of(metadata: &Metadata) -> Option<u32> {
        Some(metadata.uid())
    }

    /// Whether `stat` describes a regular file.
    fn is_regular(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFREG
    }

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

    /// `openat(2)` of `name` in the directory `dir`, never following a
    /// symbolic link in `name`'s place.
    fn openat_in(dir: BorrowedFd<'_>, name: &CStr, flags: libc::c_int) -> std::io::Result<OwnedFd> {
        // SAFETY: `dir` is an open directory descriptor and `name` a valid
        // NUL-terminated string; the mode is read only with `O_CREAT`.
        owned(unsafe {
            libc::openat(
                dir.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_CLOEXEC | libc::O_NOFOLLOW,
                0o666 as libc::c_uint,
            )
        })
    }

    /// `name` in the directory `dir` as `fstatat(AT_SYMLINK_NOFOLLOW)` sees
    /// it, or `None` when it cannot be examined.
    fn stat_in(dir: BorrowedFd<'_>, name: &CStr) -> Option<libc::stat> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `stat` is a writable buffer of the right type, the
        // descriptor is open and `name` is NUL-terminated.
        let result = unsafe {
            libc::fstatat(
                dir.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        // SAFETY: `fstatat` succeeded, so it filled `stat`.
        (result == 0).then(|| unsafe { stat.assume_init() })
    }

    /// What `stat` describes.
    fn entry_kind(stat: &libc::stat) -> EntryKind {
        if is_symlink(stat) {
            EntryKind::SymbolicLink
        } else if is_dir(stat) {
            EntryKind::Directory
        } else if is_regular(stat) {
            EntryKind::File
        } else {
            EntryKind::Other
        }
    }

    /// Whether `stat` describes a directory.
    fn is_dir(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFDIR
    }

    /// Whether `stat` describes a symbolic link.
    fn is_symlink(stat: &libc::stat) -> bool {
        stat.st_mode & libc::S_IFMT == libc::S_IFLNK
    }

    /// Rename `name` in `from` to the same name in `to`, failing with
    /// `AlreadyExists` rather than replacing an entry `to` has under that
    /// name: `renameat2(2)` with `RENAME_NOREPLACE` on Linux,
    /// `renameatx_np(2)` with `RENAME_EXCL` on macOS.
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    fn rename_no_replace(
        from: BorrowedFd<'_>,
        name: &CStr,
        to: BorrowedFd<'_>,
    ) -> std::io::Result<()> {
        // SAFETY: both descriptors are open and the name is NUL-terminated.
        check(unsafe {
            libc::renameat2(
                from.as_raw_fd(),
                name.as_ptr(),
                to.as_raw_fd(),
                name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        })
    }

    #[cfg(target_os = "macos")]
    fn rename_no_replace(
        from: BorrowedFd<'_>,
        name: &CStr,
        to: BorrowedFd<'_>,
    ) -> std::io::Result<()> {
        // SAFETY: both descriptors are open and the name is NUL-terminated.
        check(unsafe {
            libc::renameatx_np(
                from.as_raw_fd(),
                name.as_ptr(),
                to.as_raw_fd(),
                name.as_ptr(),
                libc::RENAME_EXCL,
            )
        })
    }

    /// Elsewhere there is no rename that refuses to replace: nothing moves.
    #[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
    fn rename_no_replace(
        _from: BorrowedFd<'_>,
        _name: &CStr,
        _to: BorrowedFd<'_>,
    ) -> std::io::Result<()> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "this system has no rename that refuses to replace an entry",
        ))
    }

    /// `unlinkat(2)` of `name` in the directory `dir`; it removes a symbolic
    /// link itself, never what it points to.
    fn unlinkat_in(dir: BorrowedFd<'_>, name: &CStr, flags: libc::c_int) -> std::io::Result<()> {
        // SAFETY: the descriptor is open and `name` is NUL-terminated.
        check(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) })
    }

    /// The error for a failed step at `name` in the directory `dir`, reached
    /// as `path`: a refusal when a symbolic link is there, otherwise the
    /// system's error.
    fn refusal_in(
        dir: BorrowedFd<'_>,
        path: PathBuf,
        name: &CStr,
        source: std::io::Error,
    ) -> DeliveryError {
        if stat_in(dir, name).is_some_and(|stat| is_symlink(&stat)) {
            DeliveryError::SymbolicLink { path }
        } else {
            io_error(path, source)
        }
    }

    /// The names in the directory `dir`, without `.` and `..`.
    ///
    /// The listing reads a duplicate of the directory's descriptor
    /// (`fdopendir(3)` takes ownership of the one it is given). The end of
    /// the stream and a read error look alike to `readdir(3)`; a listing cut
    /// short leaves an entry behind, and removing the directory then fails
    /// as not empty, so the error still surfaces.
    fn names_in(dir: BorrowedFd<'_>) -> std::io::Result<Vec<CString>> {
        let duplicate = dir.try_clone_to_owned()?;
        // SAFETY: `duplicate` is an open directory descriptor; on success
        // the stream owns it and `closedir` closes it.
        let stream = unsafe { libc::fdopendir(duplicate.as_raw_fd()) };
        if stream.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        let _owned_by_stream = duplicate.into_raw_fd();
        // SAFETY: `stream` is a valid directory stream. The duplicate shares
        // its offset with `dir`, so start from the beginning.
        unsafe { libc::rewinddir(stream) };
        let mut names = Vec::new();
        loop {
            // SAFETY: `stream` is valid until `closedir` below.
            let entry = unsafe { libc::readdir(stream) };
            if entry.is_null() {
                break;
            }
            // SAFETY: `readdir` returned a valid entry whose `d_name` is
            // NUL-terminated; it is copied before the next call.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if !matches!(name.to_bytes(), b"." | b"..") {
                names.push(name.to_owned());
            }
        }
        // SAFETY: `stream` is valid and closed exactly once.
        unsafe { libc::closedir(stream) };
        Ok(names)
    }

    /// The most directories below the one [`Dir::empty`] empties that it
    /// keeps open at once. Removing a tree needs the directory above each
    /// level once that level is empty; on the way down, the levels above the
    /// deepest `OPEN_LEVELS` are closed, and on the way back up each is
    /// opened again from the level below it ([`Dir::open_above`]). So a
    /// removal holds at most `OPEN_LEVELS + 1` descriptors below the
    /// directory however deep the tree is, well under the smallest common
    /// per-process limit (256, macOS's default), and a tree no deeper than
    /// `OPEN_LEVELS` is removed with no directory opened twice.
    const OPEN_LEVELS: usize = 64;

    /// One directory on the way down from the directory [`Dir::empty`]
    /// empties.
    struct Level {
        /// Its name in the directory above it.
        name: CString,
        /// Its identity when it was first opened: opened again from the
        /// level below it ([`Dir::open_above`]), it must still be this
        /// directory.
        identity: Identity,
        /// The directory while it is open: on the way down, while it is one
        /// of the [`OPEN_LEVELS`] deepest levels.
        dir: Option<File>,
        /// The names in it still to be removed.
        pending: Vec<CString>,
    }

    /// A [`DeliveryError::Io`] at `path` for an internal state that should
    /// not occur.
    fn not_open(path: PathBuf) -> DeliveryError {
        io_error(
            path,
            std::io::Error::other("a directory being removed is not open"),
        )
    }

    impl Dir {
        /// Open the root `root` without following a symbolic link in its
        /// place (its ancestors are resolved by the system), and check it
        /// against `expected` when given; its identity on success.
        pub fn open_root(
            root: &Path,
            expected: Option<Identity>,
        ) -> Result<(Self, Option<Identity>), DeliveryError> {
            let c_root = c_name(root.as_os_str(), root)?;
            // SAFETY: `c_root` is a valid NUL-terminated string for the call.
            let opened = owned(unsafe {
                libc::open(
                    c_root.as_ptr(),
                    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            });
            let fd = match opened {
                Ok(fd) => fd,
                Err(source) => {
                    let is_link = std::fs::symlink_metadata(root)
                        .is_ok_and(|metadata| metadata.file_type().is_symlink());
                    return Err(if is_link {
                        DeliveryError::SymbolicLink {
                            path: root.to_path_buf(),
                        }
                    } else {
                        io_error(root.to_path_buf(), source)
                    });
                }
            };
            let file = File::from(fd);
            let identity = Identity::of(
                &file.metadata().map_err(|error| io_error(root.to_path_buf(), error))?,
            );
            if expected.is_some_and(|expected| expected != identity) {
                return Err(DeliveryError::NotPlannedRoot {
                    path: root.to_path_buf(),
                });
            }
            Ok((
                Self {
                    fd: OwnedFd::from(file),
                    path: root.to_path_buf(),
                },
                Some(identity),
            ))
        }

        pub fn path(&self) -> &Path {
            &self.path
        }

        fn openat(&self, name: &CString, flags: libc::c_int) -> std::io::Result<OwnedFd> {
            openat_in(self.fd.as_fd(), name, flags)
        }

        /// `name` here as `fstatat(AT_SYMLINK_NOFOLLOW)` sees it, or `None`
        /// when it cannot be examined.
        fn stat_at(&self, name: &CString) -> Option<libc::stat> {
            stat_in(self.fd.as_fd(), name)
        }

        /// The error for a failed step at `name`: a refusal when a symbolic
        /// link is there, otherwise the system's error.
        fn refusal(&self, name: &CString, os: &OsStr, source: std::io::Error) -> DeliveryError {
            refusal_in(self.fd.as_fd(), self.path.join(os), name, source)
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

        pub fn open_existing(&self, name: &OsStr) -> Result<Option<File>, DeliveryError> {
            let c = c_name(name, &self.path)?;
            // What is under the name first (`fstatat(2)`, not followed): a
            // directory, device, FIFO or socket is refused without being
            // opened. A symbolic link is left to the open, which refuses it
            // (`O_NOFOLLOW`); so is a name that changes after this look.
            if let Some(stat) = self.stat_at(&c) {
                if !is_regular(&stat) && !is_symlink(&stat) {
                    return Err(not_regular(self.path.join(name)));
                }
            }
            // `O_NONBLOCK`: a FIFO in the file's place must not block the
            // open; it is refused below as not a regular file.
            match self.openat(&c, libc::O_RDONLY | libc::O_NONBLOCK) {
                Ok(fd) => Ok(Some(self.regular(name, File::from(fd))?)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(self.refusal(&c, name, error)),
            }
        }

        pub fn replace(
            &self,
            name: &OsStr,
            temporary: &OsStr,
            contents: &[u8],
            permissions: &Permissions,
        ) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            let c_temporary = c_name(temporary, &self.path)?;
            let mut file = self
                .openat(&c_temporary, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)
                .map(File::from)
                .map_err(|error| self.refusal(&c_temporary, temporary, error))?;
            // Only the read, write and execute bits are carried over
            // (`fchmod(2)`); set-user-ID, set-group-ID and sticky are not.
            let mode = Permissions::from_mode(super::rewrite_mode(permissions.mode()));
            let written = file
                .set_permissions(mode)
                .and_then(|()| file.write_all(contents))
                .map_err(|error| io_error(self.path.join(temporary), error))
                .and_then(|()| {
                    // SAFETY: the descriptor is open and both names are
                    // NUL-terminated.
                    check(unsafe {
                        libc::renameat(
                            self.fd.as_raw_fd(),
                            c_temporary.as_ptr(),
                            self.fd.as_raw_fd(),
                            c.as_ptr(),
                        )
                    })
                    .map_err(|error| io_error(self.path.join(name), error))
                });
            if written.is_err() {
                let _ignored = self.unlinkat(&c_temporary, 0);
            }
            written
        }

        pub fn entry(&self, name: &OsStr) -> Result<Option<(EntryKind, bool)>, DeliveryError> {
            let c = c_name(name, &self.path)?;
            Ok(stat_in(self.fd.as_fd(), &c)
                .map(|stat| (entry_kind(&stat), is_regular(&stat) && stat.st_nlink > 1)))
        }

        pub fn unlink(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            match self.unlinkat(&c, 0) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error(self.path.join(name), error)),
            }
        }

        pub fn entries(&self) -> Result<Vec<(std::ffi::OsString, EntryKind)>, DeliveryError> {
            let names =
                names_in(self.fd.as_fd()).map_err(|error| io_error(self.path.clone(), error))?;
            Ok(names
                .into_iter()
                .map(|name| {
                    let kind = stat_in(self.fd.as_fd(), &name)
                        .map_or(EntryKind::Other, |stat| entry_kind(&stat));
                    (std::ffi::OsString::from_vec(name.into_bytes()), kind)
                })
                .collect())
        }

        pub fn move_entry(&self, name: &OsStr, to: &Self) -> Result<bool, DeliveryError> {
            let c = c_name(name, &self.path)?;
            if stat_in(to.fd.as_fd(), &c).is_some() {
                return Ok(false);
            }
            match rename_no_replace(self.fd.as_fd(), &c, to.fd.as_fd()) {
                Ok(()) => Ok(true),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
                Err(error) => Err(io_error(to.path.join(name), error)),
            }
        }

        fn unlinkat(&self, name: &CString, flags: libc::c_int) -> std::io::Result<()> {
            unlinkat_in(self.fd.as_fd(), name, flags)
        }

        /// Remove `name` here; when `created` is given, only while `name`
        /// is still that file.
        pub fn remove_file(
            &self,
            name: &OsStr,
            created: Option<FileId>,
        ) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            // `unlinkat` would remove a link itself without following it;
            // delivery leaves one, because it did not create it. A file with
            // another name is someone else's too, and so is a file other
            // than the one delivery created.
            if let Some(stat) = self.stat_at(&c) {
                let path = self.path.join(name);
                if is_symlink(&stat) {
                    return Err(DeliveryError::SymbolicLink { path });
                }
                if stat.st_mode & libc::S_IFMT == libc::S_IFREG && stat.st_nlink > 1 {
                    return Err(DeliveryError::HardLinked { path });
                }
                if created.is_some_and(|created| created != Identity::of_stat(&stat)) {
                    return Err(DeliveryError::NotDeliveredFile { path });
                }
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

        /// The directory `name` here, opened without following a symbolic
        /// link in its place.
        fn subdir(&self, c: &CString, name: &OsStr) -> Result<Self, DeliveryError> {
            let fd = self
                .openat(c, libc::O_RDONLY | libc::O_DIRECTORY)
                .map_err(|error| self.refusal(c, name, error))?;
            Ok(Self {
                fd,
                path: self.path.join(name),
            })
        }

        /// The path of the directory `levels` lead to from this one, or of
        /// `name` in it, for an error.
        fn path_below(&self, levels: &[Level], name: Option<&CStr>) -> PathBuf {
            let mut path = self.path.clone();
            for name in levels.iter().map(|level| level.name.as_c_str()).chain(name) {
                path.push(OsStr::from_bytes(name.to_bytes()));
            }
            path
        }

        /// The open directory `levels` lead to from this one: this one, or
        /// the deepest level.
        fn deepest<'d>(&'d self, levels: &'d [Level]) -> Result<BorrowedFd<'d>, DeliveryError> {
            match levels.last() {
                None => Ok(self.fd.as_fd()),
                Some(Level { dir: Some(dir), .. }) => Ok(dir.as_fd()),
                Some(Level { dir: None, .. }) => Err(not_open(self.path_below(levels, None))),
            }
        }

        /// Open the directory above `done`, the deepest level just emptied,
        /// when it was closed on the way down: by `..` from `done`, which is
        /// still open. `..` is never a symbolic link, and the directory found
        /// there must be the one `done` was first opened from; anything else
        /// is an error and nothing more is removed. Going up this way costs
        /// one open per level whatever the depth, where opening each level
        /// again by name from the top would cost one per level above it.
        fn open_above(&self, levels: &mut [Level], done: &Level) -> Result<(), DeliveryError> {
            let Some((above, rest)) = levels.split_last_mut() else {
                // This directory is above every level, and stays open.
                return Ok(());
            };
            if above.dir.is_some() {
                return Ok(());
            }
            let path = || self.path_below(rest, Some(&above.name));
            let Some(child) = &done.dir else {
                return Err(not_open(path()));
            };
            let dir = File::from(
                openat_in(child.as_fd(), c"..", libc::O_RDONLY | libc::O_DIRECTORY)
                    .map_err(|error| io_error(path(), error))?,
            );
            let metadata = dir.metadata().map_err(|error| io_error(path(), error))?;
            if Identity::of(&metadata) != above.identity {
                return Err(io_error(
                    path(),
                    std::io::Error::other(
                        "it is no longer the directory found there when its removal began",
                    ),
                ));
            }
            above.dir = Some(dir);
            Ok(())
        }

        /// Remove everything in this directory, one entry at a time and
        /// without recursion, so that the depth of the tree is bounded by
        /// nothing but the filesystem: a directory is opened from the one
        /// holding it without following a link, emptied and then removed by
        /// its name there; any other entry, a symbolic link included, is
        /// removed by its name, never followed. At most
        /// [`OPEN_LEVELS`]` + 1` directories below this one are open at once. See
        /// [`super::remove_tree`] for files with other hard links.
        fn empty(&self) -> Result<(), DeliveryError> {
            let mut pending_here =
                names_in(self.fd.as_fd()).map_err(|error| io_error(self.path.clone(), error))?;
            let mut levels: Vec<Level> = Vec::new();
            loop {
                let next = match levels.last_mut() {
                    Some(level) => level.pending.pop(),
                    None => pending_here.pop(),
                };
                let Some(name) = next else {
                    // The deepest directory is empty: remove it from the one
                    // above it, opened again first when it was closed.
                    let Some(done) = levels.pop() else {
                        return Ok(());
                    };
                    self.open_above(&mut levels, &done)?;
                    // Close it before it is removed.
                    let Level { name, dir, .. } = done;
                    drop(dir);
                    unlinkat_in(self.deepest(&levels)?, &name, libc::AT_REMOVEDIR)
                        .map_err(|error| io_error(self.path_below(&levels, Some(&name)), error))?;
                    continue;
                };
                let here = self.deepest(&levels)?;
                let Some(stat) = stat_in(here, &name) else {
                    // Gone already (or unreadable: removing the directory
                    // then reports it).
                    continue;
                };
                if is_dir(&stat) {
                    let path = || self.path_below(&levels, Some(&name));
                    let dir = File::from(
                        openat_in(here, &name, libc::O_RDONLY | libc::O_DIRECTORY)
                            .map_err(|error| refusal_in(here, path(), &name, error))?,
                    );
                    let identity =
                        Identity::of(&dir.metadata().map_err(|error| io_error(path(), error))?);
                    let pending = names_in(dir.as_fd()).map_err(|error| io_error(path(), error))?;
                    levels.push(Level {
                        name,
                        identity,
                        dir: Some(dir),
                        pending,
                    });
                    // Close the level that has just left the open window.
                    if let Some(far) = levels.len().checked_sub(OPEN_LEVELS + 1) {
                        levels[far].dir = None;
                    }
                } else {
                    match unlinkat_in(here, &name, 0) {
                        Ok(()) => {}
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(io_error(self.path_below(&levels, Some(&name)), error));
                        }
                    }
                }
            }
        }

        pub fn remove_tree(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let c = c_name(name, &self.path)?;
            let dir = match self.subdir(&c, name) {
                Ok(dir) => dir,
                Err(error) if super::is_not_found(&error) => return Ok(()),
                Err(error) => return Err(error),
            };
            dir.empty()?;
            drop(dir);
            match self.unlinkat(&c, libc::AT_REMOVEDIR) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(self.refusal(&c, name, error)),
            }
        }

        /// Take an exclusive `flock(2)` on this directory, waiting at most
        /// `wait`. The lock belongs to this descriptor (its open file
        /// description), so two openings of the directory exclude each
        /// other even within one process.
        pub fn lock(&self, wait: std::time::Duration) -> Result<(), DeliveryError> {
            super::wait_for_lock(&self.path, wait, || {
                // SAFETY: `self.fd` is an open descriptor.
                let result =
                    unsafe { libc::flock(self.fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
                if result == 0 {
                    return Ok(true);
                }
                let error = std::io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EWOULDBLOCK | libc::EINTR) => Ok(false),
                    _ => Err(error),
                }
            })
        }

        /// Release [`Self::lock`]. Closing the descriptor would release it
        /// too.
        pub fn unlock(&self) {
            // SAFETY: `self.fd` is an open descriptor.
            let _released = unsafe { libc::flock(self.fd.as_raw_fd(), libc::LOCK_UN) };
        }
    }
}

#[cfg(not(unix))]
mod sys {
    //! The same checks on paths: each component is examined with
    //! `symlink_metadata` before it is entered, and files are created with
    //! `create_new`, which never opens an existing file or link.
    use std::ffi::OsStr;
    use std::fs::{File, Metadata, OpenOptions, Permissions};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};

    use super::{DeliveryError, io_error, not_regular};

    /// A root's identity on this platform.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Identity {}

    pub fn identity_of(_path: &Path) -> Option<Identity> {
        None
    }

    pub fn has_other_names(_metadata: &Metadata) -> bool {
        false
    }

    /// No file owners are checked on this platform.
    pub fn current_uid() -> Option<u32> {
        None
    }

    pub fn owner_of(_metadata: &Metadata) -> Option<u32> {
        None
    }

    /// A file's identity: none is recorded on this platform.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct FileId;

    pub fn file_id(_metadata: &Metadata) -> FileId {
        FileId
    }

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
        pub fn open_root(
            root: &Path,
            _expected: Option<Identity>,
        ) -> Result<(Self, Option<Identity>), DeliveryError> {
            refuse_link(root)?;
            match std::fs::metadata(root) {
                Ok(metadata) if metadata.is_dir() => Ok((
                    Self {
                        path: root.to_path_buf(),
                    },
                    None,
                )),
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

        pub fn open_existing(&self, name: &OsStr) -> Result<Option<File>, DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            match OpenOptions::new().read(true).open(&path) {
                Ok(file) => {
                    let metadata =
                        file.metadata().map_err(|error| io_error(path.clone(), error))?;
                    if metadata.is_file() {
                        Ok(Some(file))
                    } else {
                        Err(not_regular(path))
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(io_error(path, error)),
            }
        }

        pub fn replace(
            &self,
            name: &OsStr,
            temporary: &OsStr,
            contents: &[u8],
            permissions: &Permissions,
        ) -> Result<(), DeliveryError> {
            let path = self.path.join(name);
            let temporary = self.path.join(temporary);
            refuse_link(&path)?;
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|error| io_error(temporary.clone(), error))?;
            let written = file
                .write_all(contents)
                .and_then(|()| file.set_permissions(permissions.clone()))
                .map_err(|error| io_error(temporary.clone(), error))
                .and_then(|()| {
                    drop(file);
                    std::fs::rename(&temporary, &path).map_err(|error| io_error(path, error))
                });
            if written.is_err() {
                let _ignored = std::fs::remove_file(&temporary);
            }
            written
        }

        pub fn remove_file(
            &self,
            name: &OsStr,
            _created: Option<FileId>,
        ) -> Result<(), DeliveryError> {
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
            match std::fs::read_dir(&path).map(|mut entries| entries.next().is_none()) {
                Ok(true) => std::fs::remove_dir(&path).map_err(|error| io_error(path, error)),
                Ok(false) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error(path, error)),
            }
        }

        pub fn remove_tree(&self, name: &OsStr) -> Result<(), DeliveryError> {
            let path = self.path.join(name);
            refuse_link(&path)?;
            match std::fs::remove_dir_all(&path) {
                Ok(()) => Ok(()),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(error) => Err(io_error(path, error)),
            }
        }

        pub fn lock(&self, _wait: std::time::Duration) -> Result<(), DeliveryError> {
            Ok(())
        }

        pub fn unlock(&self) {}
    }
}

#[cfg(all(test, unix))]
mod tests {
    //! The walk on a real filesystem in temporary directories; nothing is
    //! mocked.
    use super::*;
    use std::io::Write as _;
    use std::os::unix::fs::PermissionsExt as _;

    fn is_symbolic_link(error: &DeliveryError) -> bool {
        matches!(error, DeliveryError::SymbolicLink { .. })
    }

    /// SEC-899: a link below the root is never entered, whichever step meets
    /// it; the root's ancestors may be links, the root itself may not.
    #[test]
    fn the_walk_refuses_a_symbolic_link_below_the_root() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root_path.join("real")).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root_path.join("link")).unwrap();
        std::fs::write(outside.join("f"), b"outside").unwrap();
        std::os::unix::fs::symlink(outside.join("f"), root_path.join("real/f")).unwrap();
        let root = Root::planned(&root_path);

        let mut created = Vec::new();
        let refused = create_file(&root, &root_path.join("link/new/f"), &mut created).unwrap_err();
        assert!(is_symbolic_link(&refused), "{refused}");
        assert!(refused.to_string().contains("symbolic link"), "{refused}");
        assert!(created.is_empty());
        assert!(!outside.join("new").exists());

        let refused = create_file(&root, &root_path.join("real/f"), &mut created).unwrap_err();
        assert!(is_symbolic_link(&refused), "{refused}");
        let (dir, name) = Dir::parent_of(&root, &root_path.join("real/f"), None).unwrap();
        assert!(is_symbolic_link(
            &dir.open_existing_read_only(&name).unwrap_err()
        ));
        assert!(is_symbolic_link(&dir.read_for_rewrite(&name).unwrap_err()));
        assert!(is_symbolic_link(&dir.remove_file(&name).unwrap_err()));
        let root_dir = Dir::open(&root, &root_path, None).unwrap();
        assert!(is_symbolic_link(
            &root_dir.remove_empty_dir(OsStr::new("link")).unwrap_err()
        ));
        assert_eq!(std::fs::read(outside.join("f")).unwrap(), b"outside");
        assert!(root_path.join("real/f").symlink_metadata().unwrap().file_type().is_symlink());

        // A root below a linked ancestor is the caller's choice; a root that
        // is itself a link is refused.
        let via = tmp.path().join("via");
        std::os::unix::fs::symlink(&root_path, &via).unwrap();
        let below_link = Root::planned(via.join("real"));
        let mut file = create_file(&below_link, &via.join("real/a/b"), &mut created).unwrap();
        file.write_all(b"ok").unwrap();
        assert_eq!(created, vec![via.join("real/a")]);
        assert_eq!(std::fs::read(root_path.join("real/a/b")).unwrap(), b"ok");
        let refused = Root::planned(&via).pin().unwrap_err();
        assert!(is_symbolic_link(&refused), "{refused}");
    }

    /// SEC-899: a root is checked against the directory it named when it
    /// was planned; a root planned before it existed takes the identity it
    /// has when it is pinned.
    #[test]
    fn a_root_must_be_the_planned_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().join("root");
        std::fs::create_dir(&root_path).unwrap();
        let root = Root::planned(&root_path);
        assert!(root.identity.is_some());
        std::fs::rename(&root_path, tmp.path().join("moved")).unwrap();
        std::fs::create_dir(&root_path).unwrap();
        let refused = Dir::open(&root, &root_path, None).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::NotPlannedRoot { path } if *path == root_path),
            "{refused}"
        );
        assert!(refused.to_string().contains("is not the planned delivery root"));
        assert!(is_refusal(&refused));

        let later = tmp.path().join("later");
        let planned = Root::planned(&later);
        assert!(planned.identity.is_none());
        std::fs::create_dir(&later).unwrap();
        let pinned = planned.pin().unwrap();
        assert!(pinned.identity.is_some());
        Dir::open(&pinned, &later, None).unwrap();
        std::fs::remove_dir(&later).unwrap();
        std::fs::create_dir(&later).unwrap();
        assert!(matches!(
            Dir::open(&pinned, &later, None).unwrap_err(),
            DeliveryError::NotPlannedRoot { .. }
        ));
    }

    /// SEC-899: a rewrite replaces the file, keeping its permission bits, and
    /// leaves no temporary file; a file with another hard link is neither
    /// read for a rewrite nor removed.
    #[test]
    fn a_rewrite_replaces_the_file_and_hard_links_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::planned(tmp.path());
        let file = tmp.path().join("f");
        std::fs::write(&file, b"before").unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o640)).unwrap();
        let (dir, name) = Dir::parent_of(&root, &file, None).unwrap();
        let existing = dir.read_for_rewrite(&name).unwrap().unwrap();
        assert_eq!(existing.contents, b"before");
        dir.replace(&name, b"after", &existing.permissions).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"after");
        assert_eq!(
            std::fs::metadata(&file).unwrap().permissions().mode() & 0o7777,
            0o640
        );
        let names: Vec<_> =
            std::fs::read_dir(tmp.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(
            names,
            vec![OsString::from("f")],
            "no temporary file is left"
        );

        let other = tmp.path().join("other");
        std::fs::hard_link(&file, &other).unwrap();
        assert!(matches!(
            dir.read_for_rewrite(&name).unwrap_err(),
            DeliveryError::HardLinked { .. }
        ));
        let refused = dir.remove_file(&name).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::HardLinked { path } if *path == file),
            "{refused}"
        );
        assert!(refused.to_string().contains("has more than one hard link"));
        assert_eq!(std::fs::read(&other).unwrap(), b"after");
        assert!(file.exists());
    }

    /// SEC-899: a rewrite keeps only the read, write and execute bits: the
    /// set-user-ID bit (and the set-group-ID bit, where the system keeps it
    /// for the test's file) is not carried over.
    #[test]
    fn a_rewrite_drops_the_set_id_bits() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::planned(tmp.path());
        let file = tmp.path().join("f");
        std::fs::write(&file, b"before").unwrap();
        if std::fs::set_permissions(&file, Permissions::from_mode(0o6755)).is_err() {
            std::fs::set_permissions(&file, Permissions::from_mode(0o4755)).unwrap();
        }
        let mode_of = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o7777;
        assert_ne!(mode_of(&file) & 0o4000, 0, "the set-user-ID bit is set");
        let (dir, name) = Dir::parent_of(&root, &file, None).unwrap();
        let existing = dir.read_for_rewrite(&name).unwrap().unwrap();
        dir.replace(&name, b"after", &existing.permissions).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"after");
        assert_eq!(mode_of(&file), 0o755);
        assert_eq!(rewrite_mode(0o7755), 0o755);
        assert_eq!(rewrite_mode(0o100640), 0o640);
    }

    /// SEC-899: a file delivery created is removed only while it is that
    /// file; another file renamed over its name is left and refused, and a
    /// missing one is not an error.
    #[test]
    fn a_created_file_is_removed_only_while_it_is_that_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::planned(tmp.path());
        let dir = Dir::open(&root, tmp.path(), None).unwrap();
        let name = OsStr::new("x");
        let path = tmp.path().join("x");
        let created = dir.create_file(name).unwrap();
        let identity = FileIdentity::of(&created, &path).unwrap();
        drop(created);
        std::fs::write(tmp.path().join("y"), b"another").unwrap();
        std::fs::rename(tmp.path().join("y"), &path).unwrap();
        let refused = dir.remove_created_file(name, identity).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::NotDeliveredFile { path: at } if *at == path),
            "{refused}"
        );
        assert!(is_refusal(&refused));
        assert!(refused.to_string().contains("is not the file delivery created"));
        assert_eq!(std::fs::read(&path).unwrap(), b"another");

        // A symbolic link in its place is still reported as a link.
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink(tmp.path().join("elsewhere"), &path).unwrap();
        assert!(is_symbolic_link(
            &dir.remove_created_file(name, identity).unwrap_err()
        ));
        std::fs::remove_file(&path).unwrap();

        let mine = dir.create_file(name).unwrap();
        let identity = FileIdentity::of(&mine, &path).unwrap();
        drop(mine);
        std::fs::write(&path, b"written in place").unwrap();
        dir.remove_created_file(name, identity).unwrap();
        assert!(path.symlink_metadata().is_err());
        dir.remove_created_file(name, identity).unwrap();
    }

    /// SEC-899: a file is rewritten only while the current user owns it.
    /// A test cannot give a file another owner without privileges, so the
    /// owner the check requires is injected instead
    /// (`read_for_rewrite_owned_by` with another user id): the owner read
    /// from the descriptor is then not the required one, and the file is
    /// refused and left unchanged. Anything but a regular file is refused
    /// without being read.
    #[test]
    fn a_rewrite_needs_a_regular_file_the_user_owns() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::planned(tmp.path());
        let file = tmp.path().join("f");
        std::fs::write(&file, b"theirs").unwrap();
        let (dir, name) = Dir::parent_of(&root, &file, None).unwrap();
        let me = sys::current_uid().expect("a user id");

        assert_eq!(
            dir.read_for_rewrite(&name).unwrap().unwrap().contents,
            b"theirs"
        );
        let refused = dir.read_for_rewrite_owned_by(&name, Some(me.wrapping_add(1))).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::NotOwned { path } if *path == file),
            "{refused}"
        );
        assert!(is_refusal(&refused));
        assert!(refused.to_string().contains("is not owned by the current user"));
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");

        let subdir = tmp.path().join("d");
        std::fs::create_dir(&subdir).unwrap();
        let refused = dir.read_for_rewrite(OsStr::new("d")).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::NotRegularFile { path } if *path == subdir),
            "{refused}"
        );
        assert!(is_refusal(&refused));
        assert!(refused.to_string().contains("is not a regular file"));
        assert!(subdir.is_dir());
    }

    /// A file is created once, read and replaced through the directory;
    /// removal takes only a file or an empty directory.
    #[test]
    fn files_are_created_replaced_and_removed_through_the_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path();
        let root = Root::planned(root_path);
        let mut created = Vec::new();
        let dir = Dir::open(&root, &root_path.join("a/b"), Some(&mut created)).unwrap();
        assert_eq!(created, vec![root_path.join("a"), root_path.join("a/b")]);
        dir.create_file(OsStr::new("x")).unwrap().write_all(b"one").unwrap();
        assert!(
            dir.create_file(OsStr::new("x")).is_err(),
            "created exclusively"
        );
        let existing = dir.read_for_rewrite(OsStr::new("x")).unwrap().unwrap();
        assert_eq!(existing.contents, b"one");
        dir.replace(OsStr::new("x"), b"onetwo", &existing.permissions).unwrap();
        assert_eq!(std::fs::read(root_path.join("a/b/x")).unwrap(), b"onetwo");

        let top = Dir::open(&root, root_path, None).unwrap();
        top.remove_empty_dir(OsStr::new("a")).unwrap();
        assert!(
            root_path.join("a/b/x").exists(),
            "a non-empty directory stays"
        );
        dir.remove_file(OsStr::new("x")).unwrap();
        dir.remove_file(OsStr::new("x")).unwrap();
        assert!(dir.read_for_rewrite(OsStr::new("x")).unwrap().is_none());
        Dir::open(&root, &root_path.join("a"), None)
            .unwrap()
            .remove_empty_dir(OsStr::new("b"))
            .unwrap();
        assert!(!root_path.join("a/b").exists());
        let missing = Dir::open(&root, &root_path.join("a/b"), None).unwrap_err();
        assert!(is_not_found(&missing), "{missing}");
        assert!(create_file(&root, &root_path.join("../escape"), &mut created).is_err());
        assert!(create_file(&root, root_path, &mut created).is_err());
    }

    /// SEC-899: a tree is removed from the directory above it; a link
    /// inside it is removed itself, a link in its place is refused and left.
    #[test]
    fn a_tree_is_removed_without_following_a_link() {
        let tmp = tempfile::tempdir().unwrap();
        let root_path = tmp.path().join("root");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(root_path.join("tree/a/b")).unwrap();
        std::fs::create_dir_all(outside.join("d")).unwrap();
        std::fs::write(outside.join("d/f"), b"outside").unwrap();
        std::fs::write(root_path.join("tree/a/b/f"), b"inside").unwrap();
        std::os::unix::fs::symlink(outside.join("d"), root_path.join("tree/a/link")).unwrap();
        std::os::unix::fs::symlink(&outside, root_path.join("linked-tree")).unwrap();
        let root = Root::planned(&root_path);

        remove_tree(&root, &root_path.join("tree")).unwrap();
        assert!(root_path.join("tree").symlink_metadata().is_err());
        remove_tree(&root, &root_path.join("tree")).unwrap();
        let refused = remove_tree(&root, &root_path.join("linked-tree")).unwrap_err();
        assert!(is_symbolic_link(&refused), "{refused}");
        assert_eq!(std::fs::read(outside.join("d/f")).unwrap(), b"outside");
        assert!(root_path.join("linked-tree").symlink_metadata().is_ok());
    }

    /// SEC-899: a directory lock excludes another opening of the same
    /// directory, even in the same process, and is waited for only `wait`.
    #[test]
    fn a_directory_lock_is_exclusive_and_waited_for_a_bounded_time() {
        let tmp = tempfile::tempdir().unwrap();
        let root = Root::planned(tmp.path());
        let first = Dir::open(&root, tmp.path(), None).unwrap();
        let second = Dir::open(&root, tmp.path(), None).unwrap();
        let held = first.lock(Duration::from_millis(100)).unwrap();
        let wait = Duration::from_millis(100);
        let refused = second.lock(wait).unwrap_err();
        assert!(
            matches!(&refused, DeliveryError::Busy { path, waited } if path == tmp.path() && *waited >= wait),
            "{refused}"
        );
        drop(held);
        let _taken = second.lock(wait).unwrap();
    }

    /// An entry moves between two held directories as itself: a link moves
    /// as the link and is never followed, and an entry the destination has
    /// already is left on both sides.
    #[test]
    fn an_entry_moves_as_itself_and_never_over_another() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("home")).unwrap();
        let target = tmp.path().join("target");
        std::fs::create_dir_all(&target).unwrap();
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, "outside").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("home/link")).unwrap();
        std::fs::write(root.join("home/new"), "new").unwrap();
        std::fs::write(root.join("home/both"), "home's").unwrap();
        std::fs::write(target.join("both"), "target's").unwrap();

        let planned = Root::planned(&root);
        let home = Dir::open(&planned, &root.join("home"), None).unwrap();
        let mut entries = home.entries().unwrap();
        entries.sort();
        assert_eq!(
            entries,
            vec![
                (OsString::from("both"), EntryKind::File),
                (OsString::from("link"), EntryKind::SymbolicLink),
                (OsString::from("new"), EntryKind::File),
            ]
        );
        let to = Dir::open(&Root::planned(&target), &target, None).unwrap();
        assert!(home.move_entry(OsStr::new("link"), &to).unwrap());
        assert!(home.move_entry(OsStr::new("new"), &to).unwrap());
        assert!(!home.move_entry(OsStr::new("both"), &to).unwrap());
        assert_eq!(std::fs::read_link(target.join("link")).unwrap(), outside);
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "outside");
        assert_eq!(std::fs::read_to_string(target.join("new")).unwrap(), "new");
        assert_eq!(
            std::fs::read_to_string(target.join("both")).unwrap(),
            "target's"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("home/both")).unwrap(),
            "home's"
        );
    }

    /// An entry is examined without following a link, and a file with a
    /// second name says so; a name that is not a directory can be removed
    /// as itself.
    #[test]
    fn an_entry_is_examined_as_itself() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("dir")).unwrap();
        std::fs::write(root.join("one"), "one").unwrap();
        std::fs::write(root.join("two"), "two").unwrap();
        std::fs::hard_link(root.join("two"), root.join("two-again")).unwrap();
        std::os::unix::fs::symlink(root.join("dir"), root.join("link")).unwrap();

        let dir = Dir::open(&Root::planned(&root), &root, None).unwrap();
        let entry = |name: &str| dir.entry(OsStr::new(name)).unwrap();
        assert_eq!(entry("one"), Some((EntryKind::File, false)));
        assert_eq!(entry("two"), Some((EntryKind::File, true)));
        assert_eq!(entry("dir"), Some((EntryKind::Directory, false)));
        assert_eq!(entry("link"), Some((EntryKind::SymbolicLink, false)));
        assert_eq!(entry("missing"), None);

        dir.unlink(OsStr::new("link")).unwrap();
        assert!(std::fs::symlink_metadata(root.join("link")).is_err());
        assert!(
            root.join("dir").is_dir(),
            "a link goes, never what it names"
        );
        dir.unlink(OsStr::new("two-again")).unwrap();
        assert_eq!(entry("two"), Some((EntryKind::File, false)));
        assert!(dir.unlink(OsStr::new("dir")).is_err(), "a directory stays");
        dir.unlink(OsStr::new("missing")).unwrap();
    }
}
