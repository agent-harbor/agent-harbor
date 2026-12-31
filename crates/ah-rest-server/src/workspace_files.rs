// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Files below a workspace, opened without following a link out of it.
//!
//! What lies in a workspace belongs to its session: any name in it can be a
//! link, a pipe or a file that grows. [`WorkspaceFiles`] works on a handle of
//! the workspace's directory:
//!
//! - For reading, a link is followed only when it leads to a place in the
//!   workspace. The place is looked up first; then every folder on the way is
//!   opened from its parent's handle without following a link, so a link put
//!   there in between is refused and not followed.
//! - Only regular files are used, and read up to a size the caller gives.
//!   Opening a pipe does not wait.
//! - A write goes to a new file with a random name in the target's folder,
//!   which then takes the target's name. A write follows no link at all: what a
//!   link leads to can be a file that the session itself may not change.
//!
//! The permissions of a replaced file are kept on Linux and macOS.

use std::ffi::{OsStr, OsString};
use std::io::{Error, ErrorKind, Read as _, Result, Write as _};
use std::path::{Component, Path, PathBuf};

use cap_fs_ext::{
    DirExt as _, FollowSymlinks, MetadataExt as _, OpenOptionsFollowExt as _,
    OpenOptionsSyncExt as _,
};
use cap_std::fs::{Dir, File, FileType, Metadata, OpenOptions};

/// The most bytes that a milestone file in a workspace may have.
pub(crate) const MILESTONE_FILE_LIMIT: u64 = 8 * 1024 * 1024;

/// The end of a milestone file's name.
pub(crate) const MILESTONE_FILE_SUFFIX: &str = ".milestones.org";

/// The most files that [`WorkspaceFiles::find`] answers.
const MAX_FOUND: usize = 2000;

/// The most folders below each other that [`WorkspaceFiles::find`] visits.
const MAX_FIND_DEPTH: usize = 10;

/// The directory of a workspace.
#[derive(Debug)]
pub(crate) struct WorkspaceFiles {
    dir: Dir,
    /// The directory's own path, without a link in it.
    root: PathBuf,
}

/// The answer of [`WorkspaceFiles::find`].
#[derive(Debug)]
pub(crate) struct Found {
    pub files: Vec<PathBuf>,
    /// Every folder to be visited was read to its end, and [`MAX_FOUND`] was
    /// enough. A folder that is gone counts as read.
    pub complete: bool,
}

/// Run `work`, which uses files, on a thread that may wait for them.
pub(crate) async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|error| Error::other(format!("a file task failed: {error}")))?
}

/// The answer to a path that is not, or does not lead to, a file or folder
/// that may be used. It does not say what is there instead.
fn refused(path: &Path) -> Error {
    Error::new(
        ErrorKind::PermissionDenied,
        format!(
            "'{}' does not lead to a regular file in the workspace",
            path.display()
        ),
    )
}

/// Why `path` could not be opened: what is not there and a full disk are said,
/// anything else is [`refused`].
fn unopened(path: &Path, error: Error) -> Error {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::StorageFull => error,
        _ => refused(path),
    }
}

/// What a look-up does with a link.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Links {
    /// It is not followed.
    Refused,
    /// It is followed to a place in the workspace.
    Inside,
}

/// The type of an entry: `listed`, or what `look_up` finds where the filesystem
/// gives no type in a listing.
fn entry_kind(listed: FileType, look_up: impl FnOnce() -> Result<FileType>) -> Result<FileType> {
    if listed == FileType::unknown() {
        look_up()
    } else {
        Ok(listed)
    }
}

/// `path`, when it only goes down from the workspace.
fn plain(path: &Path) -> Result<&Path> {
    if path.components().all(|part| matches!(part, Component::Normal(_))) {
        Ok(path)
    } else {
        Err(refused(path))
    }
}

