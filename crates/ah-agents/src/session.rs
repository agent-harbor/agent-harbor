// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/// Session archive export/import functionality
///
/// Both helpers take the adapter's `credential_paths()` list. An export
/// leaves those files out and an import refuses an archive that holds one:
/// an archive is shared for debugging and collaboration, and credentials
/// reach a session only through credential copying, never through an
/// imported archive (docs/contributors/how-to-add-support-for-new-agents.md
/// § 5.2).
use crate::traits::{AgentError, AgentResult};
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use std::fs::File;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use tar::{Archive, Builder, EntryType};
use tracing::{debug, info, warn};

/// Maps HOME-relative credential paths onto the directory being archived.
///
/// `credential_paths()` returns paths relative to the agent's HOME, while
/// an archive holds paths relative to the directory it was made from (for
/// Claude, `~/.claude`). A credential path under `archived_dir` becomes the
/// path relative to it (`.claude/.credentials.json` → `.credentials.json`);
/// one outside it is dropped, since the archive cannot reach it. When
/// `archived_dir` itself lies inside a credential path, the result holds
/// the empty path, which covers every entry.
///
/// The comparison is lexical: callers pass an `archived_dir` derived from
/// `home_dir` (`config_dir(home)`, `state_dir(home)` or `home` itself).
pub(crate) fn credential_paths_relative_to(
    home_dir: &Path,
    archived_dir: &Path,
    credential_paths: &[PathBuf],
) -> Vec<PathBuf> {
    let archived_dir = normalize(archived_dir);
    credential_paths
        .iter()
        .filter_map(|path| {
            let absolute = normalize(&home_dir.join(path));
            if let Ok(relative) = absolute.strip_prefix(&archived_dir) {
                Some(relative.to_path_buf())
            } else if archived_dir.starts_with(&absolute) {
                Some(PathBuf::new())
            } else {
                None
            }
        })
        .collect()
}

/// Drops `.` components, so `./a/b` and `a/b` compare equal.
fn normalize(path: &Path) -> PathBuf {
    path.components().filter(|c| !matches!(c, Component::CurDir)).collect()
}

/// Whether `relative` (an archive path) is a credential path or lies under
/// one; a credential path may name a directory.
///
/// Components compare the way a permissive filesystem resolves names, on
/// every platform: with ASCII case folded (on the macOS and Windows defaults
/// `.Credentials.json` is the file `.credentials.json`) and without trailing
/// dots and spaces (Windows opens `.credentials.json.` and
/// `.credentials.json ` as `.credentials.json`). Refusing a Linux entry that
/// differs from a credential path only in those ways costs nothing.
pub(crate) fn is_credential_path(relative: &Path, credential_paths: &[PathBuf]) -> bool {
    let relative = normalize(relative);
    let relative: Vec<_> = relative.components().collect();
    credential_paths.iter().any(|credential| {
        let credential = normalize(credential);
        let credential: Vec<_> = credential.components().collect();
        credential.len() <= relative.len()
            && credential.iter().zip(&relative).all(|(c, r)| {
                trim_trailing_dots_and_spaces(c.as_os_str().as_encoded_bytes())
                    .eq_ignore_ascii_case(trim_trailing_dots_and_spaces(
                        r.as_os_str().as_encoded_bytes(),
                    ))
            })
    })
}

/// A name component without its trailing dots and spaces, which Windows
/// drops when it opens a file
/// (<https://learn.microsoft.com/en-us/windows/win32/fileio/naming-a-file#naming-conventions>).
fn trim_trailing_dots_and_spaces(component: &[u8]) -> &[u8] {
    let end = component.iter().rposition(|b| *b != b'.' && *b != b' ').map_or(0, |i| i + 1);
    &component[..end]
}

