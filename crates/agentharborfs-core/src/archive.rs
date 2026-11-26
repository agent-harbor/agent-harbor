// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Branch data archival: export and import branches as portable tar+zstd archives.
//!
//! The archive format contains:
//! - All files and directories in the branch's upper layer
//! - Whiteout entries (`.wh.<name>`) for deletions (OCI image layer convention)
//! - Branch metadata as `__agentharborfs_metadata.json`
//!
//! A link is a tar `Symlink` entry preceded by a PAX extended header
//! carrying what tar itself cannot express (Windows-Sandbox-Transparency
//! M3): which Windows link it is ([`PAX_LINK_KIND`]) and its target exactly
//! as stored ([`PAX_LINK_TARGET`]) — tar's link name is a `/`-separated
//! path, which loses the `\??\` NT spelling of an absolute Windows target.
//! Vendor keywords are `VENDOR.keyword` per POSIX.1-2008 `pax`
//! (<https://pubs.opengroup.org/onlinepubs/9699919799/utilities/pax.html#tag_20_92_13_03>);
//! a reader that does not know them ignores them and sees a symbolic link.

use crate::config::{ArchivalConfig, CompressionAlgorithm, PruningPolicy};
use crate::error::{FsError, FsResult};
use crate::types::{BranchId, SnapshotId};
use crate::vfs::{Branch, FsCore};
use crate::vfs::{NodeId, NodeKind};
use crate::{LinkKind, OpenOptions, PID};
use ahash::AHashSet as HashSet;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// PAX keyword naming a link's kind: [`link_kind_name`].
pub const PAX_LINK_KIND: &str = "AGENTHARBORFS.linkkind";
/// PAX keyword holding a link's target exactly as the branch stores it.
pub const PAX_LINK_TARGET: &str = "AGENTHARBORFS.linktarget";

/// The [`PAX_LINK_KIND`] value of each link kind.
fn link_kind_name(kind: LinkKind) -> &'static str {
    match kind {
        LinkKind::Symlink => "symlink",
        LinkKind::DirectorySymlink => "directory-symlink",
        LinkKind::Junction => "junction",
    }
}

/// The link kind a [`PAX_LINK_KIND`] value names.
fn link_kind_from_name(name: &[u8]) -> Option<LinkKind> {
    match name {
        b"symlink" => Some(LinkKind::Symlink),
        b"directory-symlink" => Some(LinkKind::DirectorySymlink),
        b"junction" => Some(LinkKind::Junction),
        _ => None,
    }
}

/// One PAX extended-header record: `"<len> <key>=<value>\n"`, where `<len>`
/// counts the whole record, its own digits included.
fn pax_record(key: &str, value: &[u8]) -> Vec<u8> {
    // The space, the `=` and the trailing newline.
    let body = key.len() + value.len() + 3;
    let mut len = body + 1;
    while len != body + len.to_string().len() {
        len = body + len.to_string().len();
    }
    let mut record = format!("{len} {key}=").into_bytes();
    record.extend_from_slice(value);
    record.push(b'\n');
    record
}

/// Metadata stored in the archive for reconstructing the branch.
#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct ArchiveMetadata {
    pub branch_name: Option<String>,
    pub parent_snapshot: Option<String>,
    pub created_at: String, // ISO 8601
}

/// Result of an archive export operation.
#[derive(Debug)]
pub struct ArchiveManifest {
    pub files_exported: u64,
    pub directories_exported: u64,
    pub whiteouts_exported: u64,
    pub files_pruned: u64,
    pub total_bytes: u64,
}

/// Export a branch's upper-layer data to a tar+zstd archive.
///
/// Only nodes that exist in the branch's own node tree are exported (the upper layer).
/// Lower-layer files inherited from the parent snapshot are NOT included.
///
/// The archive contains:
/// - Regular files with their content
/// - Directory entries
/// - Symbolic links
/// - `__agentharborfs_metadata.json` with branch information
pub fn export_branch_archive<W: Write>(
    core: &FsCore,
    branch_id: BranchId,
    output: W,
    config: &ArchivalConfig,
) -> FsResult<ArchiveManifest> {
    // Look up the branch
    let (root_id, branch_name, parent_snapshot) = {
        let branches = core.branches.lock().unwrap();
        let branch = branches.get(&branch_id).ok_or(FsError::NotFound)?;
        (
            branch.root_id,
            branch.name.clone(),
            branch.parent_snapshot.map(|s| s.to_string()),
        )
    };

    // Set up compression: zstd encoder or plain passthrough
    let mut manifest = ArchiveManifest {
        files_exported: 0,
        directories_exported: 0,
        whiteouts_exported: 0,
        files_pruned: 0,
        total_bytes: 0,
    };

    match config.compression {
        CompressionAlgorithm::Zstd => {
            let encoder = zstd::Encoder::new(output, 3).map_err(FsError::Io)?;
            let mut builder = tar::Builder::new(encoder);
            walk_and_archive(
                core,
                branch_id,
                root_id,
                Path::new(""),
                &mut builder,
                &mut manifest,
                &config.pruning_policy,
            )?;
            add_metadata(&mut builder, &branch_name, &parent_snapshot, &mut manifest)?;
            let encoder = builder.into_inner().map_err(FsError::Io)?;
            encoder.finish().map_err(FsError::Io)?;
        }
        CompressionAlgorithm::Gzip | CompressionAlgorithm::None => {
            let mut builder = tar::Builder::new(output);
            walk_and_archive(
                core,
                branch_id,
                root_id,
                Path::new(""),
                &mut builder,
                &mut manifest,
                &config.pruning_policy,
            )?;
            add_metadata(&mut builder, &branch_name, &parent_snapshot, &mut manifest)?;
            builder.into_inner().map_err(FsError::Io)?;
        }
    }

    Ok(manifest)
}

