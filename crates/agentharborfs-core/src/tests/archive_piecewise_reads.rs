// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A branch archive holds the whole content of each file, however the
//! storage hands that content back
//! (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md` § 5
//! "Branch Data Archival": the archive carries the files of the branch's
//! upper layer, with their content).
//!
//! [`StorageBackend::read`] answers how many bytes it read, which may be fewer
//! than were asked for — as `read(2)` may. The backend here returns at most a
//! few bytes per call, so the export has to read each file many times over.

use super::*;
use crate::archive::export_branch_archive;
use crate::config::{ArchivalConfig, CompressionAlgorithm, PruningPolicy};
use crate::storage::{InMemoryBackend, StorageBackend};
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

/// The most bytes one `read` of [`PieceReadBackend`] returns.
const PIECE: usize = 4;

/// In-memory storage whose `read` returns at most [`PIECE`] bytes per call.
/// Everything else is the real `InMemoryBackend`.
struct PieceReadBackend {
    inner: InMemoryBackend,
}

impl StorageBackend for PieceReadBackend {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn read(
        &self,
        id: crate::types::ContentId,
        offset: u64,
        buf: &mut [u8],
    ) -> crate::error::FsResult<usize> {
        let len = buf.len().min(PIECE);
        self.inner.read(id, offset, &mut buf[..len])
    }
    fn write(
        &self,
        id: crate::types::ContentId,
        offset: u64,
        data: &[u8],
    ) -> crate::error::FsResult<usize> {
        self.inner.write(id, offset, data)
    }
    fn truncate(&self, id: crate::types::ContentId, new_len: u64) -> crate::error::FsResult<()> {
        self.inner.truncate(id, new_len)
    }
    fn allocate(&self, initial: &[u8]) -> crate::error::FsResult<crate::types::ContentId> {
        self.inner.allocate(initial)
    }
    fn clone_cow(
        &self,
        base: crate::types::ContentId,
    ) -> crate::error::FsResult<crate::types::ContentId> {
        self.inner.clone_cow(base)
    }
    fn seal(&self, id: crate::types::ContentId) -> crate::error::FsResult<()> {
        self.inner.seal(id)
    }
}

/// A file the storage returns four bytes at a time is archived whole: its
/// tar entry has the file's size and every one of its bytes, in order.
///
/// Kills `archive.rs: replace - with + in walk_and_archive`.
#[test]
fn export_archives_the_whole_file_when_storage_returns_it_in_pieces() {
    let mut core = super::test_core();
    core.set_storage(Arc::new(PieceReadBackend {
        inner: InMemoryBackend::new(),
    }));
    let pid = core.register_process(1000, 1, 0, 0);
    // 1000 bytes that differ from their neighbours: any byte read twice,
    // skipped or put in the wrong place shows.
    let content: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let handle = core
        .create(&pid, Path::new("/pieces.bin"), &super::rw_create())
        .expect("create /pieces.bin");
    assert_eq!(
        core.write(&pid, handle, 0, &content).expect("write /pieces.bin"),
        content.len()
    );
    core.close(&pid, handle).expect("close /pieces.bin");

    let config = ArchivalConfig {
        pruning_policy: PruningPolicy::Disabled,
        compression: CompressionAlgorithm::None,
    };
    let mut archive = Vec::new();
    let manifest = export_branch_archive(&core, BranchId::DEFAULT, &mut archive, &config)
        .expect("export the default branch");
    assert!(
        manifest.total_bytes >= content.len() as u64,
        "the manifest counts the file's bytes: {manifest:?}"
    );

    let mut archived = None;
    let mut reader = tar::Archive::new(&archive[..]);
    for entry in reader.entries().expect("list the archive") {
        let mut entry = entry.expect("read an archive entry");
        if entry.path().expect("entry path") == Path::new("pieces.bin") {
            assert_eq!(
                entry.header().size().expect("entry size"),
                content.len() as u64
            );
            let mut bytes = Vec::new();
            entry.read_to_end(&mut bytes).expect("read the archived file");
            archived = Some(bytes);
        }
    }
    let archived = archived.expect("the archive has an entry for pieces.bin");
    assert_eq!(archived.len(), content.len(), "archived length");
    assert!(
        archived == content,
        "the archived bytes are the file's bytes"
    );
}