/// Appends `source_dir` to `tar` under `archive_root`, leaving out every
/// path in `excluded` (relative to `source_dir`) and, for a directory, all
/// it holds.
///
/// It walks the tree the way `tar::Builder::append_dir_all` does; that
/// helper has no filter, so the walk is spelled out here. `follow_symlinks`
/// must match the builder's setting: with `true` (the builder's default) a
/// symlink is archived as what it points to and a symlink to a directory is
/// descended into; with `false` a symlink is archived as a link.
pub(crate) fn append_dir_excluding<W: Write>(
    tar: &mut Builder<W>,
    source_dir: &Path,
    archive_root: &Path,
    excluded: &[PathBuf],
    follow_symlinks: bool,
) -> std::io::Result<()> {
    let mut stack = vec![source_dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        let relative = path.strip_prefix(source_dir).map_err(std::io::Error::other)?;
        if is_credential_path(relative, excluded) {
            debug!(
                "Leaving credential path {:?} out of the session archive",
                relative
            );
            continue;
        }
        let name = archive_root.join(relative);
        let is_dir = if path == source_dir || follow_symlinks {
            path.is_dir()
        } else {
            std::fs::symlink_metadata(&path)?.is_dir()
        };
        if is_dir {
            for entry in std::fs::read_dir(&path)? {
                stack.push(entry?.path());
            }
            tar.append_dir(&name, &path)?;
        } else {
            tar.append_path_with_name(&path, &name)?;
        }
    }
    Ok(())
}

/// Export a directory to a compressed tar.gz archive
///
/// Creates an archive containing all files and subdirectories from `source_dir`,
/// except the files `credential_paths` names. `credential_paths` is the
/// adapter's `credential_paths()` list, relative to `home_dir`; entries that
/// fall outside `source_dir` do not matter here.
/// The archive will be created at `dest_path` with .tar.gz extension.
pub async fn export_directory(
    source_dir: &Path,
    dest_path: &Path,
    home_dir: &Path,
    credential_paths: &[PathBuf],
) -> AgentResult<()> {
    info!("Exporting session from {:?} to {:?}", source_dir, dest_path);

    if !source_dir.exists() {
        return Err(AgentError::SessionExportFailed(format!(
            "Source directory does not exist: {:?}",
            source_dir
        )));
    }

    // Create parent directory for archive if it doesn't exist
    if let Some(parent) = dest_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }

    let excluded = credential_paths_relative_to(home_dir, source_dir, credential_paths);

    // Use blocking IO for tar operations
    let source_dir = source_dir.to_path_buf();
    let dest_path = dest_path.to_path_buf();

    tokio::task::spawn_blocking(move || {
        let file = File::create(&dest_path).map_err(|e| {
            AgentError::SessionExportFailed(format!("Failed to create archive file: {}", e))
        })?;

        let encoder = GzEncoder::new(file, Compression::default());
        let mut tar = Builder::new(encoder);

        // Add all files from source directory except the credential files
        append_dir_excluding(&mut tar, &source_dir, Path::new("."), &excluded, true).map_err(
            |e| AgentError::SessionExportFailed(format!("Failed to add files to archive: {}", e)),
        )?;

        tar.finish().map_err(|e| {
            AgentError::SessionExportFailed(format!("Failed to finalize archive: {}", e))
        })?;

        debug!("Session export completed successfully");
        Ok(())
    })
    .await
    .map_err(|e| AgentError::SessionExportFailed(format!("Task join error: {}", e)))?
}

