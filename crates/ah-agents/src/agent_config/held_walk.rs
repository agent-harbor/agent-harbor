// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `delivery::confined` where there is no `openat` (Windows): the held walk.
//!
//! Win32 file calls take paths. A directory on the way that a link replaces
//! (a symbolic link or a junction) between a check and the call that relies
//! on it would carry the call outside the delivery root, and Windows has no
//! `openat` to resolve one name at a time in a directory held open. It has
//! sharing modes instead: a directory opened for reading without
//! `FILE_SHARE_DELETE` cannot be renamed or removed by anyone while the
//! handle is open, so no link can take its place. The held walk opens the
//! root by its path (as the Unix walk does), then each directory below it by
//! its path with `FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS`,
//! refuses a reparse point that names another place (a symbolic link, a
//! junction: `IsReparseTagNameSurrogate`, which is what `FileType::is_symlink`
//! reports on Windows), and keeps every directory held until the call that
//! relies on the path returns. Only the last name can change meanwhile, and
//! no call on it follows a link there:
//!
//! - the file is read through a handle opened with
//!   `FILE_FLAG_OPEN_REPARSE_POINT`, so a link at the name is seen as a link
//!   and refused;
//! - new contents go into a file created with `CREATE_NEW` (with
//!   `FILE_FLAG_OPEN_REPARSE_POINT`, a link at that name is an existing file
//!   and is not followed) at an unpredictable name next to it, and
//!   `MoveFileExW` with `MOVEFILE_REPLACE_EXISTING` (`std::fs::rename`)
//!   moves it over the name, which replaces a link standing there instead of
//!   writing through it;
//! - just before that, the name must still hold the file that was read (its
//!   volume serial number and file index), or the file is read again;
//! - a file created where none was is created at its own name with
//!   `CREATE_NEW`.
//!
//! The decisions here are written against [`Volume`], so tests run them on
//! any platform; [`Win32`] is the Windows implementation. What tests on
//! another platform cannot show is the sharing rule itself, which only
//! Windows enforces.
//!
//! Win32: <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew>
//! (`CREATE_NEW`, `FILE_FLAG_OPEN_REPARSE_POINT`, `FILE_FLAG_BACKUP_SEMANTICS`),
//! <https://learn.microsoft.com/en-us/windows/win32/fileio/creating-and-opening-files>
//! (sharing modes),
//! <https://learn.microsoft.com/en-us/windows/win32/api/winbase/nf-winbase-movefileexw>,
//! <https://learn.microsoft.com/en-us/windows/win32/fileio/reparse-point-tags>
//! (name surrogates),
//! <https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getfileinformationbyhandle>.

use std::ffi::{OsStr, OsString};
use std::fs::Permissions;
use std::io;
use std::path::{Path, PathBuf};

use super::delivery::{
    ATTEMPTS, Edit, PlantedLinks, RacePoint, Removal, anchor, kept_changing, race_point,
    temporary_name, through_a_link,
};

#[cfg(windows)]
pub(crate) use win32::Win32;

/// What stands at a name, the link itself rather than what it names.
#[derive(Debug)]
pub(crate) enum Entry<D, F> {
    /// Nothing.
    Missing,
    /// A symbolic link, a junction, or another reparse point that names
    /// another place.
    Link,
    /// A directory.
    Directory(D),
    /// Anything else: a regular file in particular.
    File(F),
}

/// A file's identity: the volume it is on and its index there (`st_dev` and
/// `st_ino` on Unix).
pub(crate) type FileId = (u64, u64);

/// A regular file as [`Volume::read`] found it.
#[derive(Debug)]
pub(crate) struct Contents {
    /// Its bytes.
    pub(crate) bytes: Vec<u8>,
    /// Its identity, from the handle it was read through.
    pub(crate) id: FileId,
    /// Its permissions, which its replacement gets.
    pub(crate) permissions: Permissions,
}

/// The file system calls of the held walk. None of them follows a link at
/// the last component of its path; each resolves the components before it,
/// which the walk holds.
pub(crate) trait Volume {
    /// A directory held open: while it is, nobody can rename or remove it.
    type Held;

    /// Hold the delivery root, by its path (a link there is followed, as
    /// the Unix walk follows one).
    fn hold_root(&self, root: &Path) -> io::Result<Self::Held>;

