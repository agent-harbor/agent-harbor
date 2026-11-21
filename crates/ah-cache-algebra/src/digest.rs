// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Digests and path checks shared by the reference backends, the record store
//! and the conformance suite.
//!
//! Identities and content digests are SHA-256 over the RFC 8785 canonical JSON
//! of a value ([`ah_domain_types::canonical_json`]), so they depend on the
//! content of a document and never on key order or formatting.

use ah_domain_types::canonical_json::{canonicalize, sha256_address};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::io;
use std::path::{Component, Path};

/// Lowercase hex SHA-256 of the canonical JSON of `value`.
pub fn canonical_hex(value: &impl Serialize) -> Result<String, String> {
    let value = serde_json::to_value(value).map_err(|error| error.to_string())?;
    let text = canonicalize(&value).map_err(|error| error.to_string())?;
    Ok(hex_sha256(text.as_bytes()))
}

/// `sha256:<hex>` of the canonical JSON of `value`.
pub fn canonical_address(value: &impl Serialize) -> Result<String, String> {
    canonical_hex(value).map(|hex| format!("sha256:{hex}"))
}

/// `sha256:<hex>` of `bytes`.
pub fn bytes_address(bytes: &[u8]) -> String {
    sha256_address(bytes)
}

/// `sha256:<hex>` of the file at `path`, read in pieces (a bundle may be
/// larger than memory should hold at once).
pub fn file_address(path: &Path) -> io::Result<String> {
    use std::io::Read as _;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    let mut out = String::with_capacity(71);
    out.push_str("sha256:");
    for byte in hasher.finalize() {
        out.push_str(&format!("{byte:02x}"));
    }
    Ok(out)
}

/// Lowercase hex SHA-256 of `bytes`.
pub fn hex_sha256(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// One file of a tree, as [`tree_files`] lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct TreeFile {
    /// The path relative to the tree root, `/`-separated.
    pub path: String,
    /// `sha256:<hex>` of the bytes, or of the link target for a symlink.
    pub digest: String,
    /// The size in bytes (0 for a symlink).
    pub size: u64,
    /// Whether the file is executable by its owner.
    pub executable: bool,
    /// The link target, for a symlink.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symlink: Option<String>,
}

/// Every file and symlink under `root`, sorted by path. Directories are
/// implied by their files; an empty directory is not content.
pub fn tree_files(root: &Path) -> io::Result<Vec<TreeFile>> {
    let mut files = Vec::new();
    walk(root, root, &mut files)?;
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

fn walk(root: &Path, dir: &Path, files: &mut Vec<TreeFile>) -> io::Result<()> {
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        let relative = path
            .strip_prefix(root)
            .map_err(io::Error::other)?
            .components()
            .map(|component| component.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        if file_type.is_dir() {
            walk(root, &path, files)?;
        } else if file_type.is_symlink() {
            let target = std::fs::read_link(&path)?.to_string_lossy().into_owned();
            files.push(TreeFile {
                path: relative,
                digest: bytes_address(target.as_bytes()),
                size: 0,
                executable: false,
                symlink: Some(target),
            });
        } else {
            let bytes = std::fs::read(&path)?;
            files.push(TreeFile {
                path: relative,
                digest: bytes_address(&bytes),
                size: bytes.len() as u64,
                executable: is_executable(&entry.metadata()?),
                symlink: None,
            });
        }
    }
    Ok(())
}

#[cfg(unix)]
fn is_executable(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    metadata.permissions().mode() & 0o100 != 0
}

#[cfg(not(unix))]
fn is_executable(_metadata: &std::fs::Metadata) -> bool {
    false
}

/// The content digest of a tree: `sha256:<hex>` of the canonical JSON of
/// [`tree_files`].
pub fn tree_digest(root: &Path) -> io::Result<String> {
    let files = tree_files(root)?;
    canonical_address(&files).map_err(io::Error::other)
}

/// Whether `path` is a safe relative path: `/`-separated, non-empty, with no
/// empty, `.` or `..` component and no leading `/`, so joining it to a root
/// can never name anything outside that root.
pub fn safe_relative_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.contains('\\')
        && path.split('/').all(|part| !part.is_empty() && part != "." && part != "..")
        && Path::new(path)
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

/// Every byte under `root`, files and symlink targets, for content scans.
/// Calls `visit` with each file's path and bytes.
pub fn scan_tree(root: &Path, visit: &mut dyn FnMut(&Path, &[u8])) -> io::Result<()> {
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            scan_tree(&path, visit)?;
        } else if file_type.is_symlink() {
            let target = std::fs::read_link(&path)?;
            visit(&path, target.to_string_lossy().as_bytes());
        } else {
            let bytes = std::fs::read(&path)?;
            visit(&path, &bytes);
        }
    }
    Ok(())
}

/// Whether `needle` occurs in `haystack`.
pub fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|window| window == needle)
}

/// Copy the tree at `from` to `to` (created), files, directories and
/// symlinks, preserving the executable bit; directories named in `skip` (at
/// any depth) are left out.
pub fn copy_tree(from: &Path, to: &Path, skip: &[&str]) -> io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let name = entry.file_name();
        let source = entry.path();
        let target = to.join(&name);
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            if skip.iter().any(|skipped| name.as_os_str() == *skipped) {
                continue;
            }
            copy_tree(&source, &target, skip)?;
        } else if file_type.is_symlink() {
            let link = std::fs::read_link(&source)?;
            symlink(&link, &target)?;
        } else {
            std::fs::copy(&source, &target)?;
        }
    }
    Ok(())
}

#[cfg(unix)]
fn symlink(link: &Path, target: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(link, target)
}

#[cfg(not(unix))]
fn symlink(_link: &Path, target: &Path) -> io::Result<()> {
    Err(io::Error::other(format!(
        "{}: symlinks are not supported on this platform",
        target.display()
    )))
}
