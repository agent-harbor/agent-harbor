// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The reference backends' bundle: one file holding entries and artifacts.
//!
//! ```text
//! AH-CACHE-BUNDLE 1\n
//! <length of the index in bytes, decimal>\n
//! <index: JSON>\n
//! <the bytes of every regular file, in index order, unencoded>
//! ```
//!
//! The bytes are unencoded so a content scan of a bundle sees exactly what a
//! target would unpack. Reading verifies the whole file's digest first, then
//! every path, every file's digest and size, and that nothing follows the
//! last file; any failure is `bundle-invalid` and nothing is unpacked.

use crate::digest::{TreeFile, bytes_address, safe_relative_path, tree_files};
use crate::protocol::{CacheMode, ErrorCode, ProtocolError, valid_identity};
use crate::reference::store::{ArtifactManifest, EntryManifest, Store};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::path::Path;

const MAGIC: &[u8] = b"AH-CACHE-BUNDLE 1\n";
const FORMAT: &str = "ah-reference-cache-bundle";

/// One entry of a bundle and its files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleEntry {
    /// The entry's manifest.
    pub manifest: EntryManifest,
    /// Its files, in blob order.
    pub files: Vec<TreeFile>,
}

/// A bundle's index.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BundleIndex {
    /// Always `ah-reference-cache-bundle`.
    pub format: String,
    /// Always 1.
    pub version: u32,
    /// The backend that wrote it.
    pub backend: String,
    /// That backend's version (schema revision 3 writes it; absent in a
    /// bundle written before).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_version: Option<String>,
    /// That backend's mode (as `backend_version`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backend_mode: Option<CacheMode>,
    /// The artifacts it holds.
    pub artifacts: Vec<ArtifactManifest>,
    /// The entries those artifacts are made of.
    pub entries: Vec<BundleEntry>,
}

fn invalid(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::BundleInvalid, message)
}

fn internal(context: impl std::fmt::Display, error: impl std::fmt::Display) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, format!("{context}: {error}"))
}

/// The backend a bundle is written by: its name, version and mode.
pub struct Writer<'a> {
    /// `describe`'s name.
    pub name: &'a str,
    /// `describe`'s version.
    pub version: &'a str,
    /// `describe`'s mode.
    pub mode: CacheMode,
}

/// Write a bundle of `artifacts` (and every entry they list) from `store` to
/// `destination`, which must not exist. Returns the file's digest.
pub fn write_bundle(
    store: &Store,
    backend: &Writer<'_>,
    artifacts: Vec<ArtifactManifest>,
    destination: &Path,
) -> Result<String, ProtocolError> {
    let mut entries: Vec<BundleEntry> = Vec::new();
    for artifact in &artifacts {
        for identity in &artifact.entries {
            if entries.iter().any(|entry| &entry.manifest.identity == identity) {
                continue;
            }
            let manifest = store.entry(identity)?;
            let outputs = store.entry_outputs(identity);
            let files = tree_files(&outputs).map_err(|error| internal(outputs.display(), error))?;
            entries.push(BundleEntry { manifest, files });
        }
    }
    let index = BundleIndex {
        format: FORMAT.to_string(),
        version: 1,
        backend: backend.name.to_string(),
        backend_version: Some(backend.version.to_string()),
        backend_mode: Some(backend.mode),
        artifacts,
        entries,
    };
    let index_bytes = serde_json::to_vec(&index).map_err(|error| internal("index", error))?;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(destination)
        .map_err(|error| {
            ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "cannot create the bundle {}: {error}",
                    destination.display()
                ),
            )
        })?;
    let mut write = |bytes: &[u8]| {
        file.write_all(bytes).map_err(|error| internal(destination.display(), error))
    };
    write(MAGIC)?;
    write(format!("{}\n", index_bytes.len()).as_bytes())?;
    write(&index_bytes)?;
    write(b"\n")?;
    for entry in &index.entries {
        let outputs = store.entry_outputs(&entry.manifest.identity);
        for tree_file in entry.files.iter().filter(|file| file.symlink.is_none()) {
            let path = outputs.join(&tree_file.path);
            let bytes = std::fs::read(&path).map_err(|error| internal(path.display(), error))?;
            write(&bytes)?;
        }
    }
    file.sync_all().map_err(|error| internal(destination.display(), error))?;
    drop(file);
    let bytes =
        std::fs::read(destination).map_err(|error| internal(destination.display(), error))?;
    Ok(bytes_address(&bytes))
}

/// A verified bundle: its index and the bytes of each entry's files.
pub struct VerifiedBundle {
    /// The index.
    pub index: BundleIndex,
    bytes: Vec<u8>,
    blobs_start: usize,
}

