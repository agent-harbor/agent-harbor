// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session archives: a directory below an agent's home packed into a
//! gzip-compressed tar archive ([`export_directory`]), and such an archive
//! unpacked into a directory below a home ([`import_directory`]).
//!
//! Both start at the home, the root, and go down one directory at a time
//! without following a symbolic link ([`crate::agent_config::beneath`]). An
//! export reads only regular files with a single name; an import writes only
//! regular files and directories, and replaces a file by its name, never
//! writing through what stands there.

use crate::traits::{AgentError, AgentResult};
use std::path::Path;
use tracing::info;

/// Pack the directory `dir`, below the agent's home `root` (or `root`
/// itself), into a new gzip-compressed tar archive at `archive`, with paths
/// relative to `dir`.
///
/// - `dir` is reached from `root` without following a symbolic link: a link
///   at `root`, at `dir` or at any directory between them refuses the export.
/// - Inside `dir`, each directory is entered the same way, and each regular
///   file is read only through a descriptor opened without following a link.
/// - A symbolic link, a file with more than one hard link, and anything that
///   is neither a directory nor a regular file are left out: never followed,
///   and not an error. The number left out is logged.
/// - The archive is a new file (mode `0o600`) created exclusively: anything
///   already at its path, a symbolic link included, fails the export, so a
///   repeated export needs a path of its own. An export that fails removes
///   the archive it created.
///
/// Unix only: on other platforms the export is refused.
pub async fn export_directory(root: &Path, dir: &Path, archive: &Path) -> AgentResult<()> {
    info!("Exporting session from {:?} to {:?}", dir, archive);
    let (root, dir, archive) = (root.to_path_buf(), dir.to_path_buf(), archive.to_path_buf());
    tokio::task::spawn_blocking(move || sys::export(&root, &dir, &archive))
        .await
        .map_err(|e| AgentError::SessionExportFailed(format!("Task join error: {e}")))?
}

/// Unpack the archive at `archive` into the directory `dir`, below the agent's
/// home `root` (or `root` itself). `root` is created when missing; `dir` and
/// the directories below it are created as needed.
///
/// - The whole archive is read and checked before anything is written. It may
///   hold only regular files and directories whose paths stay inside `dir`
///   (plain names and `.`, no `..`, no absolute path). Any other entry (a
///   symbolic or hard link, a device, a FIFO) refuses the import, and nothing
///   is written. So does a path that appears twice, or a file where another
///   entry needs a directory.
/// - What already stands in the target is checked against the archive before
///   anything is written: a link, file or special file where a directory goes,
///   or a directory or special file where a file goes, refuses the import.
///   Only something that changes in the target while the import runs can
///   still stop it after it has begun.
/// - Directories are entered and created from `root` without following a
///   symbolic link: a link standing in a directory's place refuses the import.
/// - Each file is written as a new file in its directory and renamed over its
///   name, with only its read, write and execute permission bits. What stood
///   under the name is replaced, never written through: a symbolic link is
///   replaced as a name, and a file with other hard links keeps its contents
///   under those other names.
///
/// Unix only: on other platforms the import is refused.
pub async fn import_directory(archive: &Path, root: &Path, dir: &Path) -> AgentResult<()> {
    info!("Importing session from {:?} to {:?}", archive, dir);
    let (archive, root, dir) = (archive.to_path_buf(), root.to_path_buf(), dir.to_path_buf());
    tokio::task::spawn_blocking(move || sys::import(&archive, &root, &dir))
        .await
        .map_err(|e| AgentError::SessionImportFailed(format!("Task join error: {e}")))?
}