/// Give the new `file` the permissions of the `old` one and, where this process
/// may set them, its owner and group.
#[cfg(unix)]
fn keep_access(file: &File, old: &Metadata) -> Result<()> {
    use cap_std::fs::{MetadataExt, PermissionsExt as _};
    let new = file.metadata()?;
    if (new.uid(), new.gid()) != (old.uid(), old.gid())
        && std::os::unix::fs::fchown(file, Some(old.uid()), Some(old.gid())).is_err()
    {
        // The group alone: a member may give a file to it.
        let _ = std::os::unix::fs::fchown(file, None, Some(old.gid()));
    }
    let new = file.metadata()?;
    // Not the bits that make a program run as the file's owner.
    let mut mode = old.mode() & 0o777;
    if new.gid() != old.gid() {
        // Another group gets no more than everybody has.
        mode &= 0o707 | (mode & 0o007) << 3;
    }
    if new.mode() & 0o777 == mode {
        // Where every file has the same permissions, setting them can fail.
        return Ok(());
    }
    file.set_permissions(cap_std::fs::Permissions::from_mode(mode))
}

/// The new `file` has what its folder gives it.
#[cfg(not(unix))]
fn keep_access(_file: &File, _old: &Metadata) -> Result<()> {
    Ok(())
}

/// An error unless the open `file` is a regular one of the workspace.
fn usable(path: &Path, file: &File) -> Result<()> {
    let found = file.metadata()?;
    if found.is_file() && found.nlink() <= 1 {
        Ok(())
    } else {
        Err(refused(path))
    }
}

impl WorkspaceFiles {
    /// Open the workspace at `root`.
    pub fn open(root: &Path) -> Result<Self> {
        let root = std::fs::canonicalize(root)?;
        let dir = Dir::open_ambient_dir(&root, cap_std::ambient_authority())?;
        Ok(Self { dir, root })
    }

    /// [`Self::open`] for a write, which makes a workspace that is missing.
    pub fn open_or_make(root: &Path) -> Result<Self> {
        std::fs::create_dir_all(root)?;
        Self::open(root)
    }

    /// The place in the workspace that `path`, relative to it, leads to: the
    /// same file or folder without a link in its name. For what does not exist
    /// it is `path`, and opening that says where it ends.
    fn resolve(&self, path: &Path) -> Result<PathBuf> {
        match std::fs::canonicalize(self.root.join(plain(path)?)) {
            Ok(place) => {
                place.strip_prefix(&self.root).map(Path::to_path_buf).map_err(|_| refused(path))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(path.to_path_buf()),
            Err(_) => Err(refused(path)),
        }
    }

    /// The handle of the folder `place`, a path without a link in it. With
    /// `create`, the folders that are missing are made.
    fn folder(&self, place: &Path, create: bool) -> Result<Dir> {
        let mut dir = self.dir.try_clone()?;
        for part in place.components() {
            if create {
                match dir.create_dir(part) {
                    Err(error) if error.kind() != ErrorKind::AlreadyExists => return Err(error),
                    _ => {}
                }
            }
            dir = dir.open_dir_nofollow(part)?;
        }
        Ok(dir)
    }

    /// The folder and the file name of `place`.
    fn split(place: &Path) -> Result<(&Path, &OsStr)> {
        match (place.parent(), place.file_name()) {
            (Some(parent), Some(name)) => Ok((parent, name)),
            _ => Err(refused(place)),
        }
    }

    /// The content of the regular file `path`, relative to the workspace. A
    /// file over `limit` bytes is an error ([`ErrorKind::FileTooLarge`]), and so
    /// is one whose own name is not `wanted`, whatever link leads to it.
    pub fn read(
        &self,
        path: &Path,
        limit: u64,
        links: Links,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<Vec<u8>> {
        let place = match links {
            Links::Refused => plain(path)?.to_path_buf(),
            Links::Inside => self.resolve(path)?,
        };
        if !place.file_name().and_then(OsStr::to_str).is_some_and(wanted) {
            return Err(refused(path));
        }
        let file = self.open_file(path, &place)?;
        let mut bytes = Vec::new();
        file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(Error::new(
                ErrorKind::FileTooLarge,
                format!("'{}' is over the limit of {limit} bytes", path.display()),
            ));
        }
        Ok(bytes)
    }

    /// The regular file at `place`, a path without a link in it, open for
    /// reading; an error names `path`.
    fn open_file(&self, path: &Path, place: &Path) -> Result<File> {
        let (parent, name) = Self::split(place)?;
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No).nonblock(true);
        let file = self
            .folder(parent, false)
            .and_then(|folder| folder.open_with(name, &options))
            .map_err(|error| unopened(path, error))?;
        #[cfg(test)]
        opened::now();
        usable(path, &file)?;
        Ok(file)
    }