/// Check if a path should be pruned during export.
fn should_prune(path: &Path, policy: &PruningPolicy) -> bool {
    match policy {
        PruningPolicy::Disabled => false,
        PruningPolicy::Conservative => {
            // Skip known build/cache directories
            let known_patterns = [
                "node_modules",
                "target",
                "__pycache__",
                ".git/objects",
                "build",
                "dist",
                ".cache",
                ".tox",
                ".mypy_cache",
                ".pytest_cache",
                "vendor", // Go vendor
                ".gradle",
                ".m2",
            ];
            // Check if any path component matches a known pattern
            path.components().any(|c| {
                if let std::path::Component::Normal(s) = c {
                    let s = s.to_string_lossy();
                    known_patterns.iter().any(|p| s == *p)
                } else {
                    false
                }
            })
        }
        PruningPolicy::Aggressive => {
            // Only include files that would be tracked by git
            // For now, implement as conservative + additional exclusions
            // Full git integration (git ls-files) deferred
            if should_prune(path, &PruningPolicy::Conservative) {
                return true;
            }
            // Additional aggressive patterns
            let aggressive_patterns = [
                ".o", ".obj", ".a", ".lib", ".so", ".dylib", ".dll", ".class", ".pyc", ".pyo",
                ".log",
            ];
            if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
                let dotted = format!(".{}", ext);
                aggressive_patterns.iter().any(|p| dotted == *p)
            } else {
                false
            }
        }
    }
}

/// Recursively walk the node tree and add entries to the tar archive.
fn walk_and_archive<W: Write>(
    core: &FsCore,
    branch_id: BranchId,
    node_id: NodeId,
    relative_path: &Path,
    builder: &mut tar::Builder<W>,
    manifest: &mut ArchiveManifest,
    pruning_policy: &PruningPolicy,
) -> FsResult<()> {
    // Check if this path should be pruned
    if !relative_path.as_os_str().is_empty() && should_prune(relative_path, pruning_policy) {
        manifest.files_pruned += 1;
        return Ok(());
    }

    let node = {
        let nodes = core.nodes().lock().unwrap();
        nodes.get(branch_id, &node_id).cloned().ok_or(FsError::NotFound)?
    };

    match &node.kind {
        NodeKind::Directory { children } => {
            // Add directory entry to tar (skip root directory itself)
            if !relative_path.as_os_str().is_empty() {
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Directory);
                header.set_size(0);
                header.set_mode(node.mode & 0o7777);
                header.set_uid(node.uid as u64);
                header.set_gid(node.gid as u64);
                header.set_mtime(node.times.mtime as u64);

                // Directory paths in tar must end with '/'
                let dir_path = format!("{}/", relative_path.display());
                header.set_cksum();
                builder.append_data(&mut header, &dir_path, &[][..]).map_err(FsError::Io)?;
                manifest.directories_exported += 1;
            }

            // Collect and sort children for deterministic output
            let mut sorted_children: Vec<(String, NodeId)> =
                children.iter().map(|(name, id)| (name.clone(), *id)).collect();
            sorted_children.sort_by(|a, b| a.0.cmp(&b.0));

            for (name, child_id) in sorted_children {
                let child_path = if relative_path.as_os_str().is_empty() {
                    PathBuf::from(&name)
                } else {
                    relative_path.join(&name)
                };
                walk_and_archive(
                    core,
                    branch_id,
                    child_id,
                    &child_path,
                    builder,
                    manifest,
                    pruning_policy,
                )?;
            }
        }
        NodeKind::File { streams } => {
            if let Some(stream) = streams.get("") {
                // Read file content from storage
                let mut content = vec![0u8; stream.size as usize];
                if stream.size > 0 {
                    let storage = core.storage();
                    let mut offset = 0u64;
                    while offset < stream.size {
                        let remaining = (stream.size - offset) as usize;
                        let bytes_read = storage.read(
                            stream.content_id,
                            offset,
                            &mut content[offset as usize..offset as usize + remaining],
                        )?;
                        if bytes_read == 0 {
                            break;
                        }
                        offset += bytes_read as u64;
                    }
                    // Truncate to actual bytes read
                    content.truncate(offset as usize);
                }

                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(content.len() as u64);
                header.set_mode(node.mode & 0o7777);
                header.set_uid(node.uid as u64);
                header.set_gid(node.gid as u64);
                header.set_mtime(node.times.mtime as u64);
                header.set_cksum();

                builder
                    .append_data(&mut header, relative_path, &content[..])
                    .map_err(FsError::Io)?;

                manifest.files_exported += 1;
                manifest.total_bytes += content.len() as u64;
            } else {
                // File with no default stream — write empty file
                let mut header = tar::Header::new_gnu();
                header.set_entry_type(tar::EntryType::Regular);
                header.set_size(0);
                header.set_mode(node.mode & 0o7777);
                header.set_uid(node.uid as u64);
                header.set_gid(node.gid as u64);
                header.set_mtime(node.times.mtime as u64);
                header.set_cksum();

                builder.append_data(&mut header, relative_path, &[][..]).map_err(FsError::Io)?;
                manifest.files_exported += 1;
            }
        }
        NodeKind::Symlink { target, kind } => {
            // The kind and the exact target, in a PAX header that applies to
            // the entry after it.
            let mut records = pax_record(PAX_LINK_KIND, link_kind_name(*kind).as_bytes());
            records.extend(pax_record(PAX_LINK_TARGET, target.as_bytes()));
            let mut pax = tar::Header::new_ustar();
            pax.set_entry_type(tar::EntryType::XHeader);
            pax.set_size(records.len() as u64);
            pax.set_mode(0o644);
            pax.set_mtime(node.times.mtime as u64);
            pax.set_cksum();
            builder
                .append_data(&mut pax, "PaxHeaders/link", &records[..])
                .map_err(FsError::Io)?;

            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(node.mode & 0o7777);
            header.set_uid(node.uid as u64);
            header.set_gid(node.gid as u64);
            header.set_mtime(node.times.mtime as u64);
            header.set_cksum();

            builder
                .append_link(&mut header, relative_path, Path::new(target))
                .map_err(FsError::Io)?;

            manifest.files_exported += 1;
        }
    }

    Ok(())
}