/// Import a compressed tar.gz archive to a directory
///
/// Extracts all files from the archive at `archive_path` into `dest_dir`.
/// The destination directory will be created if it doesn't exist.
/// `credential_paths` is the adapter's `credential_paths()` list, relative
/// to `home_dir`: an archive that holds an entry at one of those paths is
/// refused, so it cannot replace the session's credential. Every entry is
/// checked before any is extracted, so a refused archive writes nothing.
pub async fn import_directory(
    archive_path: &Path,
    dest_dir: &Path,
    home_dir: &Path,
    credential_paths: &[PathBuf],
) -> AgentResult<()> {
    info!(
        "Importing session from {:?} to {:?}",
        archive_path, dest_dir
    );

    if !archive_path.exists() {
        return Err(AgentError::SessionImportFailed(format!(
            "Archive file does not exist: {:?}",
            archive_path
        )));
    }

    let refused = credential_paths_relative_to(home_dir, dest_dir, credential_paths);

    // Create destination directory
    tokio::fs::create_dir_all(dest_dir).await?;

    // Use blocking IO for tar operations
    let archive_path = archive_path.to_path_buf();
    let dest_dir = dest_dir.to_path_buf();

    tokio::task::spawn_blocking(move || {
        let open = || -> AgentResult<Archive<GzDecoder<File>>> {
            let file = File::open(&archive_path).map_err(|e| {
                AgentError::SessionImportFailed(format!("Failed to open archive: {}", e))
            })?;
            Ok(Archive::new(GzDecoder::new(file)))
        };

        // First pass: check every entry before extracting any, so a
        // refused archive writes nothing to `dest_dir`.
        let mut archive = open()?;
        for entry in archive.entries().map_err(|e| {
            AgentError::SessionImportFailed(format!("Failed to read archive entries: {}", e))
        })? {
            let entry = entry.map_err(|e| {
                AgentError::SessionImportFailed(format!("Failed to read entry: {}", e))
            })?;
            check_import_entry(&entry, &refused)?;
        }

        // Second pass: extract. Each entry is checked again, so an archive
        // file that changed after the first pass is still refused at its
        // first bad entry.
        let mut archive = open()?;
        archive.set_overwrite(true);
        archive.set_preserve_permissions(false);
        let entries = archive.entries().map_err(|e| {
            AgentError::SessionImportFailed(format!("Failed to read archive entries: {}", e))
        })?;
        for entry in entries {
            let mut entry = entry.map_err(|e| {
                AgentError::SessionImportFailed(format!("Failed to read entry: {}", e))
            })?;
            check_import_entry(&entry, &refused)?;

            // `unpack_in` performs its own containment check and refuses
            // to follow attacker-planted symlinks already present at the
            // destination — together with the component check in
            // `check_import_entry` this is the belt-and-braces zip-slip
            // defense.
            entry.unpack_in(&dest_dir).map_err(|e| {
                AgentError::SessionImportFailed(format!("Failed to extract entry: {}", e))
            })?;
        }

        debug!("Session import completed successfully");
        Ok(())
    })
    .await
    .map_err(|e| AgentError::SessionImportFailed(format!("Task join error: {}", e)))?
}