    /// Hold the directory at `path`.
    fn hold(&self, path: &Path) -> io::Result<Entry<Self::Held, ()>>;

    /// What stands at `path`.
    fn look(&self, path: &Path) -> io::Result<Entry<(), ()>>;

    /// Read the regular file at `path`.
    fn read(&self, path: &Path) -> io::Result<Entry<(), Contents>>;

    /// The identity of what stands at `path` (a link's own), or `None` when
    /// nothing does. An identity [`Volume::read`] returned is not given to
    /// another file while the walk runs: NTFS's file index carries a
    /// sequence number that changes each time its record is reused.
    fn identity(&self, path: &Path) -> io::Result<Option<FileId>>;

    /// Create the file `path`, write `contents` into it and sync them, with
    /// `permissions` when given. `AlreadyExists` when anything stands at
    /// `path`, a link included, which is not followed. A file left half
    /// written is removed again.
    fn create_new(
        &self,
        path: &Path,
        contents: &[u8],
        permissions: Option<&Permissions>,
    ) -> io::Result<()>;

    /// Move the file `from` over `to`, replacing what stands at `to` (a link
    /// there itself).
    fn replace(&self, from: &Path, to: &Path) -> io::Result<()>;

    /// Make the directory `path`.
    fn make_dir(&self, path: &Path) -> io::Result<()>;

    /// Remove the file `path`.
    fn remove_file(&self, path: &Path) -> io::Result<()>;

    /// Remove the link `path` itself, whatever it names.
    fn remove_link(&self, path: &Path) -> io::Result<()>;

    /// Remove the directory `path`, only while it is empty.
    fn remove_dir(&self, path: &Path) -> io::Result<()>;

    /// Remove the directory `path` and everything in it, following no link
    /// in it.
    fn remove_tree(&self, path: &Path) -> io::Result<()>;

    /// The name of the new file [`update`] writes next to `name` before
    /// moving it over `name`.
    fn temporary_name(&self, name: &OsStr) -> OsString {
        temporary_name(name)
    }
}

/// The directories from the root to an entry, held.
struct Way<H> {
    /// The root first; holding them keeps each where it is.
    _held: Vec<H>,
    /// Whether every directory on the way is there (otherwise the walk
    /// stopped at the first missing one).
    complete: bool,
}

/// Hold the directories from `start` along `parents`. `None`: a link stands
/// on the way; it went into `links` and nothing beyond it is touched. With
/// `make`, a missing directory is made and goes into `make`.
fn hold_way<V: Volume>(
    volume: &V,
    start: &Path,
    parents: &[&OsStr],
    links: &mut PlantedLinks,
    mut make: Option<&mut Vec<PathBuf>>,
) -> io::Result<Option<Way<V::Held>>> {
    let mut held = vec![volume.hold_root(start)?];
    let mut at = start.to_path_buf();
    for name in parents {
        at.push(name);
        let entry = match (volume.hold(&at)?, make.as_mut()) {
            (Entry::Missing, Some(made)) => {
                match volume.make_dir(&at) {
                    Ok(()) => made.push(at.clone()),
                    // Made by someone else since it was found missing: hold
                    // what stands there.
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(error),
                }
                volume.hold(&at)?
            }
            (entry, _) => entry,
        };
        match entry {
            Entry::Directory(dir) => held.push(dir),
            Entry::Missing => {
                return Ok(Some(Way {
                    _held: held,
                    complete: false,
                }));
            }
            Entry::Link => {
                links.met(at, false);
                return Ok(None);
            }
            Entry::File(()) => return Err(not_a_directory(&at)),
        }
    }
    Ok(Some(Way {
        _held: held,
        complete: true,
    }))
}