/// Add `__agentharborfs_metadata.json` to the archive.
fn add_metadata<W: Write>(
    builder: &mut tar::Builder<W>,
    branch_name: &Option<String>,
    parent_snapshot: &Option<String>,
    manifest: &mut ArchiveManifest,
) -> FsResult<()> {
    let metadata = ArchiveMetadata {
        branch_name: branch_name.clone(),
        parent_snapshot: parent_snapshot.clone(),
        created_at: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| {
                // Simple ISO 8601 timestamp
                let secs = d.as_secs();
                let days = secs / 86400;
                let day_secs = secs % 86400;
                let hours = day_secs / 3600;
                let mins = (day_secs % 3600) / 60;
                let s = day_secs % 60;

                // Approximate date from days since epoch (good enough for metadata)
                let (year, month, day) = days_to_date(days);
                format!(
                    "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                    year, month, day, hours, mins, s
                )
            })
            .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string()),
    };

    let json = serde_json::to_vec_pretty(&metadata)
        .map_err(|e| FsError::Io(std::io::Error::other(e.to_string())))?;

    let mut header = tar::Header::new_gnu();
    header.set_entry_type(tar::EntryType::Regular);
    header.set_size(json.len() as u64);
    header.set_mode(0o644);
    header.set_mtime(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0),
    );
    header.set_cksum();

    builder
        .append_data(&mut header, "__agentharborfs_metadata.json", &json[..])
        .map_err(FsError::Io)?;

    manifest.total_bytes += json.len() as u64;
    Ok(())
}

/// Convert days since Unix epoch to (year, month, day).
fn days_to_date(days: u64) -> (u64, u64, u64) {
    // Simplified civil date calculation
    let z = days + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (y, m, d)
}

/// Result of an archive import operation.
#[derive(Debug)]
pub struct ImportManifest {
    pub files_imported: u64,
    pub directories_imported: u64,
    pub symlinks_imported: u64,
    pub whiteouts_processed: u64,
    pub total_bytes: u64,
}

/// Import a branch from a tar+zstd archive.
///
/// Creates a new branch (optionally from a parent snapshot) and populates it
/// with the archived files, directories, and symlinks. Whiteout entries
/// (`.wh.*` files) are processed as deletions.
pub fn import_branch_archive<R: Read>(
    core: &FsCore,
    input: R,
    parent_snapshot: Option<SnapshotId>,
    config: &ArchivalConfig,
) -> FsResult<(BranchId, ArchiveMetadata)> {
    // Register a synthetic process for file operations
    let pid = core.register_process(99999, 0, 0, 0);

    let branch_id = match parent_snapshot {
        Some(snap_id) => {
            // Create a branch from the given parent snapshot
            core.branch_create_from_snapshot(snap_id, None)?
        }
        None => {
            // Create a branch with a fresh empty root directory
            let branch_id = BranchId::new();
            let root_id = core.create_directory_node(branch_id)?;
            let branch = Branch {
                id: branch_id,
                root_id,
                parent_snapshot: None,
                parent_branch: None,
                created_within: Vec::new(),
                name: None,
                materialization_mode: crate::config::MaterializationMode::default(),
                sealed_from_lower: false,
                whiteouts: HashSet::new(),
                opaque_dirs: HashSet::new(),
                workspace_prefix: None,
                path_policy: None,
            };
            core.branches.lock().unwrap().insert(branch_id, branch);
            branch_id
        }
    };

    // Bind our synthetic process to the new branch
    core.bind_process_to_branch_for_interpose_with_pid(branch_id, pid.as_u32())?;

    let mut manifest = ImportManifest {
        files_imported: 0,
        directories_imported: 0,
        symlinks_imported: 0,
        whiteouts_processed: 0,
        total_bytes: 0,
    };
    let mut metadata: Option<ArchiveMetadata> = None;

    match config.compression {
        CompressionAlgorithm::Zstd => {
            let decoder = zstd::Decoder::new(input).map_err(FsError::Io)?;
            let mut archive = tar::Archive::new(decoder);
            process_archive_entries(
                core,
                &mut archive,
                branch_id,
                &pid,
                &mut manifest,
                &mut metadata,
            )?;
        }
        CompressionAlgorithm::Gzip | CompressionAlgorithm::None => {
            let mut archive = tar::Archive::new(input);
            process_archive_entries(
                core,
                &mut archive,
                branch_id,
                &pid,
                &mut manifest,
                &mut metadata,
            )?;
        }
    }

    // If we found metadata in the archive, rename the branch if it had a name
    if let Some(ref meta) = metadata {
        if let Some(ref name) = meta.branch_name {
            let mut branches = core.branches.lock().unwrap();
            if let Some(branch) = branches.get_mut(&branch_id) {
                branch.name = Some(name.clone());
            }
        }
    }

    let metadata = metadata.unwrap_or(ArchiveMetadata {
        branch_name: None,
        parent_snapshot: None,
        created_at: String::new(),
    });

    Ok((branch_id, metadata))
}