/// Refuses an archive entry that a session import must not write.
///
/// Per-entry containment + symlink/hardlink rejection (tar/zip-slip).
///
/// `Archive::unpack` will happily create symlinks pointing
/// outside `dest_dir`; a follow-up regular-file entry inside the
/// archive can then write through that symlink and clobber host
/// files (e.g. `~/.ssh/authorized_keys`). Session archives have
/// no legitimate need for symlinks or hardlinks, so we reject
/// those entry types outright and also enforce that every
/// regular-file path resolves under `dest_dir` with no parent
/// traversal or absolute prefix. An entry at one of the `refused`
/// credential paths (relative to `dest_dir`) is refused too.
fn check_import_entry<R: std::io::Read>(
    entry: &tar::Entry<'_, R>,
    refused: &[PathBuf],
) -> AgentResult<()> {
    // Reject symlinks/hardlinks before any FS side effect: even
    // if the link target *looks* safe, link-then-write is the
    // canonical tar-slip vector.
    let entry_type = entry.header().entry_type();
    if matches!(
        entry_type,
        EntryType::Symlink | EntryType::Link | EntryType::Fifo | EntryType::Block | EntryType::Char
    ) {
        let raw_path = entry.path().ok();
        warn!(
            "Refusing to extract non-regular tar entry (type={:?}, path={:?})",
            entry_type, raw_path
        );
        return Err(AgentError::SessionImportFailed(format!(
            "archive contains a non-regular entry of type {:?} which is not allowed in session archives",
            entry_type
        )));
    }

    let raw_path = entry.path().map_err(|e| {
        AgentError::SessionImportFailed(format!("Failed to read entry path: {}", e))
    })?;
    // Forbid absolute paths, drive prefixes, and any `..`
    // component. `tar`'s own `unpack_in` does some of this but
    // we are explicit so future crate-level changes can't
    // silently weaken the contract.
    for comp in raw_path.components() {
        match comp {
            Component::Normal(_) | Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AgentError::SessionImportFailed(format!(
                    "archive entry escapes destination: {:?}",
                    raw_path
                )));
            }
        }
    }

    // Credentials reach a session only through credential copying
    // (how-to-add-support-for-new-agents.md § 5.2): refuse the
    // archive before this entry can replace the session's own.
    if is_credential_path(&raw_path, refused) {
        warn!(
            "Refusing session archive entry at credential path {:?}",
            raw_path
        );
        return Err(AgentError::SessionImportFailed(format!(
            "archive entry {:?} is at a credential path; session archives must not carry credentials",
            raw_path
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, write};
    use tempfile::TempDir;

    /// Verifies directory export/import preserves files and structure.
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
        export_directory(&source_dir, &archive_path, temp.path(), &[]).await.unwrap();
        assert!(archive_path.exists());

        // Import to new directory
        let dest_dir = temp.path().join("dest");
        let result = import_directory(&archive_path, &dest_dir, temp.path(), &[]).await;
        assert!(result.is_ok());

        // Verify files were restored
        assert!(dest_dir.join("file1.txt").exists());
        assert!(dest_dir.join("file2.txt").exists());
        assert!(dest_dir.join("subdir/file3.txt").exists());

        let content1 = fs::read_to_string(dest_dir.join("file1.txt")).unwrap();
        assert_eq!(content1, "content1");
    }

    /// Zip-slip regression: an archive whose entry path contains `..`
    /// must be refused. Prior to the fix `Archive::unpack` would happily
    /// write the entry to a path resolving outside `dest_dir`,
    /// clobbering an arbitrary host file.
    ///
    /// `tar::Builder::append` validates paths at build time and refuses
    /// `..`, so this test patches the malicious path directly into the
    /// raw 512-byte header after a legitimate `set_path` — exactly the
    /// shape a malicious archive crafted with the `tar(1)` CLI or a
    /// non-Rust tarball would have on the wire.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn import_rejects_parent_traversal_entry() {
        use flate2::write::GzEncoder;
        use std::io::Write;
        use tar::Header;

        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("evil.tar.gz");
        let outside_marker = temp.path().join("MARKER_OUTSIDE_DEST.txt");

        // Build the archive bytes by hand, then gzip them. tar headers
        // are fixed 512-byte records; the `name` field at offset 0 is a
        // 100-byte zero-terminated string.
        let mut header = Header::new_ustar();
        header.set_path("placeholder").unwrap();
        let payload = b"pwned" as &[u8];
        header.set_size(payload.len() as u64);
        header.set_mode(0o644);
        // Overwrite the name field with a parent-traversal path. The
        // `..` component is the canonical zip-slip vector.
        let malicious_name = b"../MARKER_OUTSIDE_DEST.txt";
        let bytes = header.as_mut_bytes();
        for b in bytes[..100].iter_mut() {
            *b = 0;
        }
        bytes[..malicious_name.len()].copy_from_slice(malicious_name);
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
        let result = import_directory(&archive_path, &dest_dir, temp.path(), &[]).await;
        assert!(
            result.is_err(),
            "import_directory must refuse parent-traversal entry"
        );
        assert!(
            !outside_marker.exists(),
            "zip-slip wrote {:?} outside dest_dir",
            outside_marker
        );
    }

    /// Zip-slip-via-symlink regression: an archive that contains a
    /// symlink pointing outside `dest_dir` (followed by a file written
    /// through that symlink) must be refused at the symlink entry.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn import_rejects_symlink_entry() {
        use flate2::write::GzEncoder;
        use tar::{Builder, Header};

        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("evil_link.tar.gz");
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
            let payload = b"pwned" as &[u8];
            header.set_size(payload.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append(&header, payload).unwrap();
            tar.finish().unwrap();
        }

        let dest_dir = temp.path().join("dest_sym");
        let result = import_directory(&archive_path, &dest_dir, temp.path(), &[]).await;
        assert!(
            result.is_err(),
            "import_directory must refuse symlink entry"
        );
        assert!(
            !outside_marker.exists(),
            "symlink-zip-slip wrote {:?} outside dest_dir",
            outside_marker
        );
    }

    /// Lists the entry paths of a session archive, with `./` prefixes
    /// dropped, so a test can assert what an export carries.
    fn archive_entry_paths(archive_path: &Path) -> Vec<std::path::PathBuf> {
        let mut archive = Archive::new(GzDecoder::new(File::open(archive_path).unwrap()));
        archive
            .entries()
            .unwrap()
            .map(|entry| {
                entry
                    .unwrap()
                    .path()
                    .unwrap()
                    .components()
                    .filter(|c| !matches!(c, Component::CurDir))
                    .collect()
            })
            .collect()
    }

    /// Writes a gzipped tar of regular files, in the order given.
    fn write_archive(archive_path: &Path, files: &[(&str, &[u8])]) {
        let encoder = GzEncoder::new(File::create(archive_path).unwrap(), Compression::default());
        let mut tar = Builder::new(encoder);
        for (name, payload) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(payload.len() as u64);
            header.set_mode(0o600);
            header.set_cksum();
            tar.append_data(&mut header, name, *payload).unwrap();
        }
        tar.into_inner().unwrap().finish().unwrap();
    }

    /// Adapter contract (how-to-add-support-for-new-agents.md § 5.2): an
    /// export leaves out every file `credential_paths()` names. Claude's
    /// list names `.claude/.credentials.json`, and its export archives
    /// `~/.claude`, so the archive must not hold `.credentials.json`,
    /// while it still holds the session state beside it.
    #[cfg(feature = "claude")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_session_export_leaves_out_credential_files() {
        use crate::claude::ClaudeAgent;
        use crate::traits::AgentExecutor;

        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let config_dir = home.join(".claude");
        fs::create_dir_all(config_dir.join("projects")).unwrap();
        write(config_dir.join(".credentials.json"), r#"{"secret":"home"}"#).unwrap();
        write(config_dir.join("projects/session.jsonl"), "{}\n").unwrap();

        let agent = ClaudeAgent::new();
        assert!(
            agent
                .credential_paths()
                .contains(&std::path::PathBuf::from(".claude/.credentials.json")),
            "test premise: Claude names .claude/.credentials.json as a credential path"
        );
        let archive_path = agent.export_session(home).await.unwrap();

        let entries = archive_entry_paths(&archive_path);
        assert!(
            entries.contains(&std::path::PathBuf::from("projects/session.jsonl")),
            "export must still carry the session state; entries: {entries:?}"
        );
        assert!(
            !entries.contains(&std::path::PathBuf::from(".credentials.json")),
            "export must leave out the credential file; entries: {entries:?}"
        );
    }

    /// Adapter contract (§ 5.2): an import refuses an entry at a path
    /// `credential_paths()` names, so an archive cannot replace the
    /// session's credential. The import fails and the credential the
    /// destination already holds is unchanged.
    #[cfg(feature = "claude")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_session_import_refuses_credential_files() {
        use crate::claude::ClaudeAgent;
        use crate::traits::AgentExecutor;

        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("claude-session.tar.gz");
        write_archive(
            &archive_path,
            &[
                ("./.credentials.json", br#"{"secret":"from-archive"}"#),
                ("./projects/session.jsonl", b"{}\n"),
            ],
        );

        let home = temp.path().join("home");
        let credential = home.join(".claude/.credentials.json");
        fs::create_dir_all(credential.parent().unwrap()).unwrap();
        write(&credential, r#"{"secret":"original"}"#).unwrap();

        let result = ClaudeAgent::new().import_session(&archive_path, &home).await;
        assert!(
            result.is_err(),
            "import must refuse an archive that holds a credential file"
        );
        assert_eq!(
            fs::read_to_string(&credential).unwrap(),
            r#"{"secret":"original"}"#,
            "the destination's credential must be unchanged"
        );
    }

    /// `credential_paths()` is HOME-relative, while archive paths are
    /// relative to the archived directory: the helpers map one onto the
    /// other, and match a credential directory with everything under it.
    #[test]
    fn session_credential_paths_map_onto_the_archived_directory() {
        let home = Path::new("/home/user");
        let paths = [
            PathBuf::from(".claude.json"),
            PathBuf::from(".claude/.credentials.json"),
            PathBuf::from(".config/gcloud"),
        ];
        assert_eq!(
            credential_paths_relative_to(home, &home.join(".claude"), &paths),
            vec![PathBuf::from(".credentials.json")]
        );
        assert_eq!(
            credential_paths_relative_to(home, home, &paths),
            paths.to_vec()
        );
        assert_eq!(
            credential_paths_relative_to(home, &home.join(".config/gcloud/logs"), &paths),
            vec![PathBuf::new()],
            "a directory inside a credential path is credential throughout"
        );

        let credential = [PathBuf::from(".credentials.json")];
        assert!(is_credential_path(
            Path::new("./.credentials.json"),
            &credential
        ));
        assert!(!is_credential_path(
            Path::new(".credentials.json.bak"),
            &credential
        ));
        let directory = [PathBuf::from(".config/gcloud")];
        assert!(is_credential_path(
            Path::new("./.config/gcloud/token"),
            &directory
        ));
        assert!(!is_credential_path(Path::new(".config"), &directory));
    }

    /// A credential path that names a directory is left out of an export
    /// with everything under it; its siblings are still archived.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn session_export_leaves_out_a_credential_directory() {
        let temp = TempDir::new().unwrap();
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".config/gcloud")).unwrap();
        write(home.join(".config/gcloud/token"), "secret").unwrap();
        write(home.join(".config/settings.json"), "{}").unwrap();

        let archive_path = temp.path().join("session.tar.gz");
        export_directory(
            &home,
            &archive_path,
            &home,
            &[PathBuf::from(".config/gcloud")],
        )
        .await
        .unwrap();

        let entries = archive_entry_paths(&archive_path);
        assert!(
            entries.contains(&PathBuf::from(".config/settings.json")),
            "{entries:?}"
        );
        assert!(
            !entries.iter().any(|e| e.starts_with(".config/gcloud")),
            "export must leave out the credential directory; entries: {entries:?}"
        );
    }

    /// Credential paths match with ASCII case folded: on a case-insensitive
    /// filesystem `.Credentials.json` is Claude's `.credentials.json`, so an
    /// import refuses it and an export leaves it out, on every platform.
    #[cfg(feature = "claude")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_session_archives_match_credential_paths_ignoring_case() {
        use crate::claude::ClaudeAgent;
        use crate::traits::AgentExecutor;

        let temp = TempDir::new().unwrap();
        let agent = ClaudeAgent::new();

        let archive_path = temp.path().join("cased.tar.gz");
        write_archive(
            &archive_path,
            &[("./.Credentials.JSON", br#"{"secret":"from-archive"}"#)],
        );
        let home = temp.path().join("import-home");
        let credential = home.join(".claude/.credentials.json");
        fs::create_dir_all(credential.parent().unwrap()).unwrap();
        write(&credential, r#"{"secret":"original"}"#).unwrap();
        assert!(
            agent.import_session(&archive_path, &home).await.is_err(),
            "import must refuse a credential path that differs only in case"
        );
        assert_eq!(
            fs::read_to_string(&credential).unwrap(),
            r#"{"secret":"original"}"#
        );
        assert!(!home.join(".claude/.Credentials.JSON").exists());

        let home = temp.path().join("export-home");
        fs::create_dir_all(home.join(".claude")).unwrap();
        write(home.join(".claude/.Credentials.json"), "secret").unwrap();
        write(home.join(".claude/settings.json"), "{}").unwrap();
        let entries = archive_entry_paths(&agent.export_session(&home).await.unwrap());
        assert!(
            entries.contains(&PathBuf::from("settings.json")),
            "{entries:?}"
        );
        assert!(
            !entries.contains(&PathBuf::from(".Credentials.json")),
            "export must leave out a credential path that differs only in case; entries: {entries:?}"
        );
    }

    /// A refused import writes nothing: every entry is checked before any
    /// is extracted, so a session file ahead of the credential entry does
    /// not reach the destination either.
    #[cfg(feature = "claude")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_session_refused_import_writes_nothing() {
        use crate::claude::ClaudeAgent;
        use crate::traits::AgentExecutor;

        let temp = TempDir::new().unwrap();
        let archive_path = temp.path().join("claude-session.tar.gz");
        write_archive(
            &archive_path,
            &[
                ("./projects/session.jsonl", b"{}\n"),
                ("./.credentials.json", br#"{"secret":"from-archive"}"#),
            ],
        );
        let home = temp.path().join("home");
        fs::create_dir_all(home.join(".claude")).unwrap();

        let result = ClaudeAgent::new().import_session(&archive_path, &home).await;
        assert!(result.is_err(), "import must refuse the archive");
        assert!(
            !home.join(".claude/projects").exists(),
            "a refused import must not extract the entries ahead of the refused one"
        );
        assert!(!home.join(".claude/.credentials.json").exists());
    }

    /// ZCode has its own exporter; it leaves out the files its
    /// `credential_paths()` names too, and keeps the session database.
    #[cfg(feature = "zcode")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn zcode_session_export_leaves_out_credential_files() {
        use crate::traits::AgentExecutor;
        use crate::zcode::{CREDENTIALS_FILE, PROVIDER_CONFIG, ZcodeAgent};

        let temp = TempDir::new().unwrap();
        let home = temp.path();
        for (path, payload) in [
            (CREDENTIALS_FILE, "secret"),
            (PROVIDER_CONFIG, "secret"),
            (".zcode/cli/db/db.sqlite", "state"),
        ] {
            fs::create_dir_all(home.join(path).parent().unwrap()).unwrap();
            write(home.join(path), payload).unwrap();
        }
        let agent = ZcodeAgent::new();
        assert!(agent.credential_paths().contains(&PathBuf::from(CREDENTIALS_FILE)));
        assert!(agent.credential_paths().contains(&PathBuf::from(PROVIDER_CONFIG)));

        let entries = archive_entry_paths(&agent.export_session(home).await.unwrap());
        assert!(
            entries.contains(&PathBuf::from(".zcode/cli/db/db.sqlite")),
            "{entries:?}"
        );
        for credential in [CREDENTIALS_FILE, PROVIDER_CONFIG] {
            assert!(
                !entries.contains(&PathBuf::from(credential)),
                "export must leave out {credential}; entries: {entries:?}"
            );
        }
    }

    /// MiniMax Code has its own exporter; it leaves out its credential
    /// file and credential directory, and keeps the session transcript.
    #[cfg(feature = "minimax-code")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn minimax_code_session_export_leaves_out_credential_files() {
        use crate::minimax_code::{AUTH_DIR, CONFIG_FILE, MinimaxCodeAgent};
        use crate::traits::AgentExecutor;

        let temp = TempDir::new().unwrap();
        let home = temp.path();
        let agent = MinimaxCodeAgent::new();
        assert!(agent.credential_paths().contains(&PathBuf::from(CONFIG_FILE)));
        assert!(agent.credential_paths().contains(&PathBuf::from(AUTH_DIR)));
        let auth_dir = PathBuf::from(AUTH_DIR);
        let session = ".minimax/v2/sessions/2026/12/10/session_x/messages.jsonl";
        for (path, payload) in [
            (PathBuf::from(CONFIG_FILE), "secret"),
            (auth_dir.join("token.json"), "secret"),
            (PathBuf::from(session), "{}"),
        ] {
            fs::create_dir_all(home.join(&path).parent().unwrap()).unwrap();
            write(home.join(&path), payload).unwrap();
        }

        let entries = archive_entry_paths(&agent.export_session(home).await.unwrap());
        assert!(entries.contains(&PathBuf::from(session)), "{entries:?}");
        assert!(
            !entries.contains(&PathBuf::from(CONFIG_FILE)),
            "export must leave out {CONFIG_FILE}; entries: {entries:?}"
        );
        assert!(
            !entries.iter().any(|entry| entry.starts_with(&auth_dir)),
            "export must leave out the credential directory {auth_dir:?}; entries: {entries:?}"
        );
    }

    /// The case-folded match covers each component, and only whole
    /// components.
    #[test]
    fn session_credential_path_match_ignores_ascii_case() {
        let credential = [PathBuf::from(".config/Gcloud")];
        assert!(is_credential_path(
            Path::new("./.CONFIG/gcloud/token"),
            &credential
        ));
        assert!(!is_credential_path(
            Path::new(".config/gcloud2"),
            &credential
        ));
        assert!(!is_credential_path(Path::new(".config"), &credential));
    }

    /// Windows drops trailing dots and spaces from a name component, so
    /// `.credentials.json.` and `.credentials.json ` open `.credentials.json`
    /// there. An import refuses such an entry, on every platform.
    #[cfg(feature = "claude")]
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn claude_session_import_refuses_credential_paths_with_trailing_dots_or_spaces() {
        use crate::claude::ClaudeAgent;
        use crate::traits::AgentExecutor;

        let temp = TempDir::new().unwrap();
        let agent = ClaudeAgent::new();
        for (index, name) in [
            "./.credentials.json.",
            "./.credentials.json ",
            "./.Credentials.json. .",
        ]
        .into_iter()
        .enumerate()
        {
            let archive_path = temp.path().join(format!("trailing-{index}.tar.gz"));
            write_archive(&archive_path, &[(name, br#"{"secret":"from-archive"}"#)]);
            let home = temp.path().join(format!("home-{index}"));
            let credential = home.join(".claude/.credentials.json");
            fs::create_dir_all(credential.parent().unwrap()).unwrap();
            write(&credential, r#"{"secret":"original"}"#).unwrap();

            assert!(
                agent.import_session(&archive_path, &home).await.is_err(),
                "import must refuse the entry {name:?}"
            );
            assert_eq!(
                fs::read_dir(home.join(".claude")).unwrap().count(),
                1,
                "a refused import must write nothing for {name:?}"
            );
            assert_eq!(
                fs::read_to_string(&credential).unwrap(),
                r#"{"secret":"original"}"#
            );
        }
    }

    /// Trailing dots and spaces are ignored in each component, and only
    /// at its end.
    #[test]
    fn session_credential_path_match_ignores_trailing_dots_and_spaces() {
        let credential = [PathBuf::from(".config/gcloud")];
        assert!(is_credential_path(
            Path::new(".config. /gcloud . /token"),
            &credential
        ));
        assert!(!is_credential_path(
            Path::new(".config/gcloud.d/token"),
            &credential
        ));
        assert!(!is_credential_path(
            Path::new(".config/g cloud"),
            &credential
        ));
    }
}