    /// When the regular file `path`, relative to the workspace, was last
    /// written. A link at any place in `path` is an error.
    pub fn modified(&self, path: &Path) -> Result<std::time::SystemTime> {
        let file = self.open_file(path, plain(path)?)?;
        Ok(file.metadata()?.modified()?.into_std())
    }

    /// Replace the file `path`, relative to the workspace, or make it and the
    /// folders it lies in. A reader sees the old content or the new one. A link
    /// at any place in `path` is an error.
    pub fn write(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let (parent, name) = Self::split(plain(path)?)?;
        let folder = self.folder(parent, true).map_err(|error| unopened(path, error))?;
        let old = match folder.symlink_metadata(name) {
            Ok(found) if !found.is_file() => return Err(refused(path)),
            Ok(found) => Some(found),
            Err(error) if error.kind() == ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        Self::replace(&folder, name, bytes, old.as_ref())
    }

    /// Give `name` in `folder` a new file with `bytes`, which has the
    /// permissions of the `old` one and, where this process may set it, its
    /// owner. When that fails, nothing new stays there.
    fn replace(folder: &Dir, name: &OsStr, bytes: &[u8], old: Option<&Metadata>) -> Result<()> {
        let temporary = format!(".ah-{}.tmp", uuid::Uuid::new_v4());
        let mut options = OpenOptions::new();
        options.write(true).create_new(true).follow(FollowSymlinks::No);
        #[cfg(unix)]
        if old.is_some() {
            // Until it has the old permissions, nobody else reads it.
            cap_std::fs::OpenOptionsExt::mode(&mut options, 0o600);
        }
        let mut file = folder.open_with(&temporary, &options)?;
        let written = file
            .write_all(bytes)
            .and_then(|()| old.map_or(Ok(()), |old| keep_access(&file, old)))
            .and_then(|()| file.sync_all());
        // Windows does not rename a file that is open.
        drop(file);
        let published = written.and_then(|()| folder.rename(&temporary, folder, name));
        if published.is_err() {
            let _ = folder.remove_file(&temporary);
        }
        published
    }

    /// Add `bytes` at the end of the file `path`, relative to the workspace, or
    /// make it and the folders it lies in. The file stays the same one, so
    /// others can add to it at the same time. A link at any place in `path` is
    /// an error.
    pub fn append(&self, path: &Path, bytes: &[u8]) -> Result<()> {
        let (parent, name) = Self::split(plain(path)?)?;
        let mut options = OpenOptions::new();
        options.append(true).create(true).follow(FollowSymlinks::No).nonblock(true);
        let mut file = self
            .folder(parent, true)
            .and_then(|folder| folder.open_with(name, &options))
            .map_err(|error| unopened(path, error))?;
        usable(path, &file)?;
        file.write_all(bytes)
    }

    /// The name and size of each regular file in the folder `path`, relative to
    /// the workspace. A link at any place in `path` is an error.
    pub fn list(&self, path: &Path) -> Result<Vec<(OsString, u64)>> {
        let entries = self.entries(path)?.into_iter();
        Ok(entries
            .filter(|(_, found)| found.is_file())
            .map(|(name, found)| (name, found.len()))
            .collect())
    }

    /// The names of the folders in the folder `path`, relative to the
    /// workspace. A link at any place in `path` is an error.
    pub fn list_folders(&self, path: &Path) -> Result<Vec<OsString>> {
        let entries = self.entries(path)?.into_iter();
        Ok(entries.filter(|(_, found)| found.is_dir()).map(|(name, _)| name).collect())
    }

    /// What is in the folder `path`; a link is not followed.
    fn entries(&self, path: &Path) -> Result<Vec<(OsString, Metadata)>> {
        let folder = self.folder(plain(path)?, false).map_err(|error| unopened(path, error))?;
        let mut entries = Vec::new();
        for entry in folder.entries()? {
            let name = entry?.file_name();
            match folder.symlink_metadata(&name) {
                Ok(found) => entries.push((name, found)),
                Err(error) if error.kind() == ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        Ok(entries)
    }

    /// The regular files whose name `wanted` accepts, relative to the
    /// workspace and sorted, at most [`MAX_FIND_DEPTH`] folders deep. A folder
    /// whose name `skipped` accepts is not visited; neither function is asked
    /// about a name that is not UTF-8.
    ///
    /// With `links`, a link to a folder in the workspace is followed, and one to
    /// a file in it whose own name is wanted too; else no link is. A wanted name
    /// that is anything else, and a link that leads out, is left out with a
    /// line in the log. A folder that several links lead to is visited through
    /// one of them.
    pub fn find(
        &self,
        links: Links,
        skipped: impl Fn(&str) -> bool,
        wanted: impl Fn(&str) -> bool,
    ) -> Result<Found> {
        let mut found = Vec::new();
        let mut complete = true;
        // Folders by the name they were met under and by their place.
        let mut folders = vec![(PathBuf::new(), PathBuf::new(), 0)];
        let mut linked: Vec<(PathBuf, usize)> = Vec::new();
        let mut behind_links = std::collections::HashSet::new();
        let mut real = true;
        loop {
            if found.len() > MAX_FOUND {
                tracing::warn!("a workspace has more than {MAX_FOUND} files to be read");
                complete = false;
                found.truncate(MAX_FOUND);
                break;
            }
            let Some((name, place, depth)) = folders.pop() else {
                // Every folder that is no link comes first.
                real = false;
                let Some((link, depth)) = linked.pop() else {
                    break;
                };
                match self.resolve(&link) {
                    Ok(place) => folders.push((link, place, depth)),
                    Err(_) => left_out(&link),
                }
                continue;
            };
            if depth > MAX_FIND_DEPTH || (!real && !behind_links.insert(place.clone())) {
                continue;
            }
            let opened = self
                .folder(&place, false)
                .and_then(|folder| folder.entries().map(|entries| (folder, entries)));
            let (folder, entries) = match opened {
                Ok(opened) => opened,
                Err(error) if name.as_os_str().is_empty() => return Err(error),
                Err(error) => {
                    complete &= error.kind() == ErrorKind::NotFound;
                    left_out(&name);
                    continue;
                }
            };
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(error) if name.as_os_str().is_empty() => return Err(error),
                    Err(_) => {
                        complete = false;
                        left_out(&name);
                        break;
                    }
                };
                let file_name: OsString = entry.file_name();
                let text = file_name.to_str();
                if text.is_some_and(&skipped) {
                    continue;
                }
                let path = name.join(&file_name);
                let is_wanted = text.is_some_and(&wanted);
                let kind = entry.file_type().and_then(|listed| {
                    entry_kind(listed, || {
                        folder.symlink_metadata(&file_name).map(|found| found.file_type())
                    })
                });
                let kind = match kind {
                    Ok(kind) => kind,
                    Err(error) => {
                        complete &= error.kind() == ErrorKind::NotFound;
                        left_out(&path);
                        continue;
                    }
                };
                if kind.is_dir() {
                    folders.push((path, place.join(&file_name), depth + 1));
                } else if kind.is_symlink() && links == Links::Inside {
                    match self.behind(&path) {
                        Some((_, kind)) if kind.is_dir() => linked.push((path, depth + 1)),
                        Some((place, kind)) if kind.is_file() && is_wanted => {
                            let own_name = place.file_name().and_then(OsStr::to_str);
                            if own_name.is_some_and(&wanted) {
                                found.push(path);
                            } else {
                                left_out(&path);
                            }
                        }
                        Some((_, kind)) if kind.is_file() => {}
                        _ if is_wanted => left_out(&path),
                        _ => {}
                    }
                } else if is_wanted && kind.is_file() {
                    found.push(path);
                } else if is_wanted {
                    left_out(&path);
                }
            }
        }
        found.sort();
        Ok(Found {
            files: found,
            complete,
        })
    }

    /// The place that the link `path` leads to and what it is, when that is in
    /// the workspace.
    fn behind(&self, path: &Path) -> Option<(PathBuf, FileType)> {
        let place = self.resolve(path).ok()?;
        let found = if place.as_os_str().is_empty() {
            self.dir.dir_metadata().ok()?
        } else {
            let (parent, name) = Self::split(&place).ok()?;
            self.folder(parent, false).ok()?.symlink_metadata(name).ok()?
        };
        Some((place, found.file_type()))
    }
}

/// A test's step at the moment a file is open and not yet judged or read.
#[cfg(test)]
pub(crate) mod opened {
    use std::cell::RefCell;