/// Process all entries from a tar archive into a branch.
fn process_archive_entries<R: Read>(
    core: &FsCore,
    archive: &mut tar::Archive<R>,
    branch_id: BranchId,
    pid: &PID,
    manifest: &mut ImportManifest,
    metadata: &mut Option<ArchiveMetadata>,
) -> FsResult<()> {
    let entries = archive.entries().map_err(FsError::Io)?;

    for entry_result in entries {
        let mut entry = entry_result.map_err(FsError::Io)?;
        let entry_path = entry.path().map_err(FsError::Io)?.into_owned();
        let path_str = entry_path.to_string_lossy().to_string();

        // Strip trailing slash from directory paths for processing
        let clean_path = path_str.trim_end_matches('/');

        // Skip empty paths (root directory)
        if clean_path.is_empty() {
            continue;
        }

        // Handle metadata entry
        if clean_path == "__agentharborfs_metadata.json" {
            let mut content = String::new();
            entry.read_to_string(&mut content).map_err(FsError::Io)?;
            let meta: ArchiveMetadata = serde_json::from_str(&content)
                .map_err(|e| FsError::Io(std::io::Error::other(e.to_string())))?;
            *metadata = Some(meta);
            continue;
        }

        let vfs_path = PathBuf::from("/").join(clean_path);
        let file_name = vfs_path.file_name().and_then(|n| n.to_str()).unwrap_or("");

        // Check for whiteout entries (.wh.*)
        if let Some(deleted_name) = file_name.strip_prefix(".wh.") {
            let deleted_path = vfs_path.parent().unwrap_or(Path::new("/")).join(deleted_name);
            // Ignore errors — the file may not exist in the branch
            let _ = core.unlink_in_branch(branch_id, pid, &deleted_path);
            manifest.whiteouts_processed += 1;
            continue;
        }

        let entry_type = entry.header().entry_type();

        match entry_type {
            tar::EntryType::Directory => {
                // Ensure all parent directories exist, then create this one
                ensure_parent_dirs(core, branch_id, pid, &vfs_path)?;
                // Ignore AlreadyExists for directories
                match core.mkdir_in_branch(branch_id, pid, &vfs_path, 0o755) {
                    Ok(()) => {}
                    Err(FsError::AlreadyExists) => {}
                    Err(e) => return Err(e),
                }
                manifest.directories_imported += 1;
            }
            tar::EntryType::Regular | tar::EntryType::GNUSparse => {
                ensure_parent_dirs(core, branch_id, pid, &vfs_path)?;

                let handle = core.create_in_branch(
                    branch_id,
                    pid,
                    &vfs_path,
                    &OpenOptions {
                        read: true,
                        write: true,
                        create: true,
                        ..Default::default()
                    },
                )?;

                // Read and write content in chunks
                let mut buf = [0u8; 64 * 1024];
                let mut offset = 0u64;
                loop {
                    let n = entry.read(&mut buf).map_err(FsError::Io)?;
                    if n == 0 {
                        break;
                    }
                    core.write(pid, handle, offset, &buf[..n])?;
                    offset += n as u64;
                    manifest.total_bytes += n as u64;
                }

                core.close(pid, handle)?;
                manifest.files_imported += 1;
            }
            tar::EntryType::Symlink => {
                // The kind and exact target from our PAX header, when the
                // archive has one; a plain tar symlink is a symbolic link to
                // whatever its link name says.
                let mut kind = LinkKind::Symlink;
                let mut exact_target = None;
                if let Some(extensions) = entry.pax_extensions().map_err(FsError::Io)? {
                    for extension in extensions {
                        let extension = extension.map_err(FsError::Io)?;
                        match extension.key_bytes() {
                            key if key == PAX_LINK_KIND.as_bytes() => {
                                kind = link_kind_from_name(extension.value_bytes())
                                    .ok_or(FsError::InvalidArgument)?;
                            }
                            key if key == PAX_LINK_TARGET.as_bytes() => {
                                exact_target = Some(
                                    String::from_utf8(extension.value_bytes().to_vec())
                                        .map_err(|_| FsError::InvalidName)?,
                                );
                            }
                            _ => {}
                        }
                    }
                }
                let target_str = match exact_target {
                    Some(target) => target,
                    None => entry
                        .link_name()
                        .map_err(FsError::Io)?
                        .ok_or(FsError::InvalidArgument)?
                        .to_string_lossy()
                        .into_owned(),
                };

                ensure_parent_dirs(core, branch_id, pid, &vfs_path)?;
                core.create_link_in_branch(branch_id, pid, &target_str, &vfs_path, kind)?;
                manifest.symlinks_imported += 1;
            }
            _ => {
                // Skip other entry types (hard links, etc.)
            }
        }
    }

    Ok(())
}