#[cfg(unix)]
mod sys {
    use crate::agent_config::beneath::{self, Dir, EntryKind, Root};
    use crate::traits::{AgentError, AgentResult};
    use flate2::Compression;
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;
    use std::fs::{File, OpenOptions, Permissions};
    use std::io::{Read as _, Write};
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};
    use std::path::{Component, Path, PathBuf};
    use tar::{Archive, Builder, EntryType, Header};
    use tracing::debug;

    fn export_error(message: String) -> AgentError {
        AgentError::SessionExportFailed(message)
    }

    fn import_error(message: String) -> AgentError {
        AgentError::SessionImportFailed(message)
    }

    /// Pack `dir` (below `root`) into the new file `archive`. An archive this
    /// export created is removed again when the export fails, so a failed
    /// export leaves nothing that blocks the next one; a file already at
    /// `archive`, or a link there, makes the export fail and stays as it was.
    pub(super) fn export(root: &Path, dir: &Path, archive: &Path) -> AgentResult<()> {
        let root = Root::planned(root);
        Dir::open(&root, dir, None)
            .map_err(|e| export_error(format!("cannot open {}: {e}", dir.display())))?;
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(archive)
            .map_err(|e| {
                export_error(format!(
                    "cannot create the archive {}: {e}",
                    archive.display()
                ))
            })?;
        // The archive may lie inside `dir`; it is never packed into itself.
        let created = file
            .metadata()
            .map_err(|e| export_error(format!("cannot examine {}: {e}", archive.display())))?;
        let archive_id = (created.dev(), created.ino());
        let packed = pack(&root, dir, file, archive_id);
        if packed.is_err() {
            // Remove the name only while it is still the file created above.
            let still_ours = std::fs::symlink_metadata(archive)
                .is_ok_and(|now| (now.dev(), now.ino()) == archive_id);
            if still_ours {
                let _ = std::fs::remove_file(archive);
            }
        }
        packed
    }

    /// Walk `dir` below `root` by directory handles and write what may be
    /// packed into `file`. Only the relative paths of directories still to
    /// pack are kept: each is opened again from the root when its turn comes,
    /// so the walk holds a bounded number of descriptors however wide the
    /// tree is.
    fn pack(root: &Root, dir: &Path, file: File, archive_id: (u64, u64)) -> AgentResult<()> {
        let mut builder = Builder::new(GzEncoder::new(file, Compression::default()));
        let mut left_out = 0usize;
        let mut pending = vec![PathBuf::new()];
        while let Some(relative) = pending.pop() {
            let here = match Dir::open(root, &dir.join(&relative), None) {
                Ok(here) => here,
                // Replaced by a link, or gone, since it was listed.
                Err(e)
                    if !relative.as_os_str().is_empty()
                        && (beneath::is_refusal(&e) || beneath::is_not_found(&e)) =>
                {
                    left_out += 1;
                    continue;
                }
                Err(e) => {
                    return Err(export_error(format!(
                        "cannot open {}: {e}",
                        dir.join(&relative).display()
                    )));
                }
            };
            if !relative.as_os_str().is_empty() {
                append_dir(&mut builder, &relative)?;
            }
            let mut entries = here
                .entries()
                .map_err(|e| export_error(format!("cannot list {}: {e}", here.path().display())))?;
            entries.sort();
            for (name, kind) in entries {
                let path = relative.join(&name);
                match kind {
                    EntryKind::Directory => pending.push(path),
                    EntryKind::File => match here.open_existing_read_only(&name) {
                        Ok(Some(file)) => {
                            match append_file(&mut builder, &path, &file, archive_id)? {
                                Packed::Yes | Packed::TheArchive => {}
                                Packed::LeftOut => left_out += 1,
                            }
                        }
                        Ok(None) => {}
                        Err(e) if beneath::is_refusal(&e) => left_out += 1,
                        Err(e) => {
                            return Err(export_error(format!(
                                "cannot read {}: {e}",
                                dir.join(&path).display()
                            )));
                        }
                    },
                    EntryKind::SymbolicLink | EntryKind::Other => left_out += 1,
                }
            }
        }
        builder
            .into_inner()
            .and_then(|encoder| encoder.finish())
            .and_then(|mut file| file.flush())
            .map_err(|e| export_error(format!("Failed to finalize archive: {e}")))?;
        debug!(
            left_out,
            "session export left out symbolic links, files with other hard links and special files"
        );
        Ok(())
    }

    fn append_dir<W: Write>(builder: &mut Builder<W>, path: &Path) -> AgentResult<()> {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Directory);
        header.set_size(0);
        header.set_mode(0o755);
        header.set_mtime(0);
        builder
            .append_data(&mut header, path, std::io::empty())
            .map_err(|e| export_error(format!("Failed to add {path:?} to archive: {e}")))
    }

    enum Packed {
        Yes,
        LeftOut,
        TheArchive,
    }

    /// Pack the regular file `file`, already opened without following a
    /// link, as `path`: its contents as of the open descriptor, with the
    /// size, permission bits and modification time `fstat(2)` reports. A file
    /// with more than one hard link is left out.
    fn append_file<W: Write>(
        builder: &mut Builder<W>,
        path: &Path,
        file: &File,
        archive_id: (u64, u64),
    ) -> AgentResult<Packed> {
        let metadata = file
            .metadata()
            .map_err(|e| export_error(format!("cannot examine {path:?}: {e}")))?;
        if (metadata.dev(), metadata.ino()) == archive_id {
            return Ok(Packed::TheArchive);
        }
        if metadata.nlink() > 1 {
            return Ok(Packed::LeftOut);
        }
        let mut contents = Vec::new();
        file.take(metadata.len())
            .read_to_end(&mut contents)
            .map_err(|e| export_error(format!("cannot read {path:?}: {e}")))?;
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_size(contents.len() as u64);
        header.set_mode(metadata.mode() & 0o777);
        header.set_mtime(u64::try_from(metadata.mtime()).unwrap_or(0));
        builder
            .append_data(&mut header, path, contents.as_slice())
            .map_err(|e| export_error(format!("Failed to add {path:?} to archive: {e}")))?;
        Ok(Packed::Yes)
    }

    enum Planned {
        Dir(PathBuf),
        File {
            path: PathBuf,
            contents: Vec<u8>,
            mode: u32,
        },
    }

    /// `raw`, an entry's path, as a path inside the destination: its plain
    /// names, without `.`. `..`, a root or a prefix refuses the archive.
    fn inside(raw: &Path) -> AgentResult<PathBuf> {
        let mut relative = PathBuf::new();
        for component in raw.components() {
            match component {
                Component::Normal(name) => relative.push(name),
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                    return Err(import_error(format!(
                        "archive entry {raw:?} is not a path inside the destination"
                    )));
                }
            }
        }
        Ok(relative)
    }

    /// Every entry of the archive, checked, before anything is written.
    fn plan(archive: &Path) -> AgentResult<Vec<Planned>> {
        let file = File::open(archive).map_err(|e| {
            import_error(format!("Failed to open archive {}: {e}", archive.display()))
        })?;
        let mut tar = Archive::new(GzDecoder::new(file));
        let entries = tar
            .entries()
            .map_err(|e| import_error(format!("Failed to read archive entries: {e}")))?;
        let mut planned = Vec::new();
        for entry in entries {
            let mut entry =
                entry.map_err(|e| import_error(format!("Failed to read entry: {e}")))?;
            let raw = entry
                .path()
                .map_err(|e| import_error(format!("Failed to read entry path: {e}")))?
                .into_owned();
            let entry_type = entry.header().entry_type();
            let is_file = matches!(entry_type, EntryType::Regular | EntryType::Continuous);
            if !is_file && entry_type != EntryType::Directory {
                return Err(import_error(format!(
                    "archive entry {raw:?} is of type {entry_type:?}; a session archive holds \
                     only regular files and directories"
                )));
            }
            let path = inside(&raw)?;
            if !is_file {
                if !path.as_os_str().is_empty() {
                    planned.push(Planned::Dir(path));
                }
                continue;
            }
            if path.as_os_str().is_empty() {
                return Err(import_error(format!(
                    "archive entry {raw:?} names no file inside the destination"
                )));
            }
            let mode = entry
                .header()
                .mode()
                .map_err(|e| import_error(format!("archive entry {raw:?} has no mode: {e}")))?;
            let mut contents = Vec::new();
            entry
                .read_to_end(&mut contents)
                .map_err(|e| import_error(format!("Failed to read entry {raw:?}: {e}")))?;
            planned.push(Planned::File {
                path,
                contents,
                mode: mode & 0o777,
            });
        }
        refuse_overlaps(&planned)?;
        Ok(planned)
    }

    /// Each path at most once, and no file where another entry needs a
    /// directory (`a` as a file and `a/b`).
    fn refuse_overlaps(planned: &[Planned]) -> AgentResult<()> {
        let mut seen = std::collections::BTreeSet::new();
        let mut files = std::collections::BTreeSet::new();
        for item in planned {
            let (path, is_file) = match item {
                Planned::Dir(path) => (path, false),
                Planned::File { path, .. } => (path, true),
            };
            if !seen.insert(path.clone()) {
                return Err(import_error(format!(
                    "archive entry {path:?} appears more than once"
                )));
            }
            if is_file {
                files.insert(path.clone());
            }
        }
        for path in &seen {
            if let Some(file) = path.ancestors().skip(1).find(|parent| files.contains(*parent)) {
                return Err(import_error(format!(
                    "archive entry {path:?} lies below {file:?}, which the archive holds as a file"
                )));
            }
        }
        Ok(())
    }

    /// What already stands in the target must take what the archive holds
    /// without a refusal half-way: no link, file or special file where a
    /// directory goes, no directory or special file where a file goes. A link
    /// at a file's name is fine: it is replaced as a name.
    fn check_target(root: &Root, dir: &Path, planned: &[Planned]) -> AgentResult<()> {
        let refused = |path: &Path, what: &str| {
            import_error(format!(
                "cannot write {}: {what} stands there",
                path.display()
            ))
        };
        for item in planned {
            let (path, is_file) = match item {
                Planned::Dir(path) => (path, false),
                Planned::File { path, .. } => (path, true),
            };
            let target = dir.join(path);
            let found = Dir::existing_parent_of(root, &target)
                .map_err(|e| import_error(format!("cannot write {}: {e}", target.display())))?;
            let Some((parent, name)) = found else {
                continue;
            };
            let kind = parent
                .entry(&name)
                .map_err(|e| import_error(format!("cannot examine {}: {e}", target.display())))?;
            match (kind.map(|(kind, _)| kind), is_file) {
                (None, _) | (Some(EntryKind::Directory), false) => {}
                (Some(EntryKind::File | EntryKind::SymbolicLink), true) => {}
                (Some(EntryKind::Directory), true) => return Err(refused(&target, "a directory")),
                (Some(EntryKind::SymbolicLink), false) => {
                    return Err(refused(&target, "a symbolic link"));
                }
                (Some(EntryKind::File), false) => return Err(refused(&target, "a file")),
                (Some(EntryKind::Other), _) => return Err(refused(&target, "a special file")),
            }
        }
        Ok(())
    }

    pub(super) fn import(archive: &Path, root: &Path, dir: &Path) -> AgentResult<()> {
        let planned = plan(archive)?;

        std::fs::create_dir_all(root)
            .map_err(|e| import_error(format!("cannot create {}: {e}", root.display())))?;
        let root = Root::planned(root);
        let mut created = Vec::new();
        let refused = |path: &Path, e: beneath::DeliveryError| {
            import_error(format!("cannot write {}: {e}", path.display()))
        };
        // Everything that can refuse the import is checked before the first
        // directory or file is made.
        check_target(&root, dir, &planned)?;
        if let Err(e) = Dir::open(&root, dir, Some(&mut created)) {
            return Err(refused(dir, e));
        }
        for item in planned {
            match item {
                Planned::Dir(path) => {
                    let target = dir.join(&path);
                    if let Err(e) = Dir::open(&root, &target, Some(&mut created)) {
                        return Err(refused(&target, e));
                    }
                }
                Planned::File {
                    path,
                    contents,
                    mode,
                } => {
                    let target = dir.join(&path);
                    let (parent, name) = Dir::parent_of(&root, &target, Some(&mut created))
                        .map_err(|e| refused(&target, e))?;
                    parent
                        .replace(&name, &contents, &Permissions::from_mode(mode))
                        .map_err(|e| refused(&target, e))?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(not(unix))]
mod sys {
    use crate::traits::{AgentError, AgentResult};
    use std::path::Path;

    pub(super) fn export(_root: &Path, _dir: &Path, _archive: &Path) -> AgentResult<()> {
        Err(AgentError::SessionExportFailed(
            "session archives are exported only on Unix".to_string(),
        ))
    }

    pub(super) fn import(_archive: &Path, _root: &Path, _dir: &Path) -> AgentResult<()> {
        Err(AgentError::SessionImportFailed(
            "session archives are imported only on Unix".to_string(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    #[cfg(unix)]
    use std::fs::{self, write};
    #[cfg(unix)]
    use std::path::PathBuf;
    use tempfile::TempDir;

    /// Verifies directory export/import preserves files and structure.
    // Mutation: drop the `pending.push` of a directory in the export walk;
    // `subdir/file3.txt` is then missing after the import.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn test_export_import_roundtrip() {
        let temp = TempDir::new().unwrap();

        // Create source directory with test files
        let source_dir = temp.path().join("source");
        fs::create_dir(&source_dir).unwrap();
        write(source_dir.join("file1.txt"), "content1").unwrap();
        write(source_dir.join("file2.txt"), "content2").unwrap();

        let subdir = source_dir.join("subdir");
        fs::create_dir(&subdir).unwrap();
        write(subdir.join("file3.txt"), "content3").unwrap();

        // Export to archive
        let archive_path = temp.path().join("session.tar.gz");
        export_directory(temp.path(), &source_dir, &archive_path).await.unwrap();
        assert!(archive_path.exists());

        // Import to new directory
        let dest_dir = temp.path().join("dest");
        let result = import_directory(&archive_path, temp.path(), &dest_dir).await;
        assert!(result.is_ok(), "{result:?}");

        // Verify files were restored
        assert!(dest_dir.join("file1.txt").exists());
        assert!(dest_dir.join("file2.txt").exists());
        assert!(dest_dir.join("subdir/file3.txt").exists());

        let content1 = fs::read_to_string(dest_dir.join("file1.txt")).unwrap();
        assert_eq!(content1, "content1");
        let content3 = fs::read_to_string(dest_dir.join("subdir/file3.txt")).unwrap();
        assert_eq!(content3, "content3");
    }

    /// An archive whose entry path contains `..` is refused, and nothing is
    /// written outside `dest_dir`.
    ///
    /// `tar::Builder::append` validates paths at build time and refuses
    /// `..`, so this test patches the `..` path directly into the
    /// raw 512-byte header after a legitimate `set_path` — exactly the
    /// shape an archive made with the `tar(1)` CLI or another tool can have.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn import_rejects_parent_traversal_entry() {
        use flate2::write::GzEncoder;
        use std::io::Write;
        use tar::Header;

        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("parent.tar.gz");
        let outside_marker = temp.path().join("MARKER_OUTSIDE_DEST.txt");

        // Build the archive bytes by hand, then gzip them. tar headers
        // are fixed 512-byte records; the `name` field at offset 0 is a
        // 100-byte zero-terminated string.
        let mut header = Header::new_ustar();
        header.set_path("placeholder").unwrap();
        let payload = b"made-up" as &[u8];
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        // Overwrite the name field with a path whose `..` component leaves
        // the destination.
        let dotdot_name = b"../MARKER_OUTSIDE_DEST.txt";
        let bytes = header.as_mut_bytes();
        for b in bytes[..100].iter_mut() {
            *b = 0;
        }
        bytes[..dotdot_name.len()].copy_from_slice(dotdot_name);
        header.set_cksum();

        let f = File::create(&archive_path).unwrap();
        let mut encoder = GzEncoder::new(f, flate2::Compression::default());
        encoder.write_all(header.as_bytes()).unwrap();
        encoder.write_all(payload).unwrap();
        let pad_len = (512 - (payload.len() % 512)) % 512;
        if pad_len > 0 {
            encoder.write_all(&vec![0u8; pad_len]).unwrap();
        }
        // Two zero-filled 512-byte blocks terminate the archive.
        encoder.write_all(&[0u8; 1024]).unwrap();
        encoder.finish().unwrap();

        let dest_dir = temp.path().join("dest");
        let result = import_directory(&archive_path, temp.path(), &dest_dir).await;
        assert!(
            result.is_err(),
            "import_directory must refuse parent-traversal entry"
        );
        assert!(
            !outside_marker.exists(),
            "the import wrote {:?} outside dest_dir",
            outside_marker
        );
    }

    /// An archive that contains a symbolic link pointing outside `dest_dir`,
    /// followed by a file under that link, is refused at the link entry.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn import_rejects_symlink_entry() {
        use flate2::write::GzEncoder;
        use tar::{Builder, EntryType, Header};

        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("link.tar.gz");
        let outside_marker = temp.path().join("VICTIM_FILE.txt");

        let f = File::create(&archive_path).unwrap();
        let encoder = GzEncoder::new(f, flate2::Compression::default());
        {
            let mut tar = Builder::new(encoder);
            // Step 1: a symlink named `escape` pointing to the parent
            // directory (well outside dest_dir on extraction).
            let mut link = Header::new_gnu();
            link.set_path("escape").unwrap();
            link.set_size(0);
            link.set_entry_type(EntryType::Symlink);
            link.set_link_name(outside_marker.parent().unwrap()).unwrap();
            link.set_mode(0o777);
            link.set_cksum();
            tar.append(&link, &b""[..]).unwrap();
            // Step 2: a regular file targeted *through* the symlink.
            let mut header = Header::new_gnu();
            header.set_path("escape/VICTIM_FILE.txt").unwrap();
            let payload = b"made-up" as &[u8];
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append(&header, payload).unwrap();
            tar.finish().unwrap();
        }

        let dest_dir = temp.path().join("dest_sym");
        let result = import_directory(&archive_path, temp.path(), &dest_dir).await;
        assert!(
            result.is_err(),
            "import_directory must refuse symlink entry"
        );
        assert!(
            !outside_marker.exists(),
            "the import wrote {:?} outside dest_dir through a link entry",
            outside_marker
        );
    }

    #[cfg(unix)]
    /// Every entry of the gzip-compressed tar archive at `archive`: its path,
    /// its type and its bytes.
    fn archive_entries(archive: &Path) -> Vec<(PathBuf, tar::EntryType, Vec<u8>)> {
        use std::io::Read as _;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(File::open(archive).unwrap()));
        tar.entries()
            .unwrap()
            .map(|entry| {
                let mut entry = entry.unwrap();
                let path = entry.path().unwrap().into_owned();
                let kind = entry.header().entry_type();
                let mut bytes = Vec::new();
                entry.read_to_end(&mut bytes).unwrap();
                (path, kind, bytes)
            })
            .collect()
    }

    #[cfg(unix)]
    /// Every path below `dir`, relative to it, with a symbolic link listed
    /// as a link and never followed.
    fn listing(dir: &Path) -> Vec<(PathBuf, String)> {
        let mut found = Vec::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(here) = pending.pop() {
            let Ok(entries) = fs::read_dir(&here) else {
                continue;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                let metadata = fs::symlink_metadata(&path).unwrap();
                let what = if metadata.file_type().is_symlink() {
                    format!("link to {}", fs::read_link(&path).unwrap().display())
                } else if metadata.is_dir() {
                    pending.push(path.clone());
                    "dir".to_string()
                } else {
                    format!("file {:?}", fs::read(&path).unwrap())
                };
                found.push((path.strip_prefix(dir).unwrap().to_path_buf(), what));
            }
        }
        found.sort();
        found
    }

    /// A home with a session directory `home/.agent` holding a file, and a
    /// separate directory with made-up content no export may read.
    #[cfg(unix)]
    struct Fixture {
        _temp: TempDir,
        home: PathBuf,
        dir: PathBuf,
        outside: PathBuf,
        outside_text: String,
    }

    #[cfg(unix)]
    impl Fixture {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let home = temp.path().join("home");
            let dir = home.join(".agent");
            fs::create_dir_all(&dir).unwrap();
            write(dir.join("session.jsonl"), "made-up session").unwrap();
            let outside = temp.path().join("outside");
            fs::create_dir_all(outside.join("nested")).unwrap();
            let outside_text = format!("not-in-the-home-{}", uuid::Uuid::new_v4());
            write(outside.join("file.txt"), &outside_text).unwrap();
            write(outside.join("nested").join("deep.txt"), &outside_text).unwrap();
            Self {
                _temp: temp,
                home,
                dir,
                outside,
                outside_text,
            }
        }

        fn archive(&self) -> PathBuf {
            self.home.join("session.tar.gz")
        }
    }

    /// An export refuses a home that is itself a symbolic link, and writes
    /// no archive.
    // Mutation: plan the root at the home's resolved path and open the
    // resolved `dir` below it (`Root::planned(root.canonicalize()?)`,
    // `Dir::open(.., &dir.canonicalize()?, None)`); the export then
    // succeeds.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_refuses_a_home_that_is_a_symbolic_link() {
        let fixture = Fixture::new();
        let linked_home = fixture.home.with_file_name("linked-home");
        std::os::unix::fs::symlink(&fixture.home, &linked_home).unwrap();
        let archive = fixture.outside.join("session.tar.gz");

        let result = export_directory(&linked_home, &linked_home.join(".agent"), &archive).await;

        assert!(result.is_err(), "{result:?}");
        assert!(!archive.exists());
    }

    /// An export refuses a directory reached through a symbolic link between
    /// the home and it.
    // Mutation: open `dir` as its own root, `Dir::open(&Root::planned(
    // std::fs::canonicalize(dir)?), ..)`, which resolves the links on the
    // way, in place of `Dir::open(&root, dir, None)`; the export then
    // succeeds.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_refuses_a_link_between_the_home_and_the_directory() {
        let fixture = Fixture::new();
        let real = fixture.outside.join("real-parent");
        fs::create_dir_all(real.join("sessions")).unwrap();
        write(real.join("sessions").join("x.txt"), &fixture.outside_text).unwrap();
        std::os::unix::fs::symlink(&real, fixture.home.join("parent")).unwrap();

        let result = export_directory(
            &fixture.home,
            &fixture.home.join("parent").join("sessions"),
            &fixture.archive(),
        )
        .await;

        assert!(result.is_err(), "{result:?}");
        assert!(!fixture.archive().exists());
    }

    /// An export refuses a directory that is itself a symbolic link.
    // Mutation: plan `dir` itself as the root (`Root::planned(dir)` after
    // resolving it with `dir.canonicalize()`); the export then packs the
    // outside directory.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_refuses_a_directory_that_is_a_symbolic_link() {
        let fixture = Fixture::new();
        std::os::unix::fs::symlink(&fixture.outside, fixture.home.join(".linked")).unwrap();

        let result = export_directory(
            &fixture.home,
            &fixture.home.join(".linked"),
            &fixture.archive(),
        )
        .await;

        assert!(result.is_err(), "{result:?}");
        assert!(!fixture.archive().exists());
    }

    /// An export never reads through a symbolic link inside the directory:
    /// a link to a file and a link to a directory outside it are left out,
    /// and the export still succeeds.
    // Mutation: for `EntryKind::SymbolicLink`, open the name with
    // `std::fs::File::open` (following it) and pack it; the archive then
    // holds the outside text.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_leaves_out_symbolic_links_inside_the_directory() {
        let fixture = Fixture::new();
        std::os::unix::fs::symlink(
            fixture.outside.join("file.txt"),
            fixture.dir.join("to-file"),
        )
        .unwrap();
        std::os::unix::fs::symlink(&fixture.outside, fixture.dir.join("to-dir")).unwrap();

        export_directory(&fixture.home, &fixture.dir, &fixture.archive())
            .await
            .expect("links are left out, not errors");

        let entries = archive_entries(&fixture.archive());
        let names: Vec<_> = entries.iter().map(|(path, _, _)| path.clone()).collect();
        assert_eq!(names, [PathBuf::from("session.jsonl")], "{names:?}");
        for (path, kind, bytes) in &entries {
            assert_eq!(*kind, tar::EntryType::Regular, "{path:?}");
            assert!(
                !String::from_utf8_lossy(bytes).contains(&fixture.outside_text),
                "{path:?} holds the outside text"
            );
        }
    }

    /// An export leaves out a file with a second hard link: its other name
    /// may be anywhere.
    // Mutation: drop the `nlink() > 1` check in `append_file`; the archive
    // then holds `linked.txt` with the outside text.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_leaves_out_a_file_with_another_hard_link() {
        let fixture = Fixture::new();
        fs::hard_link(
            fixture.outside.join("file.txt"),
            fixture.dir.join("linked.txt"),
        )
        .unwrap();

        export_directory(&fixture.home, &fixture.dir, &fixture.archive())
            .await
            .expect("a hard-linked file is left out, not an error");

        let entries = archive_entries(&fixture.archive());
        assert!(
            entries.iter().all(|(path, _, bytes)| path != Path::new("linked.txt")
                && !String::from_utf8_lossy(bytes).contains(&fixture.outside_text)),
            "{:?}",
            entries.iter().map(|(path, _, _)| path).collect::<Vec<_>>()
        );
    }

    /// An export packs regular files and nested directories with their
    /// contents, as paths relative to the directory.
    // Mutation: skip `append_dir` for nested directories; the `nested`
    // directory entry is then missing.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_packs_files_and_nested_directories() {
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.dir.join("nested").join("deeper")).unwrap();
        write(
            fixture.dir.join("nested").join("deeper").join("a.txt"),
            "made-up a",
        )
        .unwrap();

        export_directory(&fixture.home, &fixture.dir, &fixture.archive()).await.unwrap();

        let entries = archive_entries(&fixture.archive());
        let find = |name: &str| {
            entries
                .iter()
                .find(|(path, _, _)| path == Path::new(name))
                .unwrap_or_else(|| panic!("{name} is packed: {entries:?}"))
        };
        assert_eq!(find("session.jsonl").2, b"made-up session");
        assert_eq!(find("nested").1, tar::EntryType::Directory);
        assert_eq!(find("nested/deeper").1, tar::EntryType::Directory);
        assert_eq!(find("nested/deeper/a.txt").2, b"made-up a");
    }

    /// An export creates its archive as a new file: a symbolic link standing
    /// at the archive's path fails the export and its target is unchanged.
    // Mutation: create the archive with `File::create` (no `create_new`, no
    // `O_NOFOLLOW`); the export then writes through the link.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_export_never_writes_through_a_link_at_the_archive_path() {
        let fixture = Fixture::new();
        let target = fixture.outside.join("file.txt");
        std::os::unix::fs::symlink(&target, fixture.archive()).unwrap();

        let result = export_directory(&fixture.home, &fixture.dir, &fixture.archive()).await;

        assert!(result.is_err(), "{result:?}");
        assert_eq!(fs::read_to_string(&target).unwrap(), fixture.outside_text);
        assert!(fs::symlink_metadata(fixture.archive()).unwrap().file_type().is_symlink());
    }

    #[cfg(unix)]
    /// A raw tar entry: `name` written straight into the header's name field,
    /// so any path can be built, `..` and absolute ones included.
    struct RawEntry<'a> {
        name: &'a [u8],
        kind: tar::EntryType,
        link: Option<&'a str>,
        payload: &'a [u8],
    }

    #[cfg(unix)]
    fn raw_archive(path: &Path, entries: &[RawEntry<'_>]) {
        use std::io::Write as _;
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(path).unwrap(),
            flate2::Compression::default(),
        );
        for entry in entries {
            let mut header = tar::Header::new_gnu();
            header.set_path("placeholder").unwrap();
            header.set_size(entry.payload.len() as u64);
            header.set_mode(0o644);
            header.set_entry_type(entry.kind);
            if let Some(link) = entry.link {
                header.set_link_name(link).unwrap();
            }
            let bytes = header.as_mut_bytes();
            bytes[..100].fill(0);
            bytes[..entry.name.len()].copy_from_slice(entry.name);
            header.set_cksum();
            encoder.write_all(header.as_bytes()).unwrap();
            encoder.write_all(entry.payload).unwrap();
            encoder.write_all(&vec![0u8; (512 - entry.payload.len() % 512) % 512]).unwrap();
        }
        encoder.write_all(&[0u8; 1024]).unwrap();
        encoder.finish().unwrap();
    }

    #[cfg(unix)]
    fn file_entry<'a>(name: &'a [u8], payload: &'a [u8]) -> RawEntry<'a> {
        RawEntry {
            name,
            kind: tar::EntryType::Regular,
            link: None,
            payload,
        }
    }

    /// An import refuses an archive holding a link, a hard link, a `..` path,
    /// an absolute path, a path twice or a file where another entry needs a
    /// directory, and writes nothing at all: not even the valid entries
    /// before the refused one.
    // Mutation: write each entry as it is read (one pass) instead of
    // checking the whole archive first; `first.txt` then appears in the
    // destination.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_import_refuses_links_and_paths_outside_and_writes_nothing() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let dest = home.join(".agent");
        fs::create_dir_all(&dest).unwrap();
        write(dest.join("keep.txt"), "made-up kept").unwrap();
        let absolute = temp.path().join("absolute.txt");
        let absolute_name = absolute.to_str().unwrap().as_bytes().to_vec();
        assert!(
            absolute_name.len() < 100,
            "the temporary directory's path fits a tar name field: {absolute:?}"
        );
        let cases: Vec<(&str, RawEntry<'_>)> = vec![
            (
                "symbolic link",
                RawEntry {
                    name: b"escape",
                    kind: tar::EntryType::Symlink,
                    link: Some("/"),
                    payload: b"",
                },
            ),
            (
                "hard link",
                RawEntry {
                    name: b"hard",
                    kind: tar::EntryType::Link,
                    link: Some("first.txt"),
                    payload: b"",
                },
            ),
            ("parent path", file_entry(b"../parent.txt", b"made-up")),
            ("absolute path", file_entry(&absolute_name, b"made-up")),
            (
                "the same path twice",
                file_entry(b"first.txt", b"made-up again"),
            ),
            (
                "a file where a directory is needed",
                file_entry(b"first.txt/inner.txt", b"made-up"),
            ),
        ];
        let before = listing(temp.path());
        for (what, bad) in cases {
            let archive = temp.path().join("refused.tar.gz");
            raw_archive(
                &archive,
                &[
                    RawEntry {
                        name: b"sub",
                        kind: tar::EntryType::Directory,
                        link: None,
                        payload: b"",
                    },
                    file_entry(b"first.txt", b"made-up first"),
                    bad,
                    file_entry(b"last.txt", b"made-up last"),
                ],
            );

            let result = import_directory(&archive, &home, &dest).await;

            assert!(result.is_err(), "{what}: {result:?}");
            fs::remove_file(&archive).unwrap();
            assert_eq!(listing(temp.path()), before, "{what}: nothing is written");
        }
    }

    /// An import whose entries do not fit what already stands in the target
    /// (a file where the archive has a directory, a directory where it has a
    /// file) is refused before anything is written.
    // Mutation: drop the `check_target` call in `import`; `first.txt` (and
    // the directory `made`) are then written before the refusal.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_import_that_does_not_fit_the_target_writes_nothing() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        let dest = home.join(".agent");
        fs::create_dir_all(dest.join("taken")).unwrap();
        write(dest.join("blocked"), "made-up file in a directory's place").unwrap();
        let before = listing(temp.path());
        let cases: Vec<(&str, Vec<RawEntry<'_>>)> = vec![
            (
                "a file where the archive has a directory",
                vec![
                    file_entry(b"first.txt", b"made-up first"),
                    RawEntry {
                        name: b"made",
                        kind: tar::EntryType::Directory,
                        link: None,
                        payload: b"",
                    },
                    file_entry(b"blocked/inner.txt", b"made-up"),
                ],
            ),
            (
                "a directory where the archive has a file",
                vec![
                    file_entry(b"first.txt", b"made-up first"),
                    file_entry(b"taken", b"made-up"),
                ],
            ),
        ];
        for (what, entries) in cases {
            let archive = temp.path().join("refused.tar.gz");
            raw_archive(&archive, &entries);
            let result = import_directory(&archive, &home, &dest).await;
            assert!(result.is_err(), "{what}: {result:?}");
            fs::remove_file(&archive).unwrap();
            assert_eq!(listing(temp.path()), before, "{what}: nothing is written");
        }
    }

    /// An import replaces a symbolic link standing at a file's name as a
    /// name: the name becomes a regular file with the archive's bytes, and
    /// the link's target is unchanged.
    // Mutation: write files with `std::fs::write(dest.join(path))`, which
    // follows the link; the outside file then holds the archive's bytes.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_import_replaces_a_link_at_a_file_name_and_never_writes_through_it() {
        let fixture = Fixture::new();
        let target = fixture.outside.join("file.txt");
        std::os::unix::fs::symlink(&target, fixture.dir.join("planted")).unwrap();
        let archive = fixture.outside.join("import.tar.gz");
        raw_archive(
            &archive,
            &[file_entry(b"planted", b"made-up from the archive")],
        );

        import_directory(&archive, &fixture.home, &fixture.dir).await.unwrap();

        let planted = fixture.dir.join("planted");
        assert!(fs::symlink_metadata(&planted).unwrap().file_type().is_file());
        assert_eq!(fs::read(&planted).unwrap(), b"made-up from the archive");
        assert_eq!(fs::read_to_string(&target).unwrap(), fixture.outside_text);
    }

    /// An import refuses a symbolic link standing in a directory's place,
    /// and writes nothing into the directory it points to.
    // Mutation: create parents with `std::fs::create_dir_all` and write by
    // path; the file then lands in the outside directory.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn an_import_refuses_a_link_in_a_directory_place() {
        let fixture = Fixture::new();
        std::os::unix::fs::symlink(&fixture.outside, fixture.dir.join("sub")).unwrap();
        let before = listing(&fixture.outside);
        let archive = fixture.home.join("import.tar.gz");
        raw_archive(&archive, &[file_entry(b"sub/new.txt", b"made-up new")]);

        let result = import_directory(&archive, &fixture.home, &fixture.dir).await;

        assert!(result.is_err(), "{result:?}");
        assert_eq!(listing(&fixture.outside), before);
    }

    /// A normal archive round-trips into another home, files, directories
    /// and permission bits included.
    // Mutation: pass a fixed `0o644` to `Permissions::from_mode` in the
    // import; the script then loses its execute bits.
    #[cfg(unix)]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_session_archive_round_trips_into_another_home() {
        use std::os::unix::fs::PermissionsExt as _;
        let fixture = Fixture::new();
        fs::create_dir_all(fixture.dir.join("nested").join("empty")).unwrap();
        write(fixture.dir.join("nested").join("run.sh"), "made-up script").unwrap();
        fs::set_permissions(
            fixture.dir.join("nested").join("run.sh"),
            fs::Permissions::from_mode(0o750),
        )
        .unwrap();
        export_directory(&fixture.home, &fixture.dir, &fixture.archive()).await.unwrap();

        let other = TempDir::new().unwrap();
        let other_home = other.path().join("home");
        let other_dir = other_home.join(".agent");
        import_directory(&fixture.archive(), &other_home, &other_dir).await.unwrap();

        assert_eq!(
            fs::read_to_string(other_dir.join("session.jsonl")).unwrap(),
            "made-up session"
        );
        assert_eq!(
            fs::read_to_string(other_dir.join("nested").join("run.sh")).unwrap(),
            "made-up script"
        );
        assert!(other_dir.join("nested").join("empty").is_dir());
        let mode = fs::metadata(other_dir.join("nested").join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o750);
    }
}