    thread_local! {
        static STEP: RefCell<Option<Box<dyn FnOnce()>>> = const { RefCell::new(None) };
    }

    /// Take `step` once the next file is open, on this thread.
    pub(crate) fn then(step: impl FnOnce() + 'static) {
        STEP.with(|slot| *slot.borrow_mut() = Some(Box::new(step)));
    }

    pub(super) fn now() {
        if let Some(step) = STEP.with(|slot| slot.borrow_mut().take()) {
            step();
        }
    }
}

/// Log that `path` was left out of an answer.
fn left_out(path: &Path) {
    tracing::warn!(
        path = %path.display(),
        "left out a name in the workspace that does not lead to a regular file or folder in it"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn a_replacement_that_fails_leaves_nothing() {
        let folder = tempfile::tempdir().expect("folder");
        std::fs::create_dir_all(folder.path().join("taken/by")).expect("a folder with content");
        let dir = Dir::open_ambient_dir(folder.path(), cap_std::ambient_authority()).expect("open");
        assert!(WorkspaceFiles::replace(&dir, OsStr::new("taken"), b"new", None).is_err());
        assert_eq!(std::fs::read_dir(folder.path()).expect("list").count(), 1);
    }

    const LIMIT: u64 = 1024;

    struct Planted {
        outer: tempfile::TempDir,
        files: WorkspaceFiles,
    }

    /// A workspace beside a folder it must not reach.
    fn planted() -> Planted {
        let outer = tempfile::tempdir().expect("outer folder");
        for dir in ["ws/in", "out"] {
            std::fs::create_dir_all(outer.path().join(dir)).expect("folder");
        }
        std::fs::write(outer.path().join("out/x.plan"), "outside\n").expect("outside file");
        std::fs::write(outer.path().join("ws/in/a.plan"), "inside\n").expect("inside file");
        let files = WorkspaceFiles::open(&outer.path().join("ws")).expect("workspace");
        Planted { outer, files }
    }

    impl Planted {
        fn at(&self, path: &str) -> PathBuf {
            self.outer.path().join(path)
        }

        fn text(&self, path: &str) -> String {
            std::fs::read_to_string(self.at(path)).expect(path)
        }

        fn read(&self, path: &str) -> Result<Vec<u8>> {
            self.files.read(Path::new(path), LIMIT, Links::Inside, |_| true)
        }

        fn write(&self, path: &str) -> Result<()> {
            self.files.write(Path::new(path), b"new\n")
        }

        fn find(&self) -> Vec<String> {
            self.files
                .find(
                    Links::Inside,
                    |name| name.starts_with('.'),
                    |name| name.ends_with(".plan"),
                )
                .expect("find")
                .files
                .iter()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .collect()
        }

        /// The names in `folder`, to see that no temporary file stays.
        fn names(&self, folder: &str) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.at(folder))
                .expect(folder)
                .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        }
    }