/// Read and verify the bundle at `path` against `digest`.
pub fn read_bundle(path: &Path, digest: &str) -> Result<VerifiedBundle, ProtocolError> {
    let bytes = std::fs::read(path).map_err(|error| {
        invalid(format!(
            "cannot read the bundle {}: {error}",
            path.display()
        ))
    })?;
    let actual = bytes_address(&bytes);
    if actual != digest {
        return Err(invalid(format!(
            "the bundle's digest is {actual}, not the {digest} it was exported with"
        )));
    }
    let rest = bytes
        .strip_prefix(MAGIC)
        .ok_or_else(|| invalid("not a reference cache bundle"))?;
    let newline = rest
        .iter()
        .position(|b| *b == b'\n')
        .ok_or_else(|| invalid("the index length is missing"))?;
    let length: usize = std::str::from_utf8(&rest[..newline])
        .ok()
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| invalid("the index length is not a number"))?;
    let index_start = MAGIC.len() + newline + 1;
    let index_end = index_start
        .checked_add(length)
        .filter(|end| *end < bytes.len())
        .ok_or_else(|| invalid("the index runs past the end of the bundle"))?;
    if bytes[index_end] != b'\n' {
        return Err(invalid("the index is not terminated"));
    }
    let index: BundleIndex = serde_json::from_slice(&bytes[index_start..index_end])
        .map_err(|error| invalid(format!("the index does not parse: {error}")))?;
    if index.format != FORMAT || index.version != 1 {
        return Err(invalid(format!(
            "unsupported bundle format {} version {}",
            index.format, index.version
        )));
    }
    let blobs_start = index_end + 1;
    let mut offset = blobs_start;
    for entry in &index.entries {
        if !valid_identity(&entry.manifest.identity) {
            return Err(invalid(format!(
                "{:?} is not an identity",
                entry.manifest.identity
            )));
        }
        for file in &entry.files {
            if !safe_relative_path(&file.path) {
                return Err(invalid(format!("{:?} is not a safe path", file.path)));
            }
            if let Some(target) = &file.symlink {
                if target.starts_with('/') || target.split('/').any(|part| part == "..") {
                    return Err(invalid(format!(
                        "{} links outside its entry ({target})",
                        file.path
                    )));
                }
                continue;
            }
            let size = usize::try_from(file.size).map_err(|_| invalid("a file is too large"))?;
            let end = offset
                .checked_add(size)
                .filter(|end| *end <= bytes.len())
                .ok_or_else(|| invalid(format!("{} runs past the end of the bundle", file.path)))?;
            if bytes_address(&bytes[offset..end]) != file.digest {
                return Err(invalid(format!(
                    "{} of {} does not match its digest",
                    file.path, entry.manifest.identity
                )));
            }
            offset = end;
        }
    }
    if offset != bytes.len() {
        return Err(invalid("bytes follow the last file of the bundle"));
    }
    Ok(VerifiedBundle {
        index,
        bytes,
        blobs_start,
    })
}

impl VerifiedBundle {
    /// Write each entry's files under `staging/<entry identity>/` and return
    /// the directories, in index order.
    pub fn unpack(&self, staging: &Path) -> Result<Vec<std::path::PathBuf>, ProtocolError> {
        let mut offset = self.blobs_start;
        let mut dirs = Vec::new();
        for entry in &self.index.entries {
            let root = staging.join(&entry.manifest.identity);
            std::fs::create_dir_all(&root).map_err(|error| internal(root.display(), error))?;
            for file in &entry.files {
                let target = root.join(&file.path);
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|error| internal(parent.display(), error))?;
                }
                if let Some(link) = &file.symlink {
                    symlink(link, &target)?;
                    continue;
                }
                // Sizes were checked by `read_bundle`.
                let end = offset + file.size as usize;
                std::fs::write(&target, &self.bytes[offset..end])
                    .map_err(|error| internal(target.display(), error))?;
                if file.executable {
                    make_executable(&target)?;
                }
                offset = end;
            }
            dirs.push(root);
        }
        Ok(dirs)
    }
}

#[cfg(unix)]
fn symlink(link: &str, target: &Path) -> Result<(), ProtocolError> {
    std::os::unix::fs::symlink(link, target).map_err(|error| internal(target.display(), error))
}

#[cfg(not(unix))]
fn symlink(_link: &str, target: &Path) -> Result<(), ProtocolError> {
    Err(invalid(format!(
        "{}: symlinks are not supported on this platform",
        target.display()
    )))
}

#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), ProtocolError> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)
        .map_err(|error| internal(path.display(), error))?
        .permissions();
    permissions.set_mode(permissions.mode() | 0o100);
    std::fs::set_permissions(path, permissions).map_err(|error| internal(path.display(), error))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), ProtocolError> {
    Ok(())
}