/// `delivery::confined::update`'s contract, by the held walk: rewrite the
/// file `path` under `root` with what `edit` makes of its bytes (`None`
/// when it, or a directory on the way to it, is missing).
pub(crate) fn update<V: Volume>(
    volume: &V,
    root: &Path,
    path: &Path,
    links: &mut PlantedLinks,
    created: &mut Vec<PathBuf>,
    mut edit: impl FnMut(Option<&[u8]>) -> io::Result<Edit>,
) -> io::Result<()> {
    let (start, names) = anchor(root, path)?;
    let Some((last, parents)) = names.split_last() else {
        return Err(no_entry());
    };
    let target = names.iter().fold(start.to_path_buf(), |at, name| at.join(name));
    for _ in 0..ATTEMPTS {
        let current = match hold_way(volume, start, parents, links, None)? {
            None => return Err(through_a_link(path)),
            // A directory on the way is missing, and so is the file.
            Some(Way {
                complete: false, ..
            }) => None,
            Some(way) => match volume.read(&target)? {
                Entry::File(contents) => Some((way, contents)),
                Entry::Missing => None,
                Entry::Link => {
                    links.met(target.clone(), false);
                    return Err(through_a_link(path));
                }
                Entry::Directory(()) => return Err(is_a_directory(&target)),
            },
        };
        let change = edit(current.as_ref().map(|(_, contents)| contents.bytes.as_slice()))?;
        race_point(RacePoint::Replace, &target);
        // A removal decided from the file's bytes is about to remove it, as
        // `remove` is.
        if matches!(change, Edit::Remove) {
            race_point(RacePoint::Unlink, &target);
        }
        let replacement = match change {
            Edit::Keep => return Ok(()),
            Edit::Remove => None,
            Edit::Replace(bytes) => Some(bytes),
        };
        let Some((_way, contents)) = current else {
            // Removing a missing file leaves it missing.
            let Some(bytes) = replacement else {
                return Ok(());
            };
            // The way held again, the missing directories made, while the
            // file is created.
            let Some(_way) = hold_way(volume, start, parents, links, Some(created))? else {
                return Err(through_a_link(path));
            };
            match volume.create_new(&target, &bytes, None) {
                Ok(()) => return Ok(()),
                // Something stands at the name since it was found missing:
                // read it again.
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        };
        // The way is held, so only the name can have changed since the
        // file was read: replaced, removed, or a link put there.
        if volume.identity(&target)? != Some(contents.id) {
            continue;
        }
        return match replacement {
            None => volume.remove_file(&target),
            Some(bytes) => replace(volume, &target, last, &bytes, &contents.permissions),
        };
    }
    Err(kept_changing(path))
}

/// Put `bytes` over the file at `target` (named `name`): a new file at an
/// unpredictable name next to it ([`Volume::temporary_name`]), created with
/// `CREATE_NEW` and synced, then moved over `target`. Something already
/// standing at the temporary name is refused: neither followed nor replaced.
fn replace<V: Volume>(
    volume: &V,
    target: &Path,
    name: &OsStr,
    bytes: &[u8],
    permissions: &Permissions,
) -> io::Result<()> {
    let temporary = target.with_file_name(volume.temporary_name(name));
    if let Err(error) = volume.create_new(&temporary, bytes, Some(permissions)) {
        return Err(if error.kind() == io::ErrorKind::AlreadyExists {
            io::Error::new(
                io::ErrorKind::AlreadyExists,
                format!(
                    "{} already exists; agent-config neither followed nor replaced it",
                    temporary.display()
                ),
            )
        } else {
            error
        });
    }
    volume.replace(&temporary, target).inspect_err(|_| {
        let _ = volume.remove_file(&temporary);
    })
}

/// `delivery::confined::remove`'s contract, by the held walk: remove `path`
/// under `root` as `removal` says; `true` once something was removed at its
/// name, `false` when a link kept it in place.
pub(crate) fn remove<V: Volume>(
    volume: &V,
    root: &Path,
    path: &Path,
    removal: Removal,
    links: &mut PlantedLinks,
) -> io::Result<bool> {
    let (start, names) = anchor(root, path)?;
    let Some((_, parents)) = names.split_last() else {
        return Err(no_entry());
    };
    let target = names.iter().fold(start.to_path_buf(), |at, name| at.join(name));
    let Some(way) = hold_way(volume, start, parents, links, None)? else {
        return Ok(false);
    };
    if !way.complete {
        return Err(missing(&target));
    }
    let entry = volume.look(&target)?;
    race_point(RacePoint::Unlink, &target);
    let removed = match (entry, removal) {
        (Entry::Missing, _) => return Err(missing(&target)),
        // Windows removes a link to a directory as a directory, which takes
        // the link, not the directory it names.
        (Entry::Link, Removal::File | Removal::Tree) => {
            volume.remove_link(&target)?;
            links.met(target, true);
            true
        }
        (Entry::Link, Removal::EmptyDirectory) => {
            links.met(target, false);
            false
        }
        (Entry::File(()), Removal::File) => {
            volume.remove_file(&target)?;
            true
        }
        (Entry::Directory(()), Removal::File) => return Err(is_a_directory(&target)),
        (Entry::Directory(()), Removal::EmptyDirectory) => {
            volume.remove_dir(&target)?;
            true
        }
        (Entry::Directory(()), Removal::Tree) => {
            volume.remove_tree(&target)?;
            true
        }
        (Entry::File(()), Removal::EmptyDirectory | Removal::Tree) => {
            return Err(not_a_directory(&target));
        }
    };
    drop(way);
    Ok(removed)
}

fn no_entry() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "no entry to reach")
}