    fn kind(result: Result<impl std::fmt::Debug>) -> ErrorKind {
        result.expect_err("an error").kind()
    }

    #[test]
    fn a_file_is_read_replaced_and_made() {
        let p = planted();
        assert_eq!(p.read("in/a.plan").expect("read"), b"inside\n");
        p.write("in/a.plan").expect("replace");
        assert_eq!(p.text("ws/in/a.plan"), "new\n");
        p.write("one/two/b.plan").expect("make");
        assert_eq!(p.text("ws/one/two/b.plan"), "new\n");
        assert_eq!(p.names("ws/in"), ["a.plan"]);
        assert_eq!(p.names("ws/one/two"), ["b.plan"]);
        assert_eq!(kind(p.read("in/none")), ErrorKind::NotFound);
        assert_eq!(kind(p.read("none/none")), ErrorKind::NotFound);
    }

    #[test]
    fn a_path_that_climbs_or_is_absolute_is_refused() {
        let p = planted();
        let absolute = p.at("ws/in/a.plan");
        for path in [
            "../out/x.plan",
            "in/../in/a.plan",
            "",
            &absolute.to_string_lossy(),
        ] {
            assert_eq!(kind(p.read(path)), ErrorKind::PermissionDenied, "{path}");
            assert_eq!(kind(p.write(path)), ErrorKind::PermissionDenied, "{path}");
        }
        assert_eq!(p.text("out/x.plan"), "outside\n");
    }