/// Ensure all parent directories for a path exist in the branch.
fn ensure_parent_dirs(core: &FsCore, branch_id: BranchId, pid: &PID, path: &Path) -> FsResult<()> {
    if let Some(parent) = path.parent() {
        // Collect ancestor components, skip root
        let mut dirs_to_create = Vec::new();
        let mut current = parent.to_path_buf();
        while current != Path::new("/") && current.parent().is_some() {
            dirs_to_create.push(current.clone());
            current = current.parent().unwrap().to_path_buf();
        }

        // Create from shallowest to deepest
        dirs_to_create.reverse();
        for dir in dirs_to_create {
            match core.mkdir_in_branch(branch_id, pid, &dir, 0o755) {
                Ok(()) => {}
                Err(FsError::AlreadyExists) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::*;
    use crate::{FsConfig, FsCore, PID};

    /// Helper to create a minimal FsCore for testing.
    fn test_core() -> FsCore {
        let config = FsConfig {
            case_sensitivity: CaseSensitivity::Sensitive,
            memory: MemoryPolicy {
                max_bytes_in_memory: Some(1024 * 1024),
                spill_directory: None,
            },
            limits: FsLimits {
                max_open_handles: 1000,
                max_branches: 100,
                max_snapshots: 1000,
            },
            cache: CachePolicy::default(),
            enable_xattrs: true,
            enable_ads: false,
            track_events: false,
            security: SecurityPolicy::default(),
            backstore: BackstoreMode::InMemory,
            overlay: OverlayConfig {
                enabled: false,
                lower_root: None,
                copyup_mode: CopyUpMode::Lazy,
                visible_subdir: None,
                ..Default::default()
            },
            interpose: InterposeConfig {
                enabled: false,
                max_copy_bytes: 64 * 1024 * 1024,
                require_reflink: false,
                allow_windows_reparse: false,
                safety_net_subst: true,
            },
        };
        FsCore::new(config).unwrap()
    }

    /// Helper to create files in the core, snapshot, create a branch, and write more files.
    fn setup_branch_with_files(core: &FsCore) -> BranchId {
        let pid = PID::new(1);

        // Create a file in the default branch
        let handle = core
            .create(
                &pid,
                Path::new("/hello.txt"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"Hello, World!").unwrap();
        core.close(&pid, handle).unwrap();

        // Create a subdirectory with a file
        core.mkdir(&pid, Path::new("/subdir"), 0o755).unwrap();
        let handle = core
            .create(
                &pid,
                Path::new("/subdir/nested.txt"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"nested content").unwrap();
        core.close(&pid, handle).unwrap();

        // Snapshot and create a branch from it
        let snap_id = core.snapshot_create_for_pid(&pid, Some("base")).unwrap();
        core.branch_create_from_snapshot(snap_id, Some("test-branch")).unwrap()
    }

    #[test]
    fn test_export_branch_archive_basic() {
        let core = test_core();
        let branch_id = setup_branch_with_files(&core);

        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::Zstd,
            ..Default::default()
        };

        let manifest = export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        // Should have exported files and directories
        assert!(
            manifest.files_exported >= 2,
            "Expected at least 2 files, got {}",
            manifest.files_exported
        );
        assert!(
            manifest.directories_exported >= 1,
            "Expected at least 1 directory, got {}",
            manifest.directories_exported
        );
        assert!(manifest.total_bytes > 0);

        // Decompress and verify tar contents
        let decoder = zstd::Decoder::new(&buf[..]).unwrap();
        let mut archive = tar::Archive::new(decoder);
        let entries: Vec<_> = archive.entries().unwrap().collect::<Result<Vec<_>, _>>().unwrap();

        let paths: Vec<String> = entries
            .iter()
            .map(|e| e.path().unwrap().to_string_lossy().to_string())
            .collect();

        assert!(
            paths.contains(&"hello.txt".to_string()),
            "Missing hello.txt in {:?}",
            paths
        );
        assert!(
            paths.iter().any(|p| p == "subdir" || p == "subdir/"),
            "Missing subdir in {:?}",
            paths
        );
        assert!(
            paths.contains(&"subdir/nested.txt".to_string()),
            "Missing subdir/nested.txt in {:?}",
            paths
        );
        assert!(
            paths.contains(&"__agentharborfs_metadata.json".to_string()),
            "Missing metadata in {:?}",
            paths
        );
    }

    #[test]
    fn test_export_branch_archive_with_metadata() {
        let core = test_core();
        let branch_id = setup_branch_with_files(&core);

        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::Zstd,
            ..Default::default()
        };

        export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        // Decompress and find the metadata entry
        let decoder = zstd::Decoder::new(&buf[..]).unwrap();
        let mut archive = tar::Archive::new(decoder);

        let mut found_metadata = false;
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().to_string();
            if path == "__agentharborfs_metadata.json" {
                found_metadata = true;
                let mut content = String::new();
                std::io::Read::read_to_string(&mut entry, &mut content).unwrap();

                let metadata: ArchiveMetadata = serde_json::from_str(&content).unwrap();
                assert_eq!(metadata.branch_name.as_deref(), Some("test-branch"));
                assert!(metadata.parent_snapshot.is_some());
                assert!(!metadata.created_at.is_empty());
                // Verify ISO 8601 format
                assert!(metadata.created_at.contains('T'));
                assert!(metadata.created_at.ends_with('Z'));
            }
        }
        assert!(found_metadata, "Metadata entry not found in archive");
    }

    #[test]
    fn test_export_branch_archive_no_compression() {
        let core = test_core();
        let branch_id = setup_branch_with_files(&core);

        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::None,
            ..Default::default()
        };

        let manifest = export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        assert!(manifest.files_exported >= 2);

        // The output should be a valid tar file directly (no zstd wrapper)
        let mut archive = tar::Archive::new(&buf[..]);
        let entries: Vec<_> = archive.entries().unwrap().collect::<Result<Vec<_>, _>>().unwrap();

        let paths: Vec<String> = entries
            .iter()
            .map(|e| e.path().unwrap().to_string_lossy().to_string())
            .collect();

        assert!(
            paths.contains(&"hello.txt".to_string()),
            "Missing hello.txt in {:?}",
            paths
        );
        assert!(
            paths.contains(&"__agentharborfs_metadata.json".to_string()),
            "Missing metadata in {:?}",
            paths
        );

        // Verify file content
        let mut archive = tar::Archive::new(&buf[..]);
        for entry in archive.entries().unwrap() {
            let mut entry = entry.unwrap();
            let path = entry.path().unwrap().to_string_lossy().to_string();
            if path == "hello.txt" {
                let mut content = String::new();
                std::io::Read::read_to_string(&mut entry, &mut content).unwrap();
                assert_eq!(content, "Hello, World!");
            }
        }
    }

    #[test]
    fn test_export_branch_archive_not_found() {
        let core = test_core();
        let fake_branch = BranchId(999999);

        let mut buf = Vec::new();
        let config = ArchivalConfig::default();

        let result = export_branch_archive(&core, fake_branch, &mut buf, &config);
        assert!(result.is_err());
    }

    #[test]
    fn test_import_branch_archive_roundtrip() {
        let core = test_core();
        let branch_id = setup_branch_with_files(&core);

        // Export the branch
        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::Zstd,
            ..Default::default()
        };
        let _export_manifest = export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        // Import into the same core
        let (imported_branch_id, metadata) =
            import_branch_archive(&core, &buf[..], None, &config).unwrap();

        assert_ne!(branch_id, imported_branch_id);
        assert_eq!(metadata.branch_name.as_deref(), Some("test-branch"));

        // Verify imported files by reading them
        let pid = PID::new(50000);
        core.register_process(50000, 0, 0, 0);
        core.bind_process_to_branch_for_interpose_with_pid(imported_branch_id, 50000)
            .unwrap();

        // Read hello.txt
        let handle = core
            .open_in_branch(
                imported_branch_id,
                &pid,
                Path::new("/hello.txt"),
                &crate::OpenOptions {
                    read: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut read_buf = vec![0u8; 1024];
        let n = core.read(&pid, handle, 0, &mut read_buf).unwrap();
        assert_eq!(&read_buf[..n], b"Hello, World!");
        core.close(&pid, handle).unwrap();

        // Read subdir/nested.txt
        let handle = core
            .open_in_branch(
                imported_branch_id,
                &pid,
                Path::new("/subdir/nested.txt"),
                &crate::OpenOptions {
                    read: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let n = core.read(&pid, handle, 0, &mut read_buf).unwrap();
        assert_eq!(&read_buf[..n], b"nested content");
        core.close(&pid, handle).unwrap();
    }

    #[test]
    fn test_import_branch_archive_preserves_directories() {
        let core = test_core();
        let pid = PID::new(1);

        // Create a branch with nested directories
        core.mkdir(&pid, Path::new("/a"), 0o755).unwrap();
        core.mkdir(&pid, Path::new("/a/b"), 0o755).unwrap();
        core.mkdir(&pid, Path::new("/a/b/c"), 0o755).unwrap();

        let handle = core
            .create(
                &pid,
                Path::new("/a/b/c/deep.txt"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"deep content").unwrap();
        core.close(&pid, handle).unwrap();

        let handle = core
            .create(
                &pid,
                Path::new("/a/top.txt"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"top content").unwrap();
        core.close(&pid, handle).unwrap();

        // Snapshot and create a branch
        let snap_id = core.snapshot_create_for_pid(&pid, Some("dirs")).unwrap();
        let branch_id = core.branch_create_from_snapshot(snap_id, Some("nested-dirs")).unwrap();

        // Export
        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::Zstd,
            ..Default::default()
        };
        export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        // Import into a fresh core
        let core2 = test_core();
        let (imported_branch_id, _metadata) =
            import_branch_archive(&core2, &buf[..], None, &config).unwrap();

        // Verify deep file
        let pid2 = PID::new(50001);
        core2.register_process(50001, 0, 0, 0);
        core2
            .bind_process_to_branch_for_interpose_with_pid(imported_branch_id, 50001)
            .unwrap();

        let handle = core2
            .open_in_branch(
                imported_branch_id,
                &pid2,
                Path::new("/a/b/c/deep.txt"),
                &crate::OpenOptions {
                    read: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut read_buf = vec![0u8; 1024];
        let n = core2.read(&pid2, handle, 0, &mut read_buf).unwrap();
        assert_eq!(&read_buf[..n], b"deep content");
        core2.close(&pid2, handle).unwrap();

        // Verify top-level file
        let handle = core2
            .open_in_branch(
                imported_branch_id,
                &pid2,
                Path::new("/a/top.txt"),
                &crate::OpenOptions {
                    read: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let n = core2.read(&pid2, handle, 0, &mut read_buf).unwrap();
        assert_eq!(&read_buf[..n], b"top content");
        core2.close(&pid2, handle).unwrap();
    }

    #[test]
    fn test_import_branch_archive_no_compression() {
        let core = test_core();
        let branch_id = setup_branch_with_files(&core);

        // Export without compression
        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::None,
            ..Default::default()
        };
        export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        // Import without compression
        let core2 = test_core();
        let (imported_branch_id, metadata) =
            import_branch_archive(&core2, &buf[..], None, &config).unwrap();

        assert_eq!(metadata.branch_name.as_deref(), Some("test-branch"));

        // Verify hello.txt
        let pid = PID::new(50002);
        core2.register_process(50002, 0, 0, 0);
        core2
            .bind_process_to_branch_for_interpose_with_pid(imported_branch_id, 50002)
            .unwrap();

        let handle = core2
            .open_in_branch(
                imported_branch_id,
                &pid,
                Path::new("/hello.txt"),
                &crate::OpenOptions {
                    read: true,
                    ..Default::default()
                },
            )
            .unwrap();
        let mut read_buf = vec![0u8; 1024];
        let n = core2.read(&pid, handle, 0, &mut read_buf).unwrap();
        assert_eq!(&read_buf[..n], b"Hello, World!");
        core2.close(&pid, handle).unwrap();
    }

    /// Helper: create a branch with files in prunable directories and normal source files.
    fn setup_branch_with_prunable_files(core: &FsCore) -> BranchId {
        let pid = PID::new(1);

        // Normal source file
        core.mkdir(&pid, Path::new("/src"), 0o755).unwrap();
        let handle = core
            .create(
                &pid,
                Path::new("/src/main.rs"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"fn main() {}").unwrap();
        core.close(&pid, handle).unwrap();

        // node_modules directory with a file
        core.mkdir(&pid, Path::new("/node_modules"), 0o755).unwrap();
        let handle = core
            .create(
                &pid,
                Path::new("/node_modules/foo.js"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"module.exports = {}").unwrap();
        core.close(&pid, handle).unwrap();

        // target directory with a file
        core.mkdir(&pid, Path::new("/target"), 0o755).unwrap();
        core.mkdir(&pid, Path::new("/target/debug"), 0o755).unwrap();
        let handle = core
            .create(
                &pid,
                Path::new("/target/debug/bin"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"\x7fELF").unwrap();
        core.close(&pid, handle).unwrap();

        // Snapshot and create a branch
        let snap_id = core.snapshot_create_for_pid(&pid, Some("base")).unwrap();
        core.branch_create_from_snapshot(snap_id, Some("prunable")).unwrap()
    }

    #[test]
    fn test_pruning_conservative() {
        let core = test_core();
        let branch_id = setup_branch_with_prunable_files(&core);

        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::None,
            pruning_policy: PruningPolicy::Conservative,
        };

        let manifest = export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        // node_modules and target should be pruned
        assert!(manifest.files_pruned > 0, "Expected some files pruned");

        // Verify archive contents
        let mut archive = tar::Archive::new(&buf[..]);
        let paths: Vec<String> = archive
            .entries()
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path().unwrap().to_string_lossy().to_string())
            .collect();

        assert!(
            paths.iter().any(|p| p.contains("src/main.rs")),
            "src/main.rs should be included, got {:?}",
            paths
        );
        assert!(
            !paths.iter().any(|p| p.contains("node_modules")),
            "node_modules should be excluded, got {:?}",
            paths
        );
        assert!(
            !paths.iter().any(|p| p.contains("target")),
            "target should be excluded, got {:?}",
            paths
        );
    }

    #[test]
    fn test_pruning_disabled() {
        let core = test_core();
        let branch_id = setup_branch_with_prunable_files(&core);

        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::None,
            pruning_policy: PruningPolicy::Disabled,
        };

        let manifest = export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        assert_eq!(manifest.files_pruned, 0, "No files should be pruned");

        // Verify archive contains all files including node_modules and target
        let mut archive = tar::Archive::new(&buf[..]);
        let paths: Vec<String> = archive
            .entries()
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path().unwrap().to_string_lossy().to_string())
            .collect();

        assert!(
            paths.iter().any(|p| p.contains("src/main.rs")),
            "src/main.rs should be included, got {:?}",
            paths
        );
        assert!(
            paths.iter().any(|p| p.contains("node_modules")),
            "node_modules should be included when pruning disabled, got {:?}",
            paths
        );
        assert!(
            paths.iter().any(|p| p.contains("target")),
            "target should be included when pruning disabled, got {:?}",
            paths
        );
    }

    #[test]
    fn test_pruning_aggressive() {
        let core = test_core();
        let pid = PID::new(1);

        // Create files with extensions that aggressive pruning targets
        let handle = core
            .create(
                &pid,
                Path::new("/main.rs"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"fn main() {}").unwrap();
        core.close(&pid, handle).unwrap();

        let handle = core
            .create(
                &pid,
                Path::new("/compiled.o"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"\x00\x00").unwrap();
        core.close(&pid, handle).unwrap();

        let handle = core
            .create(
                &pid,
                Path::new("/cache.pyc"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"\x00\x00").unwrap();
        core.close(&pid, handle).unwrap();

        let handle = core
            .create(
                &pid,
                Path::new("/debug.log"),
                &crate::OpenOptions {
                    read: true,
                    write: true,
                    create: true,
                    ..Default::default()
                },
            )
            .unwrap();
        core.write(&pid, handle, 0, b"some log").unwrap();
        core.close(&pid, handle).unwrap();

        let snap_id = core.snapshot_create_for_pid(&pid, Some("base")).unwrap();
        let branch_id = core.branch_create_from_snapshot(snap_id, Some("aggressive")).unwrap();

        let mut buf = Vec::new();
        let config = ArchivalConfig {
            compression: CompressionAlgorithm::None,
            pruning_policy: PruningPolicy::Aggressive,
        };

        let manifest = export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

        assert!(manifest.files_pruned > 0, "Expected some files pruned");

        // Verify archive contents
        let mut archive = tar::Archive::new(&buf[..]);
        let paths: Vec<String> = archive
            .entries()
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path().unwrap().to_string_lossy().to_string())
            .collect();

        assert!(
            paths.iter().any(|p| p.contains("main.rs")),
            "main.rs should be included, got {:?}",
            paths
        );
        assert!(
            !paths.iter().any(|p| p.contains("compiled.o")),
            ".o files should be excluded, got {:?}",
            paths
        );
        assert!(
            !paths.iter().any(|p| p.contains("cache.pyc")),
            ".pyc files should be excluded, got {:?}",
            paths
        );
        assert!(
            !paths.iter().any(|p| p.contains("debug.log")),
            ".log files should be excluded, got {:?}",
            paths
        );
    }

    /// A PAX record's length field counts the whole record, its own digits
    /// included (POSIX.1-2008 `pax`, "pax Extended Header").
    #[test]
    fn test_pax_records_count_their_own_length() {
        assert_eq!(pax_record("a", b"b"), b"6 a=b\n".to_vec());
        // A one-digit length would make it 10 bytes; with two it is 11.
        assert_eq!(pax_record("k", b"xxxxx"), b"11 k=xxxxx\n".to_vec());
        let long = pax_record(PAX_LINK_TARGET, &[b'x'; 90]);
        let digits = long.iter().position(|b| *b == b' ').expect("a length field");
        let len: usize = std::str::from_utf8(&long[..digits]).unwrap().parse().unwrap();
        assert_eq!(len, long.len());
    }

    /// A branch holding each Windows link kind (Windows-Sandbox-Transparency
    /// M2/M3) survives an export / import round trip with its kind: a file
    /// symbolic link, a directory symbolic link and a junction come back as
    /// themselves, with their stored targets — not all as file symbolic
    /// links, which is what a bare tar `Symlink` entry would make of them.
    #[test]
    fn test_archive_round_trip_keeps_each_link_kind() {
        use crate::LinkKind;
        let core = test_core();
        let pid = PID::new(1);
        let links = [
            ("/l_symfile", "tfile.txt", LinkKind::Symlink),
            ("/l_symdir", "tdir", LinkKind::DirectorySymlink),
            ("/l_junc", r"\??\C:\ws\tdir", LinkKind::Junction),
        ];
        for (path, target, kind) in links {
            core.create_link(&pid, Path::new(path), target, kind, false)
                .unwrap_or_else(|e| panic!("create {path}: {e:?}"));
        }
        let snap_id = core.snapshot_create_for_pid(&pid, Some("links")).unwrap();
        let branch_id = core.branch_create_from_snapshot(snap_id, Some("links")).unwrap();

        for compression in [CompressionAlgorithm::Zstd, CompressionAlgorithm::None] {
            let config = ArchivalConfig {
                compression,
                ..Default::default()
            };
            let mut buf = Vec::new();
            export_branch_archive(&core, branch_id, &mut buf, &config).unwrap();

            let core2 = test_core();
            let (imported, _metadata) = import_branch_archive(&core2, &buf[..], None, &config)
                .expect("import an archive holding links");
            let pid2 = PID::new(50002);
            core2.register_process(50002, 0, 0, 0);
            core2.bind_process_to_branch_for_interpose_with_pid(imported, 50002).unwrap();
            for (path, target, kind) in links {
                let (got_target, got_kind) = core2
                    .link_query(&pid2, Path::new(path))
                    .unwrap_or_else(|e| panic!("{path} after import: {e:?}"));
                assert_eq!(
                    (got_target.as_str(), got_kind),
                    (target, kind),
                    "{path} lost its target or kind through the archive"
                );
            }
        }
    }
}