fn missing(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotFound,
        format!("{} is missing", path.display()),
    )
}

fn not_a_directory(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::NotADirectory,
        format!("{} is not a directory", path.display()),
    )
}

fn is_a_directory(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::IsADirectory,
        format!("{} is a directory", path.display()),
    )
}

/// The Win32 calls of the held walk.
#[cfg(windows)]
mod win32 {
    use std::fs::{File, Metadata, OpenOptions, Permissions};
    use std::io::{self, Read as _, Write as _};
    use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
    use std::os::windows::io::AsRawHandle as _;
    use std::path::Path;

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
        GetFileInformationByHandle,
    };

    use super::{Contents, Entry, FileId, Volume};

    /// The held walk on Windows.
    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct Win32;

    /// Others may read and write a held directory, but not rename or remove
    /// it: a handle that reads it and does not share delete keeps it where
    /// it is.
    const HOLD: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0;

    /// Others may do anything with what the walk only looks at or reads.
    const LOOK: u32 = FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0 | FILE_SHARE_DELETE.0;

    /// Open `path` (a directory, too: `FILE_FLAG_BACKUP_SEMANTICS`) to read
    /// it, or with no access when not `read`, sharing `share`, with `flags`.
    /// `None` when nothing stands there.
    fn open(path: &Path, read: bool, share: u32, flags: u32) -> io::Result<Option<File>> {
        let mut options = OpenOptions::new();
        if read {
            options.read(true);
        } else {
            options.access_mode(0);
        }
        match options
            .share_mode(share)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0 | flags)
            .open(path)
        {
            Ok(file) => Ok(Some(file)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Open `path` itself, not what a link there names.
    fn open_itself(path: &Path, read: bool, share: u32) -> io::Result<Option<File>> {
        open(path, read, share, FILE_FLAG_OPEN_REPARSE_POINT.0)
    }

    /// What a handle opened with `FILE_FLAG_OPEN_REPARSE_POINT` stands for.
    enum Kind {
        Link,
        Directory,
        File,
    }

    /// `FileType::is_symlink` is a reparse point whose tag is a name
    /// surrogate (a symbolic link, a junction): one that names another
    /// place. A reparse point that keeps a file's data elsewhere (a cloud
    /// placeholder, a deduplicated file) is the file itself.
    fn kind(metadata: &Metadata) -> Kind {
        if metadata.file_type().is_symlink() {
            Kind::Link
        } else if metadata.is_dir() {
            Kind::Directory
        } else {
            Kind::File
        }
    }

    /// The volume serial number and file index of the open `file`
    /// (`MetadataExt::volume_serial_number` and `file_index` are unstable;
    /// see `session_watchers::recorder_ingest::native_session_file_identity`).
    fn id_of(file: &File) -> io::Result<FileId> {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `file` owns the handle and outlives the call, and `info`
        // is a live, correctly sized, properly aligned out-parameter.
        let queried = unsafe {
            GetFileInformationByHandle(HANDLE(file.as_raw_handle() as isize), &raw mut info)
        };
        if queried.is_err() {
            // The call's own error, which the binding read with
            // `GetLastError` and left in place.
            return Err(io::Error::last_os_error());
        }
        Ok((
            u64::from(info.dwVolumeSerialNumber),
            (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        ))
    }

    impl Volume for Win32 {
        type Held = File;

        fn hold_root(&self, root: &Path) -> io::Result<File> {
            let Some(dir) = open(root, true, HOLD, 0)? else {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{} is missing", root.display()),
                ));
            };
            if dir.metadata()?.is_dir() {
                Ok(dir)
            } else {
                Err(super::not_a_directory(root))
            }
        }

        fn hold(&self, path: &Path) -> io::Result<Entry<File, ()>> {
            let Some(handle) = open_itself(path, true, HOLD)? else {
                return Ok(Entry::Missing);
            };
            Ok(match kind(&handle.metadata()?) {
                Kind::Link => Entry::Link,
                Kind::Directory => Entry::Directory(handle),
                Kind::File => Entry::File(()),
            })
        }

        fn look(&self, path: &Path) -> io::Result<Entry<(), ()>> {
            let Some(handle) = open_itself(path, false, LOOK)? else {
                return Ok(Entry::Missing);
            };
            Ok(match kind(&handle.metadata()?) {
                Kind::Link => Entry::Link,
                Kind::Directory => Entry::Directory(()),
                Kind::File => Entry::File(()),
            })
        }

        fn read(&self, path: &Path) -> io::Result<Entry<(), Contents>> {
            let Some(handle) = open_itself(path, true, LOOK)? else {
                return Ok(Entry::Missing);
            };
            let metadata = handle.metadata()?;
            match kind(&metadata) {
                Kind::Link => return Ok(Entry::Link),
                Kind::Directory => return Ok(Entry::Directory(())),
                Kind::File => {}
            }
            let id = id_of(&handle)?;
            let mut file = if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 {
                handle
            } else {
                // Its data is kept elsewhere: read it through the filter
                // that owns the reparse point, from the same file.
                let Some(through) = open(path, true, LOOK, 0)? else {
                    return Ok(Entry::Missing);
                };
                if id_of(&through)? != id {
                    return Err(io::Error::other(format!(
                        "{} was replaced while it was read",
                        path.display()
                    )));
                }
                through
            };
            let mut bytes = Vec::new();
            file.read_to_end(&mut bytes)?;
            Ok(Entry::File(Contents {
                bytes,
                id,
                permissions: metadata.permissions(),
            }))
        }

        fn identity(&self, path: &Path) -> io::Result<Option<FileId>> {
            open_itself(path, false, LOOK)?.map(|handle| id_of(&handle)).transpose()
        }

        fn create_new(
            &self,
            path: &Path,
            contents: &[u8],
            permissions: Option<&Permissions>,
        ) -> io::Result<()> {
            // `CREATE_NEW` fails when anything stands at the name; with
            // `FILE_FLAG_OPEN_REPARSE_POINT` a link there is that thing, and
            // is not followed. Nobody else opens the file until it is whole.
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .share_mode(0)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
                .open(path)?;
            let written = (|| {
                file.write_all(contents)?;
                file.sync_all()?;
                match permissions {
                    Some(permissions) => file.set_permissions(permissions.clone()),
                    None => Ok(()),
                }
            })();
            drop(file);
            if written.is_err() {
                let _ = std::fs::remove_file(path);
            }
            written
        }

        fn replace(&self, from: &Path, to: &Path) -> io::Result<()> {
            // `std::fs::rename` is `MoveFileExW(from, to,
            // MOVEFILE_REPLACE_EXISTING)` on Windows (and makes paths past
            // `MAX_PATH` work, as every `std::fs` call does): it replaces the
            // name `to`, a link there itself, and writes through none.
            std::fs::rename(from, to)
        }

        fn make_dir(&self, path: &Path) -> io::Result<()> {
            std::fs::create_dir(path)
        }

        fn remove_file(&self, path: &Path) -> io::Result<()> {
            std::fs::remove_file(path)
        }

        fn remove_link(&self, path: &Path) -> io::Result<()> {
            // `DeleteFileW` removes a link to a file; a link to a directory
            // (a junction included) goes with `RemoveDirectoryW`, which
            // removes the link, not the directory it names.
            std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path))
        }

        fn remove_dir(&self, path: &Path) -> io::Result<()> {
            std::fs::remove_dir(path)
        }

        fn remove_tree(&self, path: &Path) -> io::Result<()> {
            // Opens each entry relative to its directory with
            // `FILE_FLAG_OPEN_REPARSE_POINT` and removes a link itself (since
            // Rust 1.58.1, CVE-2022-21658).
            std::fs::remove_dir_all(path)
        }
    }
}