    #[test]
    fn a_file_over_the_limit_is_an_error() {
        let p = planted();
        std::fs::write(p.at("ws/full"), vec![b'a'; 1024]).expect("file");
        std::fs::write(p.at("ws/over"), vec![b'a'; 1025]).expect("file");
        assert_eq!(p.read("full").expect("read").len(), 1024);
        assert_eq!(kind(p.read("over")), ErrorKind::FileTooLarge);
    }

    #[test]
    fn a_folder_in_a_files_place_is_refused() {
        let p = planted();
        assert!(p.read("in").is_err());
        assert_eq!(kind(p.write("in")), ErrorKind::PermissionDenied);
        assert_eq!(p.names("ws"), ["in"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_link_in_the_workspace_is_read_and_not_written_through() {
        use std::os::unix::fs::symlink;
        let p = planted();
        symlink("in/a.plan", p.at("ws/relative.plan")).expect("link");
        symlink(p.at("ws/in"), p.at("ws/absolute")).expect("link");
        assert_eq!(p.read("relative.plan").expect("read"), b"inside\n");
        assert_eq!(p.read("absolute/a.plan").expect("read"), b"inside\n");
        assert!(p.write("relative.plan").is_err());
        assert!(p.write("absolute/a.plan").is_err());
        assert_eq!(p.text("ws/in/a.plan"), "inside\n");
        assert!(p.at("ws/relative.plan").is_symlink());
        assert!(p.write("absolute/sub/b.plan").is_err());
        assert!(!p.at("ws/in/sub").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_workspace_is_refused_and_nothing_outside_changes() {
        use std::os::unix::fs::symlink;
        let p = planted();
        symlink("../out/x.plan", p.at("ws/file")).expect("link");
        symlink(p.at("out"), p.at("ws/folder")).expect("link");
        symlink("../out/none", p.at("ws/nowhere")).expect("link");
        symlink("../folder/x.plan", p.at("ws/in/twice")).expect("link");
        for path in ["file", "folder/x.plan", "nowhere", "in/twice"] {
            assert_eq!(kind(p.read(path)), ErrorKind::PermissionDenied, "{path}");
        }
        for path in [
            "file",
            "folder/x.plan",
            "folder/new",
            "folder/a/b",
            "nowhere",
            "in/twice",
        ] {
            assert_eq!(kind(p.write(path)), ErrorKind::PermissionDenied, "{path}");
        }
        assert_eq!(p.names("out"), ["x.plan"]);
        assert_eq!(p.text("out/x.plan"), "outside\n");
        assert!(p.at("ws/file").is_symlink());
    }

    /// A link put in place after the look-up is not followed.
    #[cfg(unix)]
    #[test]
    fn a_folder_that_became_a_link_is_not_followed() {
        let p = planted();
        std::os::unix::fs::symlink("../out", p.at("ws/late")).expect("link");
        for create in [false, true] {
            assert!(p.files.folder(Path::new("late"), create).is_err());
        }
        assert!(
            p.files.folder(Path::new("in"), false).is_ok(),
            "the control"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_is_refused_without_waiting() {
        let p = planted();
        let made = std::process::Command::new("mkfifo").arg(p.at("ws/pipe.plan")).status();
        assert!(made.expect("mkfifo").success());
        let (send, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send((
                kind(p.read("pipe.plan")),
                kind(p.write("pipe.plan")),
                p.find(),
            ));
        });
        let (read, write, found) = answer
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("an answer in time");
        assert_eq!(read, ErrorKind::PermissionDenied);
        assert_eq!(write, ErrorKind::PermissionDenied);
        assert_eq!(found, ["in/a.plan"]);
    }

    #[test]
    fn find_answers_wanted_files_and_skips_folders() {
        let p = planted();
        for path in [
            "ws/b.plan",
            "ws/b.txt",
            "ws/.hidden/c.plan",
            "ws/in/deep/d.plan",
        ] {
            std::fs::create_dir_all(p.at(path).parent().expect("parent")).expect("folder");
            std::fs::write(p.at(path), "x\n").expect("file");
        }
        assert_eq!(p.find(), ["b.plan", "in/a.plan", "in/deep/d.plan"]);
        let deepest = "n/".repeat(MAX_FIND_DEPTH);
        for path in [
            format!("ws/{deepest}e.plan"),
            format!("ws/{deepest}n/f.plan"),
        ] {
            std::fs::create_dir_all(p.at(&path).parent().expect("parent")).expect("folder");
            std::fs::write(p.at(&path), "x\n").expect("file");
        }
        let found = p.find();
        assert!(found.contains(&format!("{deepest}e.plan")), "{found:?}");
        assert!(!found.contains(&format!("{deepest}n/f.plan")), "{found:?}");
    }

    #[test]
    fn a_folder_with_too_many_files_is_not_complete() {
        let p = planted();
        let find = || p.files.find(Links::Refused, |_| false, |_| true).expect("find");
        let make = |number: usize| {
            std::fs::write(p.at("ws").join(format!("{number}.plan")), "").expect("file");
        };
        (find().files.len()..MAX_FOUND).for_each(make);
        assert!(find().complete);
        assert_eq!(find().files.len(), MAX_FOUND);
        make(MAX_FOUND);
        assert!(!find().complete);
        assert_eq!(find().files.len(), MAX_FOUND);
    }

    #[cfg(unix)]
    #[test]
    fn an_append_goes_into_a_regular_file() {
        let p = planted();
        let append = |path: &str| p.files.append(Path::new(path), b"added\n");
        append("new/log").expect("a new file");
        append("in/a.plan").expect("a file that exists");
        assert_eq!(p.text("ws/new/log"), "added\n");
        assert_eq!(p.text("ws/in/a.plan"), "inside\nadded\n");
        std::fs::hard_link(p.at("out/x.plan"), p.at("ws/shared")).expect("shared file");
        std::os::unix::fs::symlink("in/a.plan", p.at("ws/link")).expect("link");
        for path in ["shared", "link", "in", "../out/x.plan"] {
            assert_eq!(kind(append(path)), ErrorKind::PermissionDenied, "{path}");
        }
        assert_eq!(kind(p.read("shared")), ErrorKind::PermissionDenied);
        assert_eq!(p.text("out/x.plan"), "outside\n");
        let mut files = p.files.list(Path::new("in")).expect("list");
        files.sort();
        assert_eq!(files, [("a.plan".into(), 13)]);
        assert!(p.files.list(Path::new("link")).is_err());
        let folders = |path: &str| p.files.list_folders(Path::new(path));
        let before = folders("").expect("folders");
        assert!(before.contains(&"in".into()) && !before.contains(&"link".into()));
        std::os::unix::fs::symlink("in", p.at("ws/linked")).expect("link");
        assert_eq!(folders("").expect("folders").len(), before.len());
        assert_eq!(kind(folders("linked")), ErrorKind::PermissionDenied);
        assert_eq!(
            kind(p.files.list(Path::new("linked"))),
            ErrorKind::PermissionDenied
        );
        assert!(p.files.modified(Path::new("in/a.plan")).is_ok());
        assert!(p.files.modified(Path::new("link")).is_err());
    }

    #[test]
    fn an_entry_without_a_listed_type_is_looked_up() {
        let p = planted();
        let looked_up = |path: &str| {
            entry_kind(FileType::unknown(), || {
                p.files.dir.symlink_metadata(path).map(|found| found.file_type())
            })
        };
        assert!(looked_up("in").expect("folder").is_dir());
        assert!(looked_up("in/a.plan").expect("file").is_file());
        assert!(looked_up("none").is_err());
        let listed = entry_kind(FileType::file(), || panic!("looked up"));
        assert!(listed.expect("listed").is_file());
    }

    #[cfg(unix)]
    #[test]
    fn a_read_looks_at_links_and_names_again() {
        use std::os::unix::fs::symlink;
        let p = planted();
        std::fs::write(p.at("ws/in/other"), "other\n").expect("file");
        symlink("in/a.plan", p.at("ws/good.plan")).expect("link");
        symlink("in/other", p.at("ws/bad.plan")).expect("link");
        symlink("in", p.at("ws/linked")).expect("link");
        let read = |path: &str, links| {
            let wanted = |name: &str| name.ends_with(".plan");
            p.files.read(Path::new(path), LIMIT, links, wanted)
        };
        assert_eq!(read("good.plan", Links::Inside).expect("read"), b"inside\n");
        assert_eq!(
            kind(read("bad.plan", Links::Inside)),
            ErrorKind::PermissionDenied
        );
        assert_eq!(
            read("in/a.plan", Links::Refused).expect("read"),
            b"inside\n"
        );
        for path in ["good.plan", "bad.plan", "linked/a.plan"] {
            let refused = kind(read(path, Links::Refused));
            assert_eq!(refused, ErrorKind::PermissionDenied, "{path}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn find_follows_links_in_the_workspace_only() {
        use std::os::unix::fs::symlink;
        let p = planted();
        std::fs::write(p.at("ws/in/other"), "other\n").expect("file");
        for (target, link) in [
            ("in/a.plan", "top.plan"),
            ("in", "other"),
            ("../out/x.plan", "file.plan"),
            ("../out", "folder"),
            ("none", "nowhere.plan"),
            ("in/other", "renamed.plan"),
            // Circles.
            (".", "here"),
            ("..", "in/up"),
        ] {
            symlink(target, p.at("ws").join(link)).expect("link");
        }
        let found = p.find();
        for path in ["in/a.plan", "top.plan"] {
            assert!(found.contains(&path.to_string()), "{path}: {found:?}");
        }
        // The folder `in` again, through one of the links that lead to it.
        let again = found.iter().filter(|path| path.ends_with("/a.plan")).count();
        assert_eq!(again, 2, "{found:?}");
        for path in &found {
            for out in ["file.plan", "folder", "nowhere.plan", "renamed.plan"] {
                assert!(!path.contains(out), "{found:?}");
            }
        }
    }
}
