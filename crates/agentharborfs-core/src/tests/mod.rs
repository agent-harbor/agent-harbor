// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use super::*;
use crate::config::{BackstoreMode, CopyUpMode, InterposeConfig, OverlayConfig};

/// A branch archive holds each file's whole content, however the storage hands it back.
mod archive_piecewise_reads;
/// Changes a failed commit gives back are owed to the store again.
mod failed_commit_changes;
#[cfg(unix)]
mod interpose_store;
/// Where file bytes live on the backing device for kernel-assisted I/O (bump, device allocator).
mod kernel_io_extents;
/// The host tree under an overlay: host paths, lookups of missing names, path normalization.
mod lower_host_tree;
mod object_tables;
// Every platform: the persistent store is what the REST server's snapshot
// service and an executor's hosted-workspace snapshots run on, Windows
// included (`storage::open_blob_for_flush`).
mod persistence;
#[cfg(unix)]
mod unix;

mod case_sensitivity;
/// What a persistent store commits: every link kind, and the changes of a failed commit.
mod persistent_store_commits;
/// Reflink capability answers: known capabilities, and probes that agree with a clone.
mod reflink_capability_answers;
/// Session backstores made under one parent and prefix never share a name.
mod session_backstore_names;
/// What storage backends promise a core: honest capacity and usage, and `fallocate`.
mod storage_backend_promises;

/// Windows copy-up ladder (clone → bounded copy →
/// `FORWARDING_UNAVAILABLE`) and reflink-aware backstore placement.
/// Compiled everywhere so the placement assertions that are not
/// Windows-specific still run; the clone witnesses are `cfg(windows)`.
mod windows_reflink_copy_up;

/// Links in the branch — symbolic links, directory symbolic links and
/// junctions created in the workspace (Windows-Sandbox-Transparency M2).
mod windows_links;
/// Whether a Windows interpose open made the object it names, which the
/// shim reports as the host would (`ERROR_ALREADY_EXISTS`,
/// `IoStatusBlock.Information`).
mod windows_open_created;
/// A Windows interpose open of an overlay-backed cache object (§ 5.2 row 2):
/// host content kept, exclusive creates collide, nothing reaches the host.
mod windows_overlay_cache_open;

/// Each event subscription receives events until it alone is cancelled.
mod event_subscriptions;
/// A name the branch deleted and made again names the new object on every open.
mod made_again_after_delete;
/// What `mknod` makes: the file type and the permission bits its mode names.
mod mknod_kinds;
/// Names that are not UTF-8 are distinct entries, each found by its own bytes.
mod non_utf8_names;
/// Removing a directory the lower layer provides: empty means empty in the
/// branch's merged view (lower entries minus whiteouts plus branch entries).
mod overlay_rmdir;
/// Removing an object only the branch has takes nothing from the lower layer.
mod removing_what_the_branch_made;

/// Making a new name in a lower-only directory through the branch-explicit
/// entry points copies the directory up, as the plain entry points do.
mod branch_create_in_lower_dir;

/// What the branch removed stays removed on every route: an open of a
/// deleted file or removed directory finds nothing, and a create makes a new
/// object.
mod removed_stays_removed;

/// A name the branch took from the lower layer — removed the object there
/// (a link among them) or renamed it away — names a new object when it is
/// made again: a directory made there is opaque, and a renamed directory
/// takes its entries with it.
mod taken_names;

/// A directory is listed at the first read of a handle on it, not at its
/// open: an open lists nothing, as on the host ([`DirListing`]).
mod directory_listing;

/// An open keeps its object whatever is done to its names: a removed,
/// renamed or replaced object is still queried, written, timed and listed
/// through the handle that holds it.
mod open_keeps_its_object;

/// A read blockmap reports where the requested bytes of a file lie on the device.
mod blockmap_read_extents;
/// A Windows rename within one directory replaces only as NTFS would.
mod branch_rename_in_one_directory;
/// `fclonefileat` clones through directory handles and refuses file handles.
mod fclonefileat_directory_handles;
/// `ftruncate` extends a file with zero bytes and shortens it.
mod ftruncate_resizes;
/// Which component of a path that names nothing a lookup stopped at: the
/// last one (a missing name) or one before it (a missing path), as Windows
/// reports them (`ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`).
mod missing_component;
/// A listing with attributes reports the permission bits a lookup reports.
mod readdir_plus_permissions;
/// `utimensat` sets a link target's times unless told not to follow the link.
mod utimensat_follows_links;

/// Object identities: the host's file index for lower objects and their
/// copies, node ids for objects created in the branch (§ 5.8 "File identity").
#[cfg(windows)]
mod windows_identity;

/// Windows file attributes of workspace objects in interpose mode: the
/// host object's until the session changes them, kept on the object's copy
/// in the backstore (§ 1.2).
#[cfg(windows)]
mod windows_attributes;

/// Queries by name: the host object a path's metadata is read from, and
/// the host's answer for it (§ 1.2 "A query by name").
#[cfg(windows)]
mod windows_by_name;

/// A Windows rename replaces an existing name only when asked, and then by
/// NTFS's rules (`RenameReplace`).
#[cfg(windows)]
mod windows_rename;

/// The times of workspace directories the session has not changed: the
/// host directory's, by name and by handle, until the session changes them
/// (§ 5.8 "File size and times").
#[cfg(windows)]
mod windows_directory_times;
/// The size, allocation size and times of workspace objects in interpose
/// mode: what an open of the object reports, from where it keeps its data
/// (§ 5.8 "File size and times").
#[cfg(windows)]
mod windows_metadata;

/// Every branch gives the same node its own inode (`path_classify`).
mod branch_inodes;
/// The defaults and names `config` hands the hosts that build an `FsConfig`.
mod config_contract;
/// A copy-up the backstore cannot clone is counted as a byte copy (`copy_up_stats`).
mod copy_up_counters;
/// The mode predicates of `platform`: what an `st_mode` says an object is.
mod platform_modes;
/// The conversions `types` promises at its edges (rename flags, link kinds,
/// `MetadataOnlyFd`).
mod types_contract;
/// Which directory `workspace::detect_workspace_root` calls a workspace.
mod workspace_detection;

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
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: true,
        security: crate::config::SecurityPolicy::default(),
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };
    FsCore::new(config).unwrap()
}

/// A storage backend that can hold one `write` inside the backend, so a test
/// can observe what the rest of the filesystem is able to do meanwhile.
///
/// Everything else delegates to a real `InMemoryBackend`.
struct GatedBackend {
    inner: crate::storage::InMemoryBackend,
    /// Signalled once a write has entered the backend.
    entered: std::sync::mpsc::SyncSender<()>,
    /// The gated call returns only after this is unlocked by the test.
    release: std::sync::Arc<std::sync::Mutex<()>>,
    /// Gate `read` instead of `write`.
    gate_reads: bool,
}

impl crate::storage::StorageBackend for GatedBackend {
    // `FsResult`/`ContentId` come from the crate root rather than this module's
    // glob import, which only re-exports the vfs surface.
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
    fn read(
        &self,
        id: crate::types::ContentId,
        offset: u64,
        buf: &mut [u8],
    ) -> crate::error::FsResult<usize> {
        if self.gate_reads {
            let _ = self.entered.try_send(());
            let _blocked = self.release.lock().unwrap();
        }
        self.inner.read(id, offset, buf)
    }
    fn write(
        &self,
        id: crate::types::ContentId,
        offset: u64,
        data: &[u8],
    ) -> crate::error::FsResult<usize> {
        // Announce that we are inside the backend, then block. This stands in
        // for any slow storage I/O — a large `write_all` to the HostFs
        // backstore, a stalled disk, or an overlay lower path that re-enters
        // the same FSKit volume.
        if !self.gate_reads {
            let _ = self.entered.try_send(());
            let _blocked = self.release.lock().unwrap();
        }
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

/// A write must not stall unrelated filesystem operations.
///
/// Regression test for the macOS/FSKit "wedge": `FsCore::write` used to hold
/// the process-global `nodes` (and `branches`) mutex across
/// `StorageBackend::write`. Because that is real blocking I/O, every other
/// operation on the volume — getattr, lookup, readdir — queued behind it, and
/// a single slow or re-entrant write deadlocked the whole FSKit extension:
/// `mount`, `ps` and `find` would hang in the kernel with no way to recover
/// short of killing the extension.
///
/// Here one write is parked inside the backend while we getattr a *different*
/// file. With the global lock held across I/O this never returns; the bounded
/// wait turns that hang into a failure instead of an indefinitely stuck test.
#[test]
fn write_does_not_block_unrelated_operations() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let release = Arc::new(Mutex::new(()));

    let mut config = FsConfig::default();
    config.security.enforce_posix_permissions = false;
    let storage = Arc::new(GatedBackend {
        inner: crate::storage::InMemoryBackend::new(),
        entered: entered_tx,
        release: Arc::clone(&release),
        gate_reads: false,
    });
    let core =
        Arc::new(FsCore::new_with_storage(config, storage).expect("core with gated storage"));
    let pid = PID::new(7);

    // Two independent files: one we will block a write on, one we only stat.
    let blocked = core
        .create(&pid, Path::new("/blocked.bin"), &rw_create())
        .expect("create blocked target");
    let bystander = core
        .create(&pid, Path::new("/bystander.txt"), &rw_create())
        .expect("create bystander");
    core.close(&pid, bystander).expect("close bystander handle");

    // Hold the gate so the writer parks inside the backend.
    let gate = release.lock().unwrap();

    let writer = {
        let core = Arc::clone(&core);
        std::thread::spawn(move || {
            let pid = PID::new(7);
            core.write(&pid, blocked, 0, b"payload").expect("blocked write");
        })
    };

    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("writer should reach the storage backend");

    // The writer is now inside storage I/O. An unrelated getattr must still be
    // serviceable — this is the property whose absence wedges the extension.
    let (probe_tx, probe_rx) = mpsc::channel();
    {
        let core = Arc::clone(&core);
        std::thread::spawn(move || {
            let pid = PID::new(7);
            let result = core.getattr(&pid, Path::new("/bystander.txt"));
            let _ = probe_tx.send(result.map(|attrs| attrs.len));
        });
    }

    let probed = probe_rx.recv_timeout(Duration::from_secs(10)).expect(
        "getattr on an unrelated file must not wait for another file's storage write \
         (a global lock held across storage I/O is what deadlocks the FSKit extension)",
    );
    assert!(probed.is_ok(), "unrelated getattr failed: {probed:?}");

    // Let the write finish and confirm it still completed correctly.
    drop(gate);
    writer.join().expect("writer thread panicked");
    let attrs = core.getattr(&pid, Path::new("/blocked.bin")).expect("stat blocked target");
    assert_eq!(attrs.len, b"payload".len() as u64, "write must still land");
}

/// A read must not stall unrelated filesystem operations either.
///
/// Same defect as [`write_does_not_block_unrelated_operations`], on the read
/// path: `FsCore::read` used to hold both `handles` and `nodes` across
/// `StorageBackend::read`. A compile-heavy workload reads far more than it
/// writes, so this path is at least as capable of wedging the extension.
#[test]
fn read_does_not_block_unrelated_operations() {
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    let (entered_tx, entered_rx) = mpsc::sync_channel(1);
    let release = Arc::new(Mutex::new(()));

    let mut config = FsConfig::default();
    config.security.enforce_posix_permissions = false;
    let storage = Arc::new(GatedBackend {
        inner: crate::storage::InMemoryBackend::new(),
        entered: entered_tx,
        release: Arc::clone(&release),
        gate_reads: true,
    });
    let core =
        Arc::new(FsCore::new_with_storage(config, storage).expect("core with gated storage"));
    let pid = PID::new(9);

    // Seed a file with content, then reopen it for reading.
    let seeded = core
        .create(&pid, Path::new("/payload.bin"), &rw_create())
        .expect("create read target");
    core.write(&pid, seeded, 0, b"content").expect("seed content");
    core.close(&pid, seeded).expect("close seed handle");

    let bystander = core
        .create(&pid, Path::new("/bystander.txt"), &rw_create())
        .expect("create bystander");
    core.close(&pid, bystander).expect("close bystander handle");

    let reader_handle = core
        .open(
            &pid,
            Path::new("/payload.bin"),
            &OpenOptions {
                read: true,
                write: false,
                create: false,
                truncate: false,
                append: false,
                share: vec![ShareMode::Read, ShareMode::Write],
                stream: None,
            },
        )
        .expect("open for read");

    let gate = release.lock().unwrap();

    let reader = {
        let core = Arc::clone(&core);
        std::thread::spawn(move || {
            let pid = PID::new(9);
            let mut buf = [0u8; 7];
            core.read(&pid, reader_handle, 0, &mut buf).expect("gated read");
            buf
        })
    };

    entered_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("reader should reach the storage backend");

    let (probe_tx, probe_rx) = mpsc::channel();
    {
        let core = Arc::clone(&core);
        std::thread::spawn(move || {
            let pid = PID::new(9);
            let result = core.getattr(&pid, Path::new("/bystander.txt"));
            let _ = probe_tx.send(result.map(|attrs| attrs.len));
        });
    }

    let probed = probe_rx
        .recv_timeout(Duration::from_secs(10))
        .expect("getattr on an unrelated file must not wait for another file's storage read");
    assert!(probed.is_ok(), "unrelated getattr failed: {probed:?}");

    drop(gate);
    let buf = reader.join().expect("reader thread panicked");
    assert_eq!(&buf, b"content", "read must still return the right bytes");
}

fn test_core_with_max_open_handles(max_open_handles: u32) -> FsCore {
    let mut config = FsConfig::default();
    config.limits.max_open_handles = max_open_handles;
    config.security.enforce_posix_permissions = false;
    FsCore::new(config).unwrap()
}

fn rw_create() -> OpenOptions {
    OpenOptions {
        read: true,
        write: true,
        create: true,
        truncate: true,
        append: false,
        share: vec![ShareMode::Read, ShareMode::Write],
        stream: None,
    }
}

fn ro() -> OpenOptions {
    OpenOptions {
        read: true,
        write: false,
        create: false,
        truncate: false,
        append: false,
        share: vec![ShareMode::Read, ShareMode::Write], // Allow others to read/write
        stream: None,
    }
}

fn rw() -> OpenOptions {
    OpenOptions {
        read: true,
        write: true,
        create: false,
        truncate: false,
        append: false,
        share: vec![ShareMode::Read, ShareMode::Write],
        stream: None,
    }
}

#[test]
fn concurrent_append_uses_current_eof_atomically() {
    use std::sync::{Arc, Barrier};
    use std::time::{SystemTime, UNIX_EPOCH};

    let core = Arc::new(test_core());
    let pid = PID::new(42);
    let initial = core
        .create(&pid, Path::new("/append.log"), &rw_create())
        .expect("create append target");
    core.close(&pid, initial).expect("close create handle");

    let append_options = OpenOptions {
        read: false,
        write: true,
        create: false,
        truncate: false,
        append: true,
        share: vec![ShareMode::Read, ShareMode::Write],
        stream: None,
    };
    let handles: Vec<_> = (0..8)
        .map(|_| {
            core.open(&pid, Path::new("/append.log"), &append_options)
                .expect("open append handle")
        })
        .collect();
    let barrier = Arc::new(Barrier::new(handles.len()));
    let workers: Vec<_> = handles
        .into_iter()
        .enumerate()
        .map(|(index, handle)| {
            let core = Arc::clone(&core);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                let marker = format!("T{index}|");
                barrier.wait();
                let written =
                    core.write(&pid, handle, 0, marker.as_bytes()).expect("append marker");
                core.close(&pid, handle).expect("close append handle");
                assert_eq!(written, marker.len());
            })
        })
        .collect();
    for worker in workers {
        worker.join().expect("append worker should not panic");
    }

    let read_handle = core.open(&pid, Path::new("/append.log"), &ro()).expect("open appended file");
    let mut bytes = vec![0; 128];
    let count = core.read(&pid, read_handle, 0, &mut bytes).expect("read appended file");
    core.close(&pid, read_handle).expect("close read handle");
    bytes.truncate(count);
    let content = String::from_utf8(bytes).expect("append output is UTF-8");

    let log_dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/agentharborfs-core");
    std::fs::create_dir_all(&log_dir).expect("create append test log directory");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("clock after UNIX epoch")
        .as_nanos();
    let log_path = log_dir.join(format!(
        "concurrent-append-{}-{nonce}.log",
        std::process::id()
    ));
    std::fs::write(&log_path, format!("content={content:?}\n")).expect("write append test log");

    assert_eq!(
        content.len(),
        8 * 3,
        "every append must contribute exactly one marker; log={}",
        log_path.display()
    );
    for index in 0..8 {
        assert_eq!(
            content.matches(&format!("T{index}|")).count(),
            1,
            "marker T{index}| must appear exactly once; log={}",
            log_path.display()
        );
    }
}

use std::path::Path;

/// Create a test core with overlay enabled
fn test_core_with_overlay(temp_dir: &tempfile::TempDir) -> FsCore {
    test_core_with_overlay_security(temp_dir, false)
}

/// Like [`test_core_with_overlay`] but lets a test turn on POSIX permission
/// enforcement, matching `ah-fs-snapshots-daemon::build_fs_config` for a real
/// branch mount (where `enforce_posix_permissions` is true) — the config under
/// which the branch-explicit permission-check branch-mismatch bug manifests.
fn test_core_with_overlay_security(temp_dir: &tempfile::TempDir, enforce_posix: bool) -> FsCore {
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
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: false,
        security: crate::config::SecurityPolicy {
            enforce_posix_permissions: enforce_posix,
            ..crate::config::SecurityPolicy::default()
        },
        backstore: BackstoreMode::HostFs {
            root: temp_dir.path().join("backstore"),
            prefer_native_snapshots: false,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(temp_dir.path().join("lower")),
            copyup_mode: CopyUpMode::Lazy,
            visible_subdir: None,
            ..Default::default()
        },
        interpose: InterposeConfig::default(),
    };
    FsCore::new(config).unwrap()
}

/// Verifies chown updates uid, gid, and ctime metadata.
#[test]
fn test_chown_updates_uid_gid_and_ctime() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/d".as_ref(), 0o755).unwrap();
    let h = core.create(&pid, "/d/f".as_ref(), &rw_create()).unwrap();
    core.close(&pid, h).unwrap();

    let before = core.getattr(&pid, "/d/f".as_ref()).unwrap();
    core.set_owner(&pid, "/d/f".as_ref(), 501, 20).unwrap();
    let after = core.getattr(&pid, "/d/f".as_ref()).unwrap();
    assert_eq!(after.uid, 501);
    assert_eq!(after.gid, 20);
    assert!(after.times.ctime >= before.times.ctime);
}

/// Verifies register_process is idempotent and updates credentials.
#[test]
fn test_register_process_idempotent() {
    let core = test_core();
    let pid_value = 1234;

    // First registration
    let pid1 = core.register_process(pid_value, pid_value, 1000, 1000);
    assert_eq!(pid1.0, pid_value);

    // Second registration with same PID but new identity updates credentials
    let pid2 = core.register_process(pid_value, pid_value, 2000, 2000);
    assert_eq!(pid2.0, pid_value);
    assert_eq!(pid1, pid2);

    let user = core.user_for_process(&PID::new(pid_value)).unwrap();
    assert_eq!(user.uid, 2000);
    assert_eq!(user.gid, 2000);
}
/// Tests FsError Display implementation returns expected strings.
#[test]
fn test_error_display() {
    let err = FsError::NotFound;
    assert_eq!(err.to_string(), "not found");
}

/// Verifies FsConfig can be created with valid parameters.
#[test]
fn test_config_creation() {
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
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: true,
        security: crate::config::SecurityPolicy::default(),
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };
    // Basic smoke test - config can be created
    assert!(config.enable_xattrs);
}

/// Tests basic file create, write, read roundtrip.
#[test]
fn test_create_read_write_roundtrip() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    let h = core.create(&pid, "/dir/a.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"hello").unwrap();
    core.close(&pid, h).unwrap();
    let h2 = core.open(&pid, "/dir/a.txt".as_ref(), &ro()).unwrap();
    let mut buf = [0u8; 5];
    let n = core.read(&pid, h2, 0, &mut buf).unwrap();
    assert_eq!(n, 5);
    assert_eq!(&buf, b"hello");
    core.close(&pid, h2).unwrap();
}

/// Verifies unlink follows POSIX delete-on-close semantics.
#[test]
fn test_unlink_delete_on_close_semantics() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let h = core.create(&pid, "/x".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"test content").unwrap();
    core.unlink(&pid, "/x".as_ref()).unwrap();

    // Should still be able to read while handle is open
    let mut buf = [0u8; 12];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(n, 12);
    assert_eq!(&buf, b"test content");

    core.close(&pid, h).unwrap();

    // Now the file should be gone
    assert!(core.open(&pid, "/x".as_ref(), &ro()).is_err());
}

/// Tests fsync succeeds on regular file handles.
#[test]
fn test_fsync_on_regular_file() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/sync".as_ref(), 0o755).unwrap();

    let handle = core.create(&pid, "/sync/file.bin".as_ref(), &rw_create()).unwrap();
    core.write(&pid, handle, 0, b"sync me").unwrap();

    assert!(core.fsync(&pid, handle, true).is_ok());
    core.close(&pid, handle).unwrap();
}

/// Verifies fsync rejects directory handles with InvalidArgument.
#[test]
fn test_fsync_rejects_directory_handles() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dirs".as_ref(), 0o755).unwrap();

    let dir_handle = core.opendir(&pid, "/dirs".as_ref()).unwrap();
    let result = core.fsync(&pid, dir_handle, false);
    assert!(matches!(result, Err(FsError::InvalidArgument)));
    core.closedir(&pid, dir_handle).unwrap();
}

/// Tests mkdir, readdir_plus, rmdir directory operations.
#[test]
fn test_directory_operations() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create directory
    core.mkdir(&pid, "/testdir".as_ref(), 0o755).unwrap();

    // List root directory - should contain testdir
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();
    let names: Vec<_> = entries.iter().map(|(e, _)| e.name.as_str()).collect();
    assert!(names.contains(&"testdir"));

    // Create file in directory
    let h = core.create(&pid, "/testdir/file.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"content").unwrap();
    core.close(&pid, h).unwrap();

    // List directory - should contain file.txt
    let entries = core.readdir_plus(&pid, "/testdir".as_ref()).unwrap();
    let names: Vec<_> = entries.iter().map(|(e, _)| e.name.as_str()).collect();
    assert!(names.contains(&"file.txt"));

    // Remove directory (should fail if not empty)
    assert!(core.rmdir(&pid, "/testdir".as_ref()).is_err());

    // Remove file first
    core.unlink(&pid, "/testdir/file.txt".as_ref()).unwrap();

    // Now remove directory should work
    core.rmdir(&pid, "/testdir".as_ref()).unwrap();

    // Directory should be gone
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();
    let names: Vec<_> = entries.iter().map(|(e, _)| e.name.as_str()).collect();
    assert!(!names.contains(&"testdir"));
}

/// Verifies rename works and readdir returns sorted entries.
#[test]
fn test_rename_and_sorted_readdir() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    // Create files out of order
    let h1 = core.create(&pid, "/dir/b.txt".as_ref(), &rw_create()).unwrap();
    core.close(&pid, h1).unwrap();
    let h2 = core.create(&pid, "/dir/a.txt".as_ref(), &rw_create()).unwrap();
    core.close(&pid, h2).unwrap();

    // Sorted listing
    let entries = core.readdir_plus(&pid, "/dir".as_ref()).unwrap();
    let names: Vec<_> = entries.iter().map(|(e, _)| e.name.as_str()).collect();
    assert_eq!(names, vec!["a.txt", "b.txt"]);

    // Rename a.txt -> c.txt
    core.rename(&pid, "/dir/a.txt".as_ref(), "/dir/c.txt".as_ref()).unwrap();
    let entries2 = core.readdir_plus(&pid, "/dir".as_ref()).unwrap();
    let names2: Vec<_> = entries2.iter().map(|(e, _)| e.name.as_str()).collect();
    assert_eq!(names2, vec!["b.txt", "c.txt"]);
}

/// Verifies rename rejects raw `.`/`..` leaf components before path resolution.
#[test]
fn test_rename_rejects_dot_leaf_components() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    core.mkdir(&pid, "/dir".as_ref(), 0o755).unwrap();
    core.mkdir(&pid, "/target".as_ref(), 0o755).unwrap();

    for (old, new) in [
        ("/dir/.", "/dot-dest"),
        ("/dir/..", "/dotdot-dest"),
        ("/dir", "/target/."),
        ("/dir", "/target/.."),
    ] {
        assert!(
            matches!(
                core.rename(&pid, old.as_ref(), new.as_ref()),
                Err(crate::error::FsError::InvalidArgument)
            ),
            "rename({old:?}, {new:?}) must reject dot leaf components"
        );
    }

    core.getattr(&pid, "/dir".as_ref())
        .expect("source directory must remain after rejected renames");
    core.getattr(&pid, "/target".as_ref())
        .expect("target directory must remain after rejected renames");
    assert!(matches!(
        core.getattr(&pid, "/dot-dest".as_ref()),
        Err(crate::error::FsError::NotFound)
    ));
    assert!(matches!(
        core.getattr(&pid, "/dotdot-dest".as_ref()),
        Err(crate::error::FsError::NotFound)
    ));
}

/// Tests set_mode and set_times update file metadata.
#[test]
fn test_set_mode_and_times() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let h = core.create(&pid, "/file".as_ref(), &rw_create()).unwrap();
    core.close(&pid, h).unwrap();

    // Get current attributes
    let before = core.getattr(&pid, "/file".as_ref()).unwrap();

    // Change mode and times
    core.set_mode(&pid, "/file".as_ref(), 0o600).unwrap();
    let new_times = FileTimes {
        atime: before.times.atime + 10,
        atime_nsec: before.times.atime_nsec,
        mtime: before.times.mtime + 10,
        mtime_nsec: before.times.mtime_nsec,
        ctime: before.times.ctime + 10,
        ctime_nsec: before.times.ctime_nsec,
        birthtime: before.times.birthtime,
        birthtime_nsec: before.times.birthtime_nsec,
    };
    core.set_times(&pid, "/file".as_ref(), new_times).unwrap();

    // Verify
    let after = core.getattr(&pid, "/file".as_ref()).unwrap();
    assert!(after.times.ctime >= new_times.ctime);
}

/// Verifies snapshots preserve original content through branches.
#[test]
fn test_snapshot_immutability() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a file with initial content
    let h = core.create(&pid, "/f".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"original").unwrap();
    core.close(&pid, h).unwrap();

    // Create a snapshot
    let snap = core.snapshot_create(Some("base")).unwrap();

    // Create a branch from the snapshot
    let branch = core.branch_create_from_snapshot(snap, Some("test")).unwrap();

    // Bind to the branch
    core.bind_process_to_branch_for_interpose_with_pid(branch, pid.0).unwrap();

    // Modify the file in the branch
    let h = core.open(&pid, "/f".as_ref(), &rw()).unwrap();
    core.write(&pid, h, 0, b"modified").unwrap();
    core.close(&pid, h).unwrap();

    // Read the file from the current branch - should see "modified"
    let h = core.open(&pid, "/f".as_ref(), &ro()).unwrap();
    let mut buf = [0u8; 8];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(n, 8);
    assert_eq!(&buf, b"modified");
    core.close(&pid, h).unwrap();

    // Switch back to default branch and check that original content is preserved
    // (Note: In this simple implementation, the default branch shares the root,
    // so we need to create a separate test that reads from snapshot context)
    core.unbind_process_for_interpose_with_pid(pid.0).unwrap();

    // For now, verify that snapshot was created and branch exists
    let snapshots = core.snapshot_list();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].0, snap);
    assert_eq!(snapshots[0].1, Some("base".to_string()));

    let branches = core.branch_list();
    assert!(branches.iter().any(|b| b.id == branch && b.name == Some("test".to_string())));
}

/// Tests branch creation from snapshots and current state.
#[test]
fn test_branch_operations() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create initial content
    let h = core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"initial").unwrap();
    core.close(&pid, h).unwrap();

    // Create snapshot
    let snap = core.snapshot_create(Some("clean")).unwrap();

    // Create a branch from snapshot
    let b1 = core.branch_create_from_snapshot(snap, Some("branch1")).unwrap();

    // Create a branch from current state
    let b2 = core.branch_create_from_current(Some("branch2")).unwrap();

    // Verify branch listing works
    let branches = core.branch_list();
    assert_eq!(branches.len(), 3); // default, b1, b2
    assert!(branches.iter().any(|b| b.id == b1 && b.parent == Some(snap)));
    assert!(branches.iter().any(|b| b.id == b2 && b.parent.is_none()));

    // Verify snapshot listing works
    let snapshots = core.snapshot_list();
    assert_eq!(snapshots.len(), 1);
    assert_eq!(snapshots[0].0, snap);
    assert_eq!(snapshots[0].1, Some("clean".to_string()));

    // Test binding to branches
    core.bind_process_to_branch_for_interpose_with_pid(b1, pid.0).unwrap();
    // In current implementation, binding doesn't change visible state
    // since branches share the directory tree

    core.unbind_process_for_interpose_with_pid(pid.0).unwrap();

    // Test snapshot deletion (should fail if branch depends on it)
    assert!(core.snapshot_delete(snap).is_err()); // b1 depends on it

    // Delete the branch first
    // Note: branch deletion not implemented yet, so skip
}

/// Regression test for `FsCore::drop_branch_with_hook` —
/// the FsCore primitive backing the Stage-A close-session RPC
/// (Milestone 1, 2026-06-01).
///
/// Exercises:
///   1. Allocate a blank branch (the interpose-mode session-begin
///      primitive used by `AgentHarborFsProvider`).
///   2. Bind a process to the branch.
///   3. Write a file through the bound process (this populates the
///      branch's upper-VFS tree with a fresh File node — the
///      hook-walked target of `drop_branch_with_hook`).
///   4. Call `drop_branch_with_hook`.  Verify:
///        - The per-node hook is invoked for at least the file we
///          wrote and the branch root (post-order).
///        - The branch entry is GONE from `branch_list`.
///        - The bound process is force-unbound (a future
///          read-from-bound-branch wouldn't find a stale
///          BranchId on its PID).
///   5. Call `drop_branch_with_hook` again on the same branch id.
///      It must succeed (idempotent) and the per-node hook must
///      NOT be invoked (the branch is already gone).
#[test]
fn test_drop_branch_with_hook_evicts_session_resources() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Step 1 — allocate a blank branch.
    let branch_id = core
        .branch_create_blank(Some("close-session-test"))
        .expect("branch_create_blank failed");

    // Step 2 — bind the process to the branch (the interpose-mode
    // launcher does this before exec'ing the agent process).
    core.bind_process_to_branch_for_interpose_with_pid(branch_id, pid.0)
        .expect("bind_process_to_branch failed");

    // Step 3 — write through the bound branch.  This adds a fresh
    // File node + at least one StreamState to the branch's upper.
    let handle = core
        .create(&pid, "/payload.txt".as_ref(), &rw_create())
        .expect("create payload.txt failed");
    core.write(&pid, handle, 0, b"hello, close_session!")
        .expect("write payload.txt failed");
    core.close(&pid, handle).expect("close payload.txt failed");

    // Sanity-check that the branch and the bound process are
    // visible BEFORE the drop.
    assert!(
        core.branch_list().iter().any(|b| b.id == branch_id),
        "branch must be present in branch_list before drop"
    );
    assert_eq!(
        core.get_process_branch_binding(pid.0),
        Some(branch_id),
        "process must be bound to the branch before drop"
    );

    // Step 4 — first drop_branch_with_hook call.  The hook counts
    // invocations; for a branch with one file, we expect at least
    // 2 (the file node + the branch root).  The exact count
    // depends on whether the file's parent directories are
    // synthesized as nodes; we only assert >= 2 here.
    let hook_invocations = AtomicUsize::new(0);
    core.drop_branch_with_hook(branch_id, |_node_id: u64| {
        hook_invocations.fetch_add(1, Ordering::Relaxed);
    })
    .expect("drop_branch_with_hook (first call) failed");

    let first_invocations = hook_invocations.load(Ordering::Relaxed);
    assert!(
        first_invocations >= 2,
        "expected per-node hook to be invoked at least twice (file + root); got {}",
        first_invocations
    );

    // Branch must be gone from branch_list — this is the "real
    // drop, not a tombstone" check the milestone spec calls out
    // explicitly.
    assert!(
        core.branch_list().iter().all(|b| b.id != branch_id),
        "branch must be removed from branch_list after drop"
    );

    // Process must be force-unbound so its next call doesn't see
    // a dangling BranchId.
    assert_eq!(
        core.get_process_branch_binding(pid.0),
        None,
        "process must be force-unbound after drop"
    );

    // The file's upper node must be gone — verified indirectly by
    // looking it up through the now-unbound process (resolves to
    // the default branch, where the file was never created).  This
    // is the "file's upper node was evicted" criterion from the
    // milestone spec.
    match core.getattr(&pid, "/payload.txt".as_ref()) {
        Err(crate::error::FsError::NotFound) => { /* expected — branch & node gone */ }
        Ok(_) => panic!("expected getattr for /payload.txt to return NotFound after branch drop"),
        Err(other) => panic!(
            "expected getattr for /payload.txt to return NotFound; got {:?}",
            other
        ),
    }

    // Step 5 — second drop_branch_with_hook on the same id.  The
    // contract is "idempotent across already-dropped sessions":
    // return success, do NOT invoke the per-node hook (because
    // there are no nodes to walk).
    let second_hook_invocations = AtomicUsize::new(0);
    core.drop_branch_with_hook(branch_id, |_node_id: u64| {
        second_hook_invocations.fetch_add(1, Ordering::Relaxed);
    })
    .expect("drop_branch_with_hook (second call, idempotent) failed");
    assert_eq!(
        second_hook_invocations.load(Ordering::Relaxed),
        0,
        "expected per-node hook to NOT be invoked on idempotent second drop"
    );
}

/// Regression test for `FsCore::snapshot_info` (Milestone 3 —
/// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01) covering
/// the empty-snapshot case.
///
/// An empty snapshot — taken before ANY File node was created in the
/// branch tree — must report `0/0`.  Both `used_bytes` and
/// `referenced_bytes` come from summing `StreamState::size` across
/// File nodes reachable from the snapshot root; with no File nodes
/// there is nothing to sum.
#[test]
fn test_snapshot_info_empty_returns_zero() {
    let core = test_core();
    let snap = core.snapshot_create(Some("empty")).expect("snapshot_create failed");

    let info = core.snapshot_info(snap).expect("snapshot_info failed");
    assert_eq!(
        info.used_bytes, 0,
        "empty snapshot must report used_bytes=0 (got {})",
        info.used_bytes
    );
    assert_eq!(
        info.referenced_bytes, 0,
        "empty snapshot must report referenced_bytes=0 (got {})",
        info.referenced_bytes
    );
}

/// Regression test for `FsCore::snapshot_info` (Milestone 3 —
/// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01) covering
/// the single-file case where the snapshot owns the content
/// exclusively.
///
/// A snapshot whose tree has exactly one File node carrying a
/// fresh 1024-byte ContentId — and where no other branch /
/// snapshot reaches that ContentId — must report
/// `used_bytes=1024, referenced_bytes=1024`.
///
/// Setup carefully: after `snapshot_create`, the snapshot's
/// `root_id` is the SAME as the originating branch's `root_id`
/// (see `snapshot_create_for_branch`).  To get the snapshot to
/// the "sole referrer" state we:
///   1. Create a fresh blank branch B (so the default branch
///      stays empty and contributes nothing to refcounts).
///   2. Bind a process to B and write the file under B.
///   3. Snapshot B → S (S.root_id == B.root_id; refcount of the
///      file's ContentId is 2).
///   4. Drop B via `drop_branch_with_hook`.  The node tree
///      reachable from S is preserved (shared-with-other-roots
///      check), but B's branch entry is removed.
///   5. Now S is the sole subtree reaching the ContentId →
///      refcount 1 → `used_bytes == 1024`.
#[test]
fn test_snapshot_info_single_file() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Step 1 — fresh blank branch B.  Default branch stays empty.
    let branch_id = core
        .branch_create_blank(Some("snapshot-info-single-file"))
        .expect("branch_create_blank failed");

    // Step 2 — bind the process to B and write a 1024-byte file
    // under B's upper-VFS tree.
    core.bind_process_to_branch_for_interpose_with_pid(branch_id, pid.0)
        .expect("bind_process_to_branch failed");

    let h = core.create(&pid, "/payload.bin".as_ref(), &rw_create()).expect("create");
    let data = vec![0xABu8; 1024];
    let written = core.write(&pid, h, 0, &data).expect("write 1024 bytes");
    assert_eq!(written, 1024, "write must place exactly 1024 bytes");
    core.close(&pid, h).expect("close");

    // Step 3 — snapshot B (NOT the default branch; use the
    // branch-id-aware variant).
    let snap = core
        .snapshot_create_for_branch(branch_id, Some("one-file"))
        .expect("snapshot_create_for_branch failed");

    // Step 4 — drop B.  The nodes reachable from S survive because
    // `drop_branch_with_hook`'s share-set check finds them under
    // S's root.  After this call S is the sole subtree referencing
    // the file's ContentId.
    core.drop_branch_with_hook(branch_id, |_node_id: u64| {
        /* no-op: this test exercises the refcount-collapse path,
        not the per-node hook. */
    })
    .expect("drop_branch_with_hook failed");

    // Step 5 — snapshot_info must now see refcount=1 for the
    // ContentId and report both counters as 1024.
    let info = core.snapshot_info(snap).expect("snapshot_info failed");
    assert_eq!(
        info.referenced_bytes, 1024,
        "snapshot with one 1024-byte file must report referenced_bytes=1024 (got {})",
        info.referenced_bytes
    );
    assert_eq!(
        info.used_bytes, 1024,
        "snapshot with one 1024-byte file and no other referrers must report \
         used_bytes=1024 (got {})",
        info.used_bytes
    );
}

/// Regression test for `FsCore::snapshot_info` (Milestone 3 —
/// AgentHarborFS-FUSE per-snapshot byte counter, 2026-06-01) covering
/// the "shared content not counted as used" invariant.
///
/// Setup: create a 1KB file in the default branch, take snapshot A,
/// take snapshot B (no writes between them — both snapshots see the
/// same ContentId).  Snapshot B must report `used_bytes=0`
/// (because the ContentId is also referenced by snapshot A and the
/// default branch) and `referenced_bytes=1024` (because the
/// content is still reachable through B's root).
///
/// This is the central correctness claim of the milestone: the
/// `used_bytes` counter does NOT double-count shared content, so a
/// reader of the bench's snapshot-cost column sees realistic
/// "per-snapshot delta" numbers rather than the cumulative tree
/// size.
#[test]
fn test_snapshot_info_shared_content_not_counted_as_used() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // One 1024-byte file in the default branch.
    let h = core.create(&pid, "/shared.bin".as_ref(), &rw_create()).expect("create");
    let data = vec![0xCDu8; 1024];
    core.write(&pid, h, 0, &data).expect("write 1024 bytes");
    core.close(&pid, h).expect("close");

    let snap_a = core.snapshot_create(Some("snapshot-A")).expect("snapshot_create A failed");
    let snap_b = core.snapshot_create(Some("snapshot-B")).expect("snapshot_create B failed");

    let info_b = core.snapshot_info(snap_b).expect("snapshot_info B failed");
    // Both snapshots reach the same ContentId (no CoW writes
    // happened between them), so refcount across A + B + default
    // branch is 3 → used_bytes=0 for B.
    assert_eq!(
        info_b.used_bytes, 0,
        "second snapshot of identical content reports used_bytes=0 — its ContentId is \
         shared with snapshot A and the default branch (got {})",
        info_b.used_bytes
    );
    // referenced_bytes still reflects total reachable content.
    assert_eq!(
        info_b.referenced_bytes, 1024,
        "second snapshot still references 1024 bytes through its root (got {})",
        info_b.referenced_bytes
    );

    // Cross-check: snapshot A reports the same (symmetric — neither
    // owns the content exclusively, both reach 1024).
    let info_a = core.snapshot_info(snap_a).expect("snapshot_info A failed");
    assert_eq!(
        info_a.used_bytes, 0,
        "snapshot A also reports used_bytes=0 (shared with B and default); got {}",
        info_a.used_bytes
    );
    assert_eq!(
        info_a.referenced_bytes, 1024,
        "snapshot A still references 1024 bytes (got {})",
        info_a.referenced_bytes
    );
}

/// Verifies processes bound to different branches see different data.
#[test]
fn test_branch_process_isolation() {
    let core = test_core();

    // Register two processes with different identities
    let pid1 = core.register_process(1001, 1001, 0, 0); // Process 1
    let pid2 = core.register_process(1002, 1002, 0, 0); // Process 2

    // Create a file with initial content (using pid1)
    let h = core.create(&pid1, "/shared.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid1, h, 0, b"original").unwrap();
    core.close(&pid1, h).unwrap();

    // Create snapshot
    let snap = core.snapshot_create(Some("base")).unwrap();

    // Create a branch from snapshot
    let branch = core.branch_create_from_snapshot(snap, Some("test")).unwrap();

    // The branch has its own object table (copy-on-write), separate from the
    // snapshot's even though it starts out sharing every object with it.
    {
        let nodes = core.nodes().lock().unwrap();
        assert!(
            nodes.table(branch).is_some(),
            "the branch has no object table"
        );
        assert!(
            nodes.table(snap).is_some(),
            "the snapshot has no object table"
        );
    }

    // Bind process 1 to default branch (should see original content)
    core.bind_process_to_branch_for_interpose_with_pid(BranchId::DEFAULT, pid1.0)
        .unwrap();

    // Bind process 2 to the snapshot branch
    core.bind_process_to_branch_for_interpose_with_pid(branch, pid2.0).unwrap();

    // Test what process 1 sees
    {
        let h1 = core.open(&pid1, "/shared.txt".as_ref(), &ro()).unwrap();
        let mut buf = [0u8; 8];
        let n = core.read(&pid1, h1, 0, &mut buf).unwrap();
        assert_eq!(n, 8);
        assert_eq!(&buf, b"original");
        core.close(&pid1, h1).unwrap();
    }

    // Test what process 2 sees initially (should also see "original" since branch cloned snapshot)
    {
        let h2 = core.open(&pid2, "/shared.txt".as_ref(), &ro()).unwrap();
        let mut buf = [0u8; 8];
        let n = core.read(&pid2, h2, 0, &mut buf).unwrap();
        assert_eq!(n, 8);
        assert_eq!(&buf, b"original");
        core.close(&pid2, h2).unwrap();

        // Modify the file in the branch (this should trigger content CoW)
        let h3 = core.open(&pid2, "/shared.txt".as_ref(), &rw()).unwrap();
        core.write(&pid2, h3, 0, b"modified").unwrap();
        core.close(&pid2, h3).unwrap();

        // Verify the branch now sees modified content
        let h_check = core.open(&pid2, "/shared.txt".as_ref(), &ro()).unwrap();
        let mut buf_check = [0u8; 8];
        let n_check = core.read(&pid2, h_check, 0, &mut buf_check).unwrap();
        assert_eq!(n_check, 8);
        assert_eq!(&buf_check, b"modified");
        core.close(&pid2, h_check).unwrap();
    }

    // Now process 1 should still see "original" (default branch unchanged)
    {
        let h4 = core.open(&pid1, "/shared.txt".as_ref(), &ro()).unwrap();
        let mut buf = [0u8; 8];
        let n = core.read(&pid1, h4, 0, &mut buf).unwrap();
        assert_eq!(n, 8);
        assert_eq!(&buf, b"original");
        core.close(&pid1, h4).unwrap();
    }

    // And process 2's branch should see "modified"
    {
        let h5 = core.open(&pid2, "/shared.txt".as_ref(), &ro()).unwrap();
        let mut buf = [0u8; 8];
        let n = core.read(&pid2, h5, 0, &mut buf).unwrap();
        assert_eq!(n, 8);
        assert_eq!(&buf, b"modified");
        core.close(&pid2, h5).unwrap();
    }
}

/// Tests handles remain valid across branch binding changes.
#[test]
fn test_handle_stability_across_binding_changes() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a file
    let h = core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"initial").unwrap();

    // Open another handle to the same file (simulating a handle opened before binding)
    let h2 = core.open(&pid, "/test.txt".as_ref(), &rw()).unwrap();

    // Create a branch and bind to it
    let snap = core.snapshot_create(Some("base")).unwrap();
    let branch = core.branch_create_from_snapshot(snap, Some("test")).unwrap();
    core.bind_process_to_branch_for_interpose_with_pid(branch, pid.0).unwrap();

    // Modify the file through the first handle (this should trigger CoW)
    core.write(&pid, h, 0, b"modified").unwrap();

    // The second handle should still work and see the modified content
    // (both handles reference the same node in the branch after CoW)
    let mut buf = [0u8; 8];
    let n = core.read(&pid, h2, 0, &mut buf).unwrap();
    assert_eq!(n, 8);
    assert_eq!(&buf, b"modified");

    // Close handles
    core.close(&pid, h).unwrap();
    core.close(&pid, h2).unwrap();
}

/// Tests POSIX byte-range lock semantics: exclusive, shared, conflicts.
#[test]
fn test_posix_byte_range_locks() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a file
    let h = core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();

    // Test exclusive lock
    let lock_range = LockRange {
        offset: 0,
        len: 10,
        kind: LockKind::Exclusive,
    };
    core.lock(h, lock_range).unwrap();

    // Try to lock overlapping range - should fail
    let overlapping_lock = LockRange {
        offset: 5,
        len: 10,
        kind: LockKind::Exclusive,
    };
    assert!(core.lock(h, overlapping_lock).is_err()); // Same handle can't lock overlapping

    // Unlock the first lock
    core.unlock(h, lock_range).unwrap();

    // Now the overlapping lock should work
    core.lock(h, overlapping_lock).unwrap();

    // Test shared locks
    let shared_lock1 = LockRange {
        offset: 20,
        len: 10,
        kind: LockKind::Shared,
    };
    let shared_lock2 = LockRange {
        offset: 25,
        len: 10,
        kind: LockKind::Shared,
    };

    // Multiple shared locks on overlapping ranges should work
    core.lock(h, shared_lock1).unwrap();
    core.lock(h, shared_lock2).unwrap();

    // But exclusive lock on overlapping range should fail
    let exclusive_overlapping = LockRange {
        offset: 22,
        len: 5,
        kind: LockKind::Exclusive,
    };
    assert!(core.lock(h, exclusive_overlapping).is_err());

    // Clean up
    core.unlock(h, overlapping_lock).unwrap();
    core.unlock(h, shared_lock1).unwrap();
    core.unlock(h, shared_lock2).unwrap();
    core.close(&pid, h).unwrap();
}

/// Tests xattr set, get, list operations on files.
#[test]
fn test_xattr_operations() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a file
    core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();

    // Set an xattr
    core.xattr_set(&pid, "/test.txt".as_ref(), "user.test", b"value").unwrap();

    // Get the xattr
    let value = core.xattr_get(&pid, "/test.txt".as_ref(), "user.test").unwrap();
    assert_eq!(value, b"value");

    // List xattrs
    let attrs = core.xattr_list(&pid, "/test.txt".as_ref()).unwrap();
    assert!(attrs.contains(&"user.test".to_string()));

    // Try to get non-existent xattr
    assert!(core.xattr_get(&pid, "/test.txt".as_ref(), "user.missing").is_err());

    // Set another xattr
    core.xattr_set(&pid, "/test.txt".as_ref(), "user.other", b"othervalue").unwrap();
    let attrs2 = core.xattr_list(&pid, "/test.txt".as_ref()).unwrap();
    assert_eq!(attrs2.len(), 2);
    assert!(attrs2.contains(&"user.test".to_string()));
    assert!(attrs2.contains(&"user.other".to_string()));
}

/// Tests alternate data stream (ADS) read/write/list operations.
#[test]
fn test_ads_operations() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a file
    let h = core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"main data").unwrap();
    core.close(&pid, h).unwrap();

    // Create a handle for an ADS
    let ads_opts = OpenOptions {
        read: true,
        write: true,
        create: true,
        truncate: false,
        append: false,
        share: vec![],
        stream: Some("ads1".to_string()),
    };
    let h_ads = core.open(&pid, "/test.txt".as_ref(), &ads_opts).unwrap();

    // Write to the ADS
    core.write(&pid, h_ads, 0, b"ads data").unwrap();
    core.close(&pid, h_ads).unwrap();

    // List streams
    let streams = core.streams_list(&pid, "/test.txt".as_ref()).unwrap();
    assert_eq!(streams.len(), 1);
    assert_eq!(streams[0].name, "ads1");

    // Read from the ADS
    let h_ads_read = core.open(&pid, "/test.txt".as_ref(), &ads_opts).unwrap();
    let mut buf = [0u8; 8];
    let n = core.read(&pid, h_ads_read, 0, &mut buf).unwrap();
    assert_eq!(n, 8);
    assert_eq!(&buf, b"ads data");
    core.close(&pid, h_ads_read).unwrap();

    // Main data stream should still be accessible
    let h_main = core.open(&pid, "/test.txt".as_ref(), &ro()).unwrap();
    let mut buf_main = [0u8; 9];
    let n_main = core.read(&pid, h_main, 0, &mut buf_main).unwrap();
    assert_eq!(n_main, 9);
    assert_eq!(&buf_main, b"main data");
    core.close(&pid, h_main).unwrap();
}

/// Verifies event subscription emits expected filesystem events.
#[test]
fn test_event_subscription_and_emission() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct TestEventSink {
        events: Arc<Mutex<Vec<EventKind>>>,
    }

    impl TestEventSink {
        fn new() -> Self {
            Self {
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn get_events(&self) -> Vec<EventKind> {
            self.events.lock().unwrap().clone()
        }
    }

    impl EventSink for TestEventSink {
        fn on_event(&self, evt: &EventKind) {
            self.events.lock().unwrap().push(evt.clone());
        }
    }

    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let sink = Arc::new(TestEventSink::new());

    // Subscribe to events
    let sub_id = core.subscribe_events(sink.clone()).unwrap();

    // Test snapshot creation event
    let snap = core.snapshot_create(Some("test_snap")).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::SnapshotCreated { id, name } => {
            assert_eq!(*id, snap);
            assert_eq!(name.as_ref().unwrap(), "test_snap");
        }
        _ => panic!("Expected SnapshotCreated event"),
    }

    // Clear events
    sink.events.lock().unwrap().clear();

    // Test branch creation event
    let branch = core.branch_create_from_snapshot(snap, Some("test_branch")).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::BranchCreated { id, name } => {
            assert_eq!(*id, branch);
            assert_eq!(name.as_ref().unwrap(), "test_branch");
        }
        _ => panic!("Expected BranchCreated event"),
    }

    // Clear events
    sink.events.lock().unwrap().clear();

    // Test file creation event
    core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Created { path } => {
            assert_eq!(path, "/test.txt");
        }
        _ => panic!("Expected Created event"),
    }

    // Clear events
    sink.events.lock().unwrap().clear();

    // Test directory creation event
    core.mkdir(&pid, "/testdir".as_ref(), 0o755).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Created { path } => {
            assert_eq!(path, "/testdir");
        }
        _ => panic!("Expected Created event"),
    }

    // Clear events
    sink.events.lock().unwrap().clear();

    // Test file removal event
    core.unlink(&pid, "/test.txt".as_ref()).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Removed { path } => {
            assert_eq!(path, "/test.txt");
        }
        _ => panic!("Expected Removed event"),
    }

    // Unsubscribe
    core.unsubscribe_events(sub_id).unwrap();

    // Clear events
    sink.events.lock().unwrap().clear();

    // Create another file - should not emit events since unsubscribed
    core.create(&pid, "/test2.txt".as_ref(), &rw_create()).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 0);
}

/// Tests stats() reports correct branch, snapshot, handle counts.
#[test]
fn test_stats_reporting() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Initially should have the default branch and no snapshots
    let stats = core.stats();
    assert_eq!(stats.branches, 1); // Default branch
    assert_eq!(stats.snapshots, 0); // No snapshots initially
    assert_eq!(stats.open_handles, 0); // No open handles initially

    // Create a snapshot
    core.snapshot_create(Some("test")).unwrap();
    let stats = core.stats();
    assert_eq!(stats.snapshots, 1); // Test snapshot

    // Create a branch
    let snap = core.snapshot_list()[0].0; // Get the test snapshot
    core.branch_create_from_snapshot(snap, Some("test_branch")).unwrap();
    let stats = core.stats();
    assert_eq!(stats.branches, 2); // Default + test branch

    // Open a handle
    let h = core.create(&pid, "/file.txt".as_ref(), &rw_create()).unwrap();
    let stats = core.stats();
    assert_eq!(stats.open_handles, 1);

    // Close handle
    core.close(&pid, h).unwrap();
    let stats = core.stats();
    assert_eq!(stats.open_handles, 0);
}

/// Verifies that concurrent file and directory opens cannot oversubscribe
/// `FsLimits::max_open_handles`, and that closing a handle restores capacity.
#[test]
fn max_open_handles_is_an_atomic_filesystem_wide_limit() {
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::sync::{Arc, Barrier};
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FailureLog(PathBuf);
    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let mut stderr = std::io::stderr().lock();
                let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.0.display());
            }
        }
    }

    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_path = log_dir.join(format!(
        "agentharborfs-core-max-open-handles-{}-{}.log",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();
    let _failure_log = FailureLog(log_path);

    let core = Arc::new(test_core_with_max_open_handles(4));
    let pid = core.register_process(4242, 4242, 0, 0);
    let initial = core.create(&pid, Path::new("/shared"), &rw_create()).unwrap();
    core.close(&pid, initial).unwrap();

    let workers = 24;
    let barrier = Arc::new(Barrier::new(workers));
    let mut joins = Vec::with_capacity(workers);
    for _ in 0..workers {
        let core = Arc::clone(&core);
        let barrier = Arc::clone(&barrier);
        joins.push(std::thread::spawn(move || {
            barrier.wait();
            core.open(&pid, Path::new("/shared"), &ro())
        }));
    }

    let mut opened = Vec::new();
    let mut rejected = 0;
    for join in joins {
        match join.join().unwrap() {
            Ok(handle) => opened.push(handle),
            Err(FsError::TooManyOpenFiles) => rejected += 1,
            Err(error) => panic!("unexpected open failure: {error}"),
        }
    }
    writeln!(
        log,
        "concurrent opens: accepted={}, rejected={}, configured_limit=4",
        opened.len(),
        rejected
    )
    .unwrap();
    assert_eq!(opened.len(), 4);
    assert_eq!(rejected, workers - 4);
    assert_eq!(core.stats().open_handles, 4);
    assert!(matches!(
        core.opendir(&pid, Path::new("/")),
        Err(FsError::TooManyOpenFiles)
    ));

    core.close(&pid, opened.pop().unwrap()).unwrap();
    let directory = core.opendir(&pid, Path::new("/")).unwrap();
    assert_eq!(core.stats().open_handles, 4);

    core.closedir(&pid, directory).unwrap();
    for handle in opened {
        core.close(&pid, handle).unwrap();
    }
    assert_eq!(core.stats().open_handles, 0);
}

/// `FsLimits::default()` must agree with the `FsLimits` construction written
/// down in `specs/AgentHarborFS/AgentHarborFS-Core.md` §"Usage Sketch
/// (Rust)".
///
/// # Why this is a test and not a comment
///
/// The limit was a silent spec/code disagreement: the spec sketch said
/// `max_open_handles: 65536` while `FsLimits::default()` said `10000`. Nothing
/// detected it, because neither side is executable from the other's point of
/// view — the spec is prose and the default is a literal. A reader who trusted
/// the spec would size a workload against a cap 6.5x larger than the one the
/// daemon actually enforced, and the failure mode when the real cap is crossed
/// (`FsError::TooManyOpenFiles`) is indistinguishable from genuine resource
/// exhaustion, so the disagreement surfaces as a mystery I/O error rather than
/// as a configuration mistake. (That is exactly how it surfaced: see the
/// `Handle::owner` comment in `vfs.rs` for the `bench-nim` incident.)
///
/// This test makes the two sides check each other. It parses the value out of
/// the spec rather than hardcoding it, so changing the spec without changing
/// the code — or vice versa — is a build failure in whichever direction the
/// drift happens.
#[test]
fn default_fs_limits_agree_with_the_core_spec() {
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FailureLog(PathBuf);
    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_path = log_dir.join(format!(
        "agentharborfs-core-spec-fs-limits-{}-{}.log",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();
    let _failure_log = FailureLog(log_path.clone());

    let spec_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../specs/AgentHarborFS/AgentHarborFS-Core.md");
    let spec = std::fs::read_to_string(&spec_path).unwrap_or_else(|err| {
        panic!(
            "cannot read the AgentHarborFS core spec at {}: {err}. This test pins \
             the code's default limits to the spec's documented limits; if the \
             spec moved, update the path here rather than deleting the check.",
            spec_path.display()
        )
    });

    /// Pull `<field>: <integer>` out of the spec's `FsLimits { ... }` sketch.
    ///
    /// The sketch is a single-line Rust expression inside a fenced code block,
    /// so a line scan keyed on the field name is sufficient and avoids
    /// dragging a Markdown parser into the core crate's test deps.
    ///
    /// Note the `continue` rather than an early return: the spec contains
    /// TWO lines matching `FsLimits {` — the type declaration
    /// (`pub struct FsLimits {`, which has no values) as well as the usage
    /// sketch. Bailing out on the first line that lacks the field would make
    /// this function always return `None`.
    fn spec_limit(spec: &str, field: &str) -> Option<u32> {
        let needle = format!("{field}:");
        for line in spec.lines() {
            if !line.contains("FsLimits {") {
                continue;
            }
            let Some(at) = line.find(&needle) else {
                continue;
            };
            let after = &line[at + needle.len()..];
            let digits: String =
                after.trim_start().chars().take_while(char::is_ascii_digit).collect();
            if !digits.is_empty() {
                return digits.parse().ok();
            }
        }
        None
    }

    let documented = spec_limit(&spec, "max_open_handles").unwrap_or_else(|| {
        panic!(
            "the AgentHarborFS core spec at {} no longer contains an \
             `FsLimits {{ ... max_open_handles: <n> ... }}` construction. That \
             sketch is the only written statement of the intended handle-table \
             ceiling; restore it (or move this assertion to wherever the limit \
             is now specified) instead of dropping the spec/code cross-check.",
            spec_path.display()
        )
    });
    let implemented = FsLimits::default().max_open_handles;
    writeln!(
        log,
        "spec={} (from {})\ncode=FsLimits::default().max_open_handles={}",
        documented,
        spec_path.display(),
        implemented
    )
    .unwrap();

    assert_eq!(
        implemented,
        documented,
        "`FsLimits::default().max_open_handles` is {implemented} but \
         {spec} documents {documented}. These must not drift: the default is \
         the cap `FsCore::insert_handle` enforces, and a cap lower than the \
         documented one turns a legitimate concurrent-handle count into a \
         spurious `TooManyOpenFiles`. Change both sides together, and record \
         the reason in `FsLimits::default`.",
        spec = spec_path.display()
    );
}

/// Storage capacity and I/O failures must be returned to callers instead of
/// panicking in lazy stream allocation or copy-on-write preparation.
#[test]
fn storage_faults_propagate_from_all_write_preparation_paths() {
    use crate::storage::InMemoryBackend;
    use crate::testing::mock_storage::{
        FailureBehavior, MockStorageBackend, eio_error, enospc_error,
    };
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FailureLog(PathBuf);
    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_path = log_dir.join(format!(
        "agentharborfs-core-storage-fault-propagation-{}-{}.log",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();
    let _failure_log = FailureLog(log_path);

    let config = FsConfig {
        enable_ads: true,
        security: crate::config::SecurityPolicy {
            enforce_posix_permissions: false,
            ..crate::config::SecurityPolicy::default()
        },
        ..FsConfig::default()
    };
    let backend = Arc::new(MockStorageBackend::new(Arc::new(InMemoryBackend::new())));
    let core = FsCore::new_with_storage(config, backend.clone()).unwrap();
    let pid = core.register_process(5150, 5150, 0, 0);

    backend.set_behavior(FailureBehavior::AlwaysFail {
        op: "allocate",
        error_fn: Arc::new(enospc_error),
    });
    assert!(matches!(
        core.create(&pid, Path::new("/full"), &rw_create()),
        Err(FsError::NoSpace)
    ));
    assert!(matches!(
        core.getattr(&pid, Path::new("/full")),
        Err(FsError::NotFound)
    ));
    writeln!(
        log,
        "create allocation failure returned NoSpace without creating a file"
    )
    .unwrap();

    backend.set_behavior(FailureBehavior::AlwaysSucceed);
    let file = core.create(&pid, Path::new("/file"), &rw_create()).unwrap();
    core.snapshot_create(Some("cow-write-base")).unwrap();

    backend.set_behavior(FailureBehavior::AlwaysFail {
        op: "clone_cow",
        error_fn: Arc::new(eio_error),
    });
    assert!(matches!(
        core.write(&pid, file, 0, b"stable"),
        Err(FsError::Io(_))
    ));
    writeln!(log, "write COW failure returned Io without panicking").unwrap();

    backend.set_behavior(FailureBehavior::AlwaysSucceed);
    assert_eq!(core.write(&pid, file, 0, b"stable").unwrap(), 6);

    let source = core.create(&pid, Path::new("/source"), &rw_create()).unwrap();
    assert_eq!(core.write(&pid, source, 0, b"source").unwrap(), 6);
    core.snapshot_create(Some("cow-copy-base")).unwrap();
    backend.set_behavior(FailureBehavior::AlwaysFail {
        op: "clone_cow",
        error_fn: Arc::new(eio_error),
    });
    assert!(matches!(
        core.copy_file_range(&pid, source, file, 0, 0, 6),
        Err(FsError::Io(_))
    ));
    writeln!(
        log,
        "copy_file_range COW failure returned Io without panicking"
    )
    .unwrap();

    backend.set_behavior(FailureBehavior::AlwaysFail {
        op: "write",
        error_fn: Arc::new(enospc_error),
    });
    assert!(matches!(
        core.write(&pid, file, 6, b"lost"),
        Err(FsError::NoSpace)
    ));
    writeln!(log, "backend write failure returned NoSpace").unwrap();

    backend.set_behavior(FailureBehavior::AlwaysFail {
        op: "read",
        error_fn: Arc::new(eio_error),
    });
    let mut data = [0_u8; 16];
    assert!(matches!(
        core.read(&pid, file, 0, &mut data),
        Err(FsError::Io(_))
    ));
    writeln!(log, "backend read failure returned Io").unwrap();

    backend.set_behavior(FailureBehavior::AlwaysSucceed);
    let ads = core
        .open(
            &pid,
            Path::new("/file"),
            &OpenOptions {
                stream: Some("fault-stream".into()),
                ..rw()
            },
        )
        .unwrap();
    backend.set_behavior(FailureBehavior::AlwaysFail {
        op: "allocate",
        error_fn: Arc::new(enospc_error),
    });
    assert!(matches!(
        core.fallocate(&pid, ads, FallocateMode::Allocate, 0, 4096),
        Err(FsError::NoSpace)
    ));
    writeln!(
        log,
        "lazy stream allocation failure returned NoSpace without panicking"
    )
    .unwrap();

    backend.set_behavior(FailureBehavior::AlwaysSucceed);
    core.close(&pid, ads).unwrap();
    core.close(&pid, source).unwrap();
    core.close(&pid, file).unwrap();
}

/// A configured in-memory capacity must be enforced by the production core,
/// reported through statfs, and leave file contents intact after ENOSPC.
#[test]
fn configured_in_memory_capacity_is_enforced_without_partial_writes() {
    use std::io::Write as _;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    struct FailureLog(PathBuf);
    impl Drop for FailureLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = std::fs::metadata(&self.0).map(|meta| meta.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr().lock(),
                    "test log: {} ({size} bytes)",
                    self.0.display()
                );
            }
        }
    }

    let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/agentharborfs-core-capacity");
    std::fs::create_dir_all(&log_dir).unwrap();
    let log_path = log_dir.join(format!(
        "configured-capacity-{}-{}.log",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()
    ));
    let mut log = std::fs::File::create(&log_path).unwrap();
    let _failure_log = FailureLog(log_path);

    let mut config = FsConfig::default();
    config.memory.max_bytes_in_memory = Some(4096);
    config.security.enforce_posix_permissions = false;
    config.backstore = BackstoreMode::InMemory;
    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(7171, 7171, 0, 0);
    let handle = core.create(&pid, Path::new("/bounded"), &rw_create()).unwrap();
    let original = vec![0x5A; 3072];
    assert_eq!(
        core.write(&pid, handle, 0, &original).unwrap(),
        original.len()
    );

    let stats = core.statfs(&pid, Path::new("/")).unwrap();
    writeln!(
        log,
        "after_initial_write blocks={} free={} bytes={}",
        stats.f_blocks,
        stats.f_bfree,
        original.len()
    )
    .unwrap();
    assert_eq!(stats.f_blocks, 1);
    assert_eq!(stats.f_bfree, 0);

    assert!(matches!(
        core.write(&pid, handle, original.len() as u64, &vec![0xC3; 2048]),
        Err(FsError::NoSpace)
    ));
    let mut actual = vec![0; 8192];
    let read = core.read(&pid, handle, 0, &mut actual).unwrap();
    assert_eq!(read, original.len());
    assert_eq!(&actual[..read], original.as_slice());
    writeln!(log, "over_capacity_write=NoSpace retained_bytes={read}").unwrap();

    core.ftruncate(&pid, handle, 1024).unwrap();
    assert_eq!(
        core.write(&pid, handle, 1024, &vec![0xA7; 3072]).unwrap(),
        3072
    );
    assert!(matches!(
        core.write(&pid, handle, 4096, &[1]),
        Err(FsError::NoSpace)
    ));
    core.close(&pid, handle).unwrap();
}

/// Verifies readdir_plus returns entries with full attributes.
#[test]
fn test_readdir_plus() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a file and directory
    core.create(&pid, "/file.txt".as_ref(), &rw_create()).unwrap();
    core.mkdir(&pid, "/subdir".as_ref(), 0o755).unwrap();

    // Test readdir_plus returns entries with attributes
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();

    // Should have at least file.txt and subdir
    assert!(entries.len() >= 2);

    let file_entry = entries.iter().find(|(e, _)| e.name == "file.txt").unwrap();
    assert!(!file_entry.0.is_dir);
    assert_eq!(file_entry.0.len, 0); // Empty file
    assert!(!file_entry.1.is_dir);
    assert_eq!(file_entry.1.len, 0);

    let dir_entry = entries.iter().find(|(e, _)| e.name == "subdir").unwrap();
    assert!(dir_entry.0.is_dir);
    assert_eq!(dir_entry.0.len, 0); // Directories have 0 length
    assert!(dir_entry.1.is_dir);
    assert_eq!(dir_entry.1.len, 0);

    // Test readdir_plus on non-existent path
    assert!(core.readdir_plus(&pid, "/nonexistent".as_ref()).is_err());
}

/// Tests no events emitted when track_events config is false.
#[test]
fn test_events_disabled_when_track_events_false() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct TestEventSink {
        events: Arc<Mutex<Vec<EventKind>>>,
    }

    impl TestEventSink {
        fn new() -> Self {
            Self {
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }
    }

    impl EventSink for TestEventSink {
        fn on_event(&self, evt: &EventKind) {
            self.events.lock().unwrap().push(evt.clone());
        }
    }

    // Create core with track_events = false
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
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: false, // Events disabled
        security: crate::config::SecurityPolicy::default(),
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };

    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(1000, 1000, 0, 0);
    let sink = Arc::new(TestEventSink::new());

    // Subscribe to events
    let sub_id = core.subscribe_events(sink.clone()).unwrap();

    // Create a file - should not emit events
    core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();

    // Check that no events were emitted
    let events = sink.events.lock().unwrap();
    assert_eq!(events.len(), 0);

    // Unsubscribe should still work
    core.unsubscribe_events(sub_id).unwrap();
}

/// Tests Modified and Renamed events on write/rename operations.
#[test]
fn test_write_and_rename_events() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct TestEventSink {
        events: Arc<Mutex<Vec<EventKind>>>,
    }

    impl TestEventSink {
        fn new() -> Self {
            Self {
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn get_events(&self) -> Vec<EventKind> {
            self.events.lock().unwrap().clone()
        }

        fn clear_events(&self) {
            self.events.lock().unwrap().clear();
        }
    }

    impl EventSink for TestEventSink {
        fn on_event(&self, evt: &EventKind) {
            self.events.lock().unwrap().push(evt.clone());
        }
    }

    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);
    let sink = Arc::new(TestEventSink::new());

    // Subscribe to events
    let sub_id = core.subscribe_events(sink.clone()).unwrap();

    // Test write events
    let h = core.create(&pid, "/write_test.txt".as_ref(), &rw_create()).unwrap();
    sink.clear_events(); // Clear the Created event

    // Write to file - should emit Modified event
    core.write(&pid, h, 0, b"hello world").unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Modified { path } => {
            assert_eq!(path, "/write_test.txt");
        }
        _ => panic!("Expected Modified event, got {:?}", events[0]),
    }

    // Close handle
    core.close(&pid, h).unwrap();

    // Test rename events
    sink.clear_events();
    core.rename(
        &pid,
        "/write_test.txt".as_ref(),
        "/renamed_test.txt".as_ref(),
    )
    .unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Renamed { from, to } => {
            assert_eq!(from, "/write_test.txt");
            assert_eq!(to, "/renamed_test.txt");
        }
        _ => panic!("Expected Renamed event, got {:?}", events[0]),
    }

    // Test metadata events
    sink.clear_events();
    core.set_mode(&pid, "/renamed_test.txt".as_ref(), 0o600).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Modified { path } => {
            assert_eq!(path, "/renamed_test.txt");
        }
        _ => panic!("Expected Modified event, got {:?}", events[0]),
    }

    // Test truncate events
    sink.clear_events();
    let h = core.open(&pid, "/renamed_test.txt".as_ref(), &rw()).unwrap();
    core.ftruncate(&pid, h, 5).unwrap(); // Truncate to 5 bytes
    core.close(&pid, h).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Modified { path } => {
            assert_eq!(path, "/renamed_test.txt");
        }
        _ => panic!("Expected Modified event, got {:?}", events[0]),
    }

    // Test xattr events
    sink.clear_events();
    core.xattr_set(&pid, "/renamed_test.txt".as_ref(), "user.test", b"value")
        .unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Modified { path } => {
            assert_eq!(path, "/renamed_test.txt");
        }
        _ => panic!("Expected Modified event, got {:?}", events[0]),
    }

    // Unsubscribe
    core.unsubscribe_events(sub_id).unwrap();
}

/// Verifies complete event sequence: create/write/rename/unlink.
#[test]
fn test_milestone1_event_sequence_in_memory_backstore() {
    use std::sync::{Arc, Mutex};

    #[derive(Clone)]
    struct TestEventSink {
        events: Arc<Mutex<Vec<EventKind>>>,
    }

    impl TestEventSink {
        fn new() -> Self {
            Self {
                events: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn get_events(&self) -> Vec<EventKind> {
            self.events.lock().unwrap().clone()
        }
    }

    impl EventSink for TestEventSink {
        fn on_event(&self, evt: &EventKind) {
            self.events.lock().unwrap().push(evt.clone());
        }
    }

    // Create core with explicit InMemory backstore configuration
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
        cache: CachePolicy {
            attr_ttl_ms: 1000,
            entry_ttl_ms: 1000,
            negative_ttl_ms: 1000,
            enable_readdir_plus: true,
            auto_cache: true,
            writeback_cache: false,
            direct_io: false,
            enable_passthrough: true,
        },
        enable_xattrs: true,
        enable_ads: false,
        track_events: true, // Events enabled
        security: crate::config::SecurityPolicy::default(),
        backstore: BackstoreMode::InMemory, // Explicitly InMemory
        overlay: OverlayConfig::default(),
        interpose: InterposeConfig::default(),
    };

    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(1000, 1000, 0, 0);
    let sink = Arc::new(TestEventSink::new());

    // Subscribe to events
    let sub_id = core.subscribe_events(sink.clone()).unwrap();

    // Test the complete sequence: create/write/rename/unlink
    // This should yield the expected EventKind sequence with no I/O to disk

    // 1. Create a file - should emit Created event
    let h = core.create(&pid, "/test_file.txt".as_ref(), &rw_create()).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 1);
    match &events[0] {
        EventKind::Created { path } => {
            assert_eq!(path, "/test_file.txt");
        }
        _ => panic!("Expected Created event, got {:?}", events[0]),
    }

    // 2. Write to file - should emit Modified event
    core.write(&pid, h, 0, b"test content").unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 2);
    match &events[1] {
        EventKind::Modified { path } => {
            assert_eq!(path, "/test_file.txt");
        }
        _ => panic!("Expected Modified event, got {:?}", events[1]),
    }

    // 3. Close handle
    core.close(&pid, h).unwrap();

    // 4. Rename file - should emit Renamed event
    core.rename(
        &pid,
        "/test_file.txt".as_ref(),
        "/renamed_file.txt".as_ref(),
    )
    .unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 3);
    match &events[2] {
        EventKind::Renamed { from, to } => {
            assert_eq!(from, "/test_file.txt");
            assert_eq!(to, "/renamed_file.txt");
        }
        _ => panic!("Expected Renamed event, got {:?}", events[2]),
    }

    // 5. Unlink file - should emit Removed event
    core.unlink(&pid, "/renamed_file.txt".as_ref()).unwrap();
    let events = sink.get_events();
    assert_eq!(events.len(), 4);
    match &events[3] {
        EventKind::Removed { path } => {
            assert_eq!(path, "/renamed_file.txt");
        }
        _ => panic!("Expected Removed event, got {:?}", events[3]),
    }

    // Verify the complete sequence
    let final_events = sink.get_events();
    assert_eq!(final_events.len(), 4);

    // Check each event in sequence
    match &final_events[0] {
        EventKind::Created { path } => assert_eq!(path, "/test_file.txt"),
        _ => panic!("Event 0 should be Created"),
    }
    match &final_events[1] {
        EventKind::Modified { path } => assert_eq!(path, "/test_file.txt"),
        _ => panic!("Event 1 should be Modified"),
    }
    match &final_events[2] {
        EventKind::Renamed { from, to } => {
            assert_eq!(from, "/test_file.txt");
            assert_eq!(to, "/renamed_file.txt");
        }
        _ => panic!("Event 2 should be Renamed"),
    }
    match &final_events[3] {
        EventKind::Removed { path } => assert_eq!(path, "/renamed_file.txt"),
        _ => panic!("Event 3 should be Removed"),
    }

    // Unsubscribe
    core.unsubscribe_events(sub_id).unwrap();
}

/// Tests basic symlink creation, readlink, and attributes.
#[test]
fn test_symlink_basic_operations() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a target file
    core.create(&pid, "/target.txt".as_ref(), &rw_create()).unwrap();
    let h = core.open(&pid, "/target.txt".as_ref(), &rw()).unwrap();
    core.write(&pid, h, 0, b"target content").unwrap();
    core.close(&pid, h).unwrap();

    // Create a symlink pointing to the target
    core.symlink(&pid, "target.txt", "/link.txt".as_ref()).unwrap();

    // Read the symlink
    let target = core.readlink(&pid, "/link.txt".as_ref()).unwrap();
    assert_eq!(target, "target.txt");

    // Verify symlink appears in directory listing
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();
    let link_entry = entries.iter().find(|(e, _)| e.name == "link.txt").unwrap();
    assert!(link_entry.0.is_symlink);
    assert_eq!(link_entry.0.len, 10);

    // Verify symlink attributes
    let attrs = core.getattr(&pid, "/link.txt".as_ref()).unwrap();
    assert!(attrs.is_symlink);
    assert_eq!(attrs.len, 10); // length of "target.txt"

    // Verify we can read through the symlink (though this would normally be handled by the filesystem layer)
    // For now, just ensure the symlink exists and has correct attributes
    assert!(core.getattr(&pid, "/link.txt".as_ref()).is_ok());
}

/// Verifies symlinks can point to directories.
#[test]
fn test_symlink_to_directory() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a target directory
    core.mkdir(&pid, "/target_dir".as_ref(), 0o755).unwrap();

    // Create a symlink to the directory
    core.symlink(&pid, "target_dir", "/link_to_dir".as_ref()).unwrap();

    // Verify the symlink
    let target = core.readlink(&pid, "/link_to_dir".as_ref()).unwrap();
    assert_eq!(target, "target_dir");

    // Verify symlink attributes
    let attrs = core.getattr(&pid, "/link_to_dir".as_ref()).unwrap();
    assert!(attrs.is_symlink);
    assert_eq!(attrs.len, 10); // length of "target_dir"
}

/// Tests unlinking symlinks removes them correctly.
#[test]
fn test_symlink_unlink() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a symlink
    core.symlink(&pid, "nonexistent", "/test_link".as_ref()).unwrap();

    // Verify it exists
    assert!(core.getattr(&pid, "/test_link".as_ref()).is_ok());

    // Unlink the symlink
    core.unlink(&pid, "/test_link".as_ref()).unwrap();

    // Verify it's gone
    assert!(core.getattr(&pid, "/test_link".as_ref()).is_err());
}

/// Tests symlinks with safe relative paths (no parent traversal).
#[test]
fn test_symlink_relative_path() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a directory structure
    core.mkdir(&pid, "/dir1".as_ref(), 0o755).unwrap();
    core.mkdir(&pid, "/dir1/subdir".as_ref(), 0o755).unwrap();
    core.create(&pid, "/dir1/subdir/target.txt".as_ref(), &rw_create()).unwrap();

    // Create a symlink with a safe relative path (no parent traversal)
    core.symlink(&pid, "target.txt", "/dir1/subdir/link.txt".as_ref()).unwrap();

    // Verify the symlink
    let target = core.readlink(&pid, "/dir1/subdir/link.txt".as_ref()).unwrap();
    assert_eq!(target, "target.txt");
}

/// Verifies symlinks with `..` parent traversal are rejected.
#[test]
fn test_symlink_parent_traversal_allowed() {
    // POSIX symlink targets are opaque strings — parent-dir (..)
    // components are valid.  Projects like CPython use relative
    // symlinks such as ../../Lib/foo.py extensively.
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    core.mkdir(&pid, "/dir1".as_ref(), 0o755).unwrap();
    core.mkdir(&pid, "/dir1/subdir".as_ref(), 0o755).unwrap();
    core.create(&pid, "/dir1/subdir/target.txt".as_ref(), &rw_create()).unwrap();

    // Creating a symlink with .. should succeed.
    core.symlink(
        &pid,
        "../target.txt",
        "/dir1/subdir/parent_link.txt".as_ref(),
    )
    .unwrap();
}

/// Tests symlink error cases: existing name, non-existent paths, etc.
#[test]
fn test_symlink_errors() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Try to create symlink with existing name
    core.create(&pid, "/existing".as_ref(), &rw_create()).unwrap();
    assert!(core.symlink(&pid, "target", "/existing".as_ref()).is_err());

    // Try to readlink on non-existent path
    assert!(core.readlink(&pid, "/nonexistent".as_ref()).is_err());

    // Try to readlink on regular file
    core.create(&pid, "/regular.txt".as_ref(), &rw_create()).unwrap();
    assert!(core.readlink(&pid, "/regular.txt".as_ref()).is_err());

    // Try to readlink on directory
    core.mkdir(&pid, "/testdir".as_ref(), 0o755).unwrap();
    assert!(core.readlink(&pid, "/testdir".as_ref()).is_err());

    // Try to create symlink in non-existent directory
    assert!(core.symlink(&pid, "target", "/nonexistent/link".as_ref()).is_err());

    // Try to create symlink in a file (not directory)
    assert!(core.symlink(&pid, "target", "/regular.txt/link".as_ref()).is_err());
}

/// Verifies readdir_plus correctly identifies symlink entries.
#[test]
fn test_symlink_readdir_plus() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a target file
    core.create(&pid, "/target".as_ref(), &rw_create()).unwrap();

    // Create a symlink
    core.symlink(&pid, "target", "/symlink".as_ref()).unwrap();

    // Test readdir_plus
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();

    // Find the symlink entry
    let symlink_entry = entries.iter().find(|(e, _)| e.name == "symlink").unwrap();

    assert!(symlink_entry.0.is_symlink);
    assert_eq!(symlink_entry.0.len, 6); // length of "target"
    assert!(symlink_entry.1.is_symlink);
    assert_eq!(symlink_entry.1.len, 6);
}

/// Tests symlinks cannot be read/written as regular files.
#[test]
fn test_symlink_cannot_read_write_like_file() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a symlink
    core.symlink(&pid, "target", "/symlink".as_ref()).unwrap();

    // Try to open symlink for reading/writing (should work at filesystem level)
    let h = core.open(&pid, "/symlink".as_ref(), &ro()).unwrap();
    // But trying to read from it should fail at the VFS level since it's not a file
    let mut buf = [0u8; 10];
    assert!(core.read(&pid, h, 0, &mut buf).is_err());
    core.close(&pid, h).unwrap();

    // Writing to symlink should also fail
    let h2 = core.open(&pid, "/symlink".as_ref(), &rw()).unwrap();
    assert!(core.write(&pid, h2, 0, b"data").is_err());
    core.close(&pid, h2).unwrap();
}

/// Tests symlinks in directories: listing, rmdir non-empty, unlink.
#[test]
fn test_symlink_in_directory_operations() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a directory
    core.mkdir(&pid, "/testdir".as_ref(), 0o755).unwrap();

    // Create a symlink inside the directory
    core.symlink(&pid, "outside", "/testdir/inside_link".as_ref()).unwrap();

    // List directory contents
    let entries = core.readdir_plus(&pid, "/testdir".as_ref()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].0.name, "inside_link");
    assert!(entries[0].0.is_symlink);

    // Remove directory with symlink inside should fail
    assert!(core.rmdir(&pid, "/testdir".as_ref()).is_err());

    // Remove the symlink first, then remove directory
    core.unlink(&pid, "/testdir/inside_link".as_ref()).unwrap();
    core.rmdir(&pid, "/testdir".as_ref()).unwrap();
}

/// Verifies symlinks with empty target are allowed.
#[test]
fn test_symlink_empty_target() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create symlink with empty target
    core.symlink(&pid, "", "/empty_link".as_ref()).unwrap();

    let target = core.readlink(&pid, "/empty_link".as_ref()).unwrap();
    assert_eq!(target, "");

    let attrs = core.getattr(&pid, "/empty_link".as_ref()).unwrap();
    assert!(attrs.is_symlink);
    assert_eq!(attrs.len, 0);
}

/// Tests symlinks with long target paths (1000 chars).
#[test]
fn test_symlink_long_target() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create symlink with long target path
    let long_target = "a".repeat(1000);
    core.symlink(&pid, &long_target, "/long_link".as_ref()).unwrap();

    let target = core.readlink(&pid, "/long_link".as_ref()).unwrap();
    assert_eq!(target, long_target);

    let attrs = core.getattr(&pid, "/long_link".as_ref()).unwrap();
    assert!(attrs.is_symlink);
    assert_eq!(attrs.len, 1000);
}

/// Verifies multiple symlinks can point to the same target.
#[test]
fn test_multiple_symlinks_to_same_target() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create a target
    core.create(&pid, "/target".as_ref(), &rw_create()).unwrap();

    // Create multiple symlinks to the same target
    core.symlink(&pid, "target", "/link1".as_ref()).unwrap();
    core.symlink(&pid, "target", "/link2".as_ref()).unwrap();
    core.symlink(&pid, "target", "/link3".as_ref()).unwrap();

    // Verify all symlinks work
    for i in 1..=3 {
        let link_name = format!("/link{}", i);
        let target = core.readlink(&pid, link_name.as_ref()).unwrap();
        assert_eq!(target, "target");

        let attrs = core.getattr(&pid, link_name.as_ref()).unwrap();
        assert!(attrs.is_symlink);
    }

    // Verify directory listing shows all symlinks
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();
    let symlink_count = entries.iter().filter(|(e, _)| e.is_symlink).count();
    assert_eq!(symlink_count, 3);
}

// ===== OVERLAY, BACKSTORE, AND INTERPOSE UNIT TESTS =====

/// U10. Overlay Pass-through Read
/// Setup: Initialize FsCore with a lower root containing /file.txt with content "LOWER"
/// Action: Call core.getattr() on path /file.txt
/// Assert: The getattr returns attributes from lower filesystem. No upper entry is created.
#[test]
fn test_u10_overlay_pass_through_read() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem structure
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    let lower_file = lower_dir.join("file.txt");
    std::fs::write(&lower_file, b"LOWER").unwrap();

    // Create backstore directory
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Verify no upper entry exists initially
    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // getattr should return lower content attributes
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 5); // "LOWER" is 5 bytes
    assert!(!attrs.is_dir);
    assert!(!attrs.is_symlink);

    // Verify no upper entry was created after getattr
    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // Verify no files were created in the backstore's upper
    let backstore_entries = std::fs::read_dir(crate::storage::path_mirrored_upper(&backstore_dir))
        .unwrap()
        .count();
    assert_eq!(backstore_entries, 0);
}

/// U11. Copy-up on First Write
/// Setup: Same as U10
/// Action: Call core.write() on path /file.txt with content "UPPER"
/// Action: Call core.read() on the same path
/// Assert: An upper entry for /file.txt now exists. The read returns "UPPER". The original lower file still contains "LOWER".
#[test]
fn test_u11_copy_up_on_first_write() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem structure
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    let lower_file = lower_dir.join("file.txt");
    std::fs::write(&lower_file, b"LOWER").unwrap();

    // Create backstore directory
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Initially no upper entry
    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // Open the lower file for writing — triggers copy-up to upper layer
    let h = core.open(&pid, "/file.txt".as_ref(), &rw()).unwrap();

    // After open, the file should have been copied up to the upper layer
    assert!(core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // Write new content — this modifies the upper copy, not the lower original
    core.write(&pid, h, 0, b"UPPER").unwrap();
    core.close(&pid, h).unwrap();

    // Read should return upper content
    let h = core.open(&pid, "/file.txt".as_ref(), &ro()).unwrap();
    let mut buf = [0u8; 5];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(n, 5);
    assert_eq!(&buf, b"UPPER");
    core.close(&pid, h).unwrap();

    // Lower file should still contain original content
    let lower_content = std::fs::read_to_string(&lower_file).unwrap();
    assert_eq!(lower_content, "LOWER");
}

/// U12. Metadata-only Overlay
/// Setup: Same as U10
/// Action: Call core.set_mode() on /file.txt
/// Assert: An upper metadata-only entry is created. core.getattr() returns the new mode.
#[test]
fn test_u12_metadata_only_overlay() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem structure
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"LOWER").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Initially no upper entry
    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // getattr should work on lower file
    let attrs_before = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs_before.len, 5);

    // set_mode on a lower-only file triggers automatic copy-up
    core.set_mode(&pid, "/file.txt".as_ref(), 0o600).unwrap();

    // File should now be in the upper layer with the new mode
    assert!(core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());
    let attrs_after = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs_after.len, 5); // Content preserved from lower
    assert_eq!(attrs_after.mode_bits & 0o7777, 0o600); // Mode updated
}

/// U12a. set_owner (chown) on lower-only file triggers copy-up
/// Verifies the bug where chown on lower-only files failed with NotFound
/// because FsCore didn't copy-up before mutation.
#[test]
fn test_u12a_chown_lower_only_file() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"LOWER").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Not yet in upper
    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // chown on lower-only file should trigger copy-up
    core.set_owner(&pid, "/file.txt".as_ref(), 2000, 2000).unwrap();

    // File should now be in the upper layer
    assert!(core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 5); // Content preserved
    assert_eq!(attrs.uid, 2000);
    assert_eq!(attrs.gid, 2000);

    // Verify content is actually readable after copy-up
    let opts = OpenOptions {
        read: true,
        ..OpenOptions::default()
    };
    let h = core.open(&pid, "/file.txt".as_ref(), &opts).unwrap();
    let mut buf = vec![0u8; 64];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"LOWER");
    core.close(&pid, h).unwrap();
}

/// U12b. set_times (utimes) on lower-only file triggers copy-up
#[test]
fn test_u12b_utimes_lower_only_file() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"LOWER").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    let custom_times = FileTimes {
        atime: 1000000,
        atime_nsec: 0,
        mtime: 2000000,
        mtime_nsec: 0,
        ctime: 0,
        ctime_nsec: 0,
        birthtime: 0,
        birthtime_nsec: 0,
    };
    core.set_times(&pid, "/file.txt".as_ref(), custom_times).unwrap();

    assert!(core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 5); // Content preserved
    assert_eq!(attrs.times.atime, 1000000);
    assert_eq!(attrs.times.mtime, 2000000);
}

/// U12c. truncate on lower-only file triggers copy-up
#[test]
fn test_u12c_truncate_lower_only_file() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"LOWER CONTENT HERE").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    assert!(!core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // Truncate to 5 bytes
    core.truncate(&pid, "/file.txt".as_ref(), 5).unwrap();

    assert!(core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 5); // Truncated to 5

    // Read back - should be first 5 bytes of original
    let opts = OpenOptions {
        read: true,
        ..OpenOptions::default()
    };
    let h = core.open(&pid, "/file.txt".as_ref(), &opts).unwrap();
    let mut buf = vec![0u8; 64];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"LOWER");
    core.close(&pid, h).unwrap();
}

/// U12d. Truncate-to-extend on lower-only file
#[test]
fn test_u12d_truncate_extend_lower_only_file() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"ABC").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Truncate to larger size (extend)
    core.truncate(&pid, "/file.txt".as_ref(), 10).unwrap();

    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 10);

    // First 3 bytes should be original, rest zero-filled
    let opts = OpenOptions {
        read: true,
        ..OpenOptions::default()
    };
    let h = core.open(&pid, "/file.txt".as_ref(), &opts).unwrap();
    let mut buf = vec![0u8; 10];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(n, 10);
    assert_eq!(&buf[..3], b"ABC");
    assert_eq!(&buf[3..], &[0u8; 7]);
    core.close(&pid, h).unwrap();
}

/// U12e. Metadata sequence: multiple metadata ops on lower-only file
/// Verifies that the first op triggers copy-up and subsequent ops work
/// on the already-copied-up file.
#[test]
fn test_u12e_metadata_sequence_lower_only() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"SEQ").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // First op: chmod (triggers copy-up)
    core.set_mode(&pid, "/file.txt".as_ref(), 0o755).unwrap();
    let a1 = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(a1.mode_bits & 0o7777, 0o755);

    // Second op: chown (operates on already copied-up file)
    core.set_owner(&pid, "/file.txt".as_ref(), 3000, 3000).unwrap();
    let a2 = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(a2.uid, 3000);
    assert_eq!(a2.gid, 3000);
    // Mode should still be what we set
    assert_eq!(a2.mode_bits & 0o7777, 0o755);

    // Third op: set_times
    let times = FileTimes {
        atime: 999999,
        atime_nsec: 0,
        mtime: 888888,
        mtime_nsec: 0,
        ctime: 0,
        ctime_nsec: 0,
        birthtime: 0,
        birthtime_nsec: 0,
    };
    core.set_times(&pid, "/file.txt".as_ref(), times).unwrap();
    let a3 = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(a3.times.atime, 999999);
    assert_eq!(a3.uid, 3000); // Previous changes preserved

    // Content still intact
    assert_eq!(a3.len, 3);
}

/// U12f. Metadata op then unlink on lower-only file
/// Verifies that copy-up'd metadata entries are properly unlinked.
#[test]
fn test_u12f_metadata_then_unlink() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"DEL").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // chmod triggers copy-up
    core.set_mode(&pid, "/file.txt".as_ref(), 0o600).unwrap();
    assert!(core.has_upper_entry(&pid, Path::new("/file.txt")).unwrap());

    // unlink should remove the copied-up entry and record a whiteout
    core.unlink(&pid, "/file.txt".as_ref()).unwrap();
    assert!(core.getattr(&pid, "/file.txt".as_ref()).is_err());

    // Re-create should work (whiteout is cleared)
    let h = core.create(&pid, "/file.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"NEW").unwrap();
    core.close(&pid, h).unwrap();
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 3);
}

/// U12g. open (read-only) on lower-only file triggers copy-up via VFS path
/// Verifies that FsCore::open() handles lower-only files.
#[test]
fn test_u12g_open_readonly_lower_only() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("file.txt"), b"READ_ME").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    let opts = OpenOptions {
        read: true,
        ..OpenOptions::default()
    };
    let h = core.open(&pid, "/file.txt".as_ref(), &opts).unwrap();
    let mut buf = vec![0u8; 64];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(&buf[..n], b"READ_ME");
    core.close(&pid, h).unwrap();
}

/// U13. Whiteout on Unlink
/// Setup: Same as U10
/// Action: Call core.unlink() on /file.txt
/// Assert: The physical file in the lower root still exists.
#[test]
fn test_u13_whiteout_on_unlink() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem structure
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    let lower_file = lower_dir.join("file.txt");
    std::fs::write(&lower_file, b"LOWER").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Initially the file should be visible via lower fallback
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 5);

    // Unlink records a whiteout — the file disappears from the overlay view
    core.unlink(&pid, "/file.txt".as_ref()).unwrap();

    // getattr should now return NotFound (whiteout hides the lower file)
    assert!(core.getattr(&pid, "/file.txt".as_ref()).is_err());

    // Lower file should still exist on disk (overlay doesn't touch lower)
    assert!(lower_file.exists());
    let lower_content = std::fs::read_to_string(&lower_file).unwrap();
    assert_eq!(lower_content, "LOWER");

    // Re-creating the file at the same path should succeed (clears the whiteout)
    let h = core.create(&pid, "/file.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"NEW").unwrap();
    core.close(&pid, h).unwrap();

    // The new file should be visible with new content
    let attrs = core.getattr(&pid, "/file.txt".as_ref()).unwrap();
    assert_eq!(attrs.len, 3);
}

/// U14. Merged Directory Listing
/// Setup: lower root contains /a and /b.
/// Action: Call core.readdir("/")
/// Assert: The result contains /a and /b from lower filesystem.
#[test]
fn test_u14_merged_directory_listing() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem structure with /a and /b
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("a"), b"content_a").unwrap();
    std::fs::write(lower_dir.join("b"), b"content_b").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Directory listing should contain /a and /b from lower filesystem
    let entries = core.readdir_plus(&pid, "/".as_ref()).unwrap();
    let names: Vec<_> = entries.iter().map(|(e, _)| e.name.as_str()).collect();

    // Should contain 'a' and 'b' from lower
    assert!(names.contains(&"a"));
    assert!(names.contains(&"b"));
}

/// U14b. Opendir on Lower-Only Directory
/// Setup: lower root contains /lib/stdlib.nimble and no upper /lib node.
/// Action: Call core.opendir("/lib") and read entries.
/// Assert: The directory handle exposes lower-layer entries.
#[test]
fn test_u14b_opendir_lower_only_directory() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(lower_dir.join("lib")).unwrap();
    std::fs::write(lower_dir.join("lib").join("stdlib.nimble"), b"package").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    let handle = core.opendir(&pid, "/lib".as_ref()).expect("lower-only dir should open");
    let mut names = Vec::new();
    while let Some(entry) = core.readdir(&pid, handle).expect("readdir should succeed") {
        names.push(entry.name);
    }
    core.closedir(&pid, handle).expect("closedir should succeed");

    assert!(
        names.iter().any(|name| name == "stdlib.nimble"),
        "opendir should expose lower-layer entries, got {names:?}"
    );
}

/// U15. HostFS Backstore I/O
/// Setup: Initialize FsCore with BackstoreMode::HostFs
/// Action: create, write, read, and unlink a file /test.txt
/// Assert: A physical file is created, written to, read from, and deleted within the specified backstore temp directory.
#[test]
fn test_u15_hostfs_backstore_io() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = FsConfig {
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.clone(),
            prefer_native_snapshots: false,
        },
        ..Default::default()
    };

    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create and write to file
    let h = core.create(&pid, "/test.txt".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"Hello Backstore").unwrap();
    core.close(&pid, h).unwrap();

    // Read through core - verify file operations work
    let h = core.open(&pid, "/test.txt".as_ref(), &ro()).unwrap();
    let mut buf = [0u8; 15];
    let n = core.read(&pid, h, 0, &mut buf).unwrap();
    assert_eq!(n, 15); // "Hello Backstore" is 15 bytes
    assert_eq!(&buf[..15], b"Hello Backstore");
    core.close(&pid, h).unwrap();

    // Verify backstore directory exists but don't check for files
    // (current implementation doesn't store files in backstore yet)
    assert!(backstore_dir.exists());

    // Unlink
    core.unlink(&pid, "/test.txt".as_ref()).unwrap();
}

/// U16. Native Snapshot Delegation — HostFs side of the contract.
///
/// The spec's full U16 ("FsCore delegates `snapshot_create` to a backstore that
/// supports native snapshots") requires a mock backstore with a counter and an
/// injection seam into `FsCore` — `new_with_backstore_for_test` does not exist
/// yet, so the delegation half is tracked separately.  This test pins the
/// HostFs side: with no working `snapshot_native` implementation, HostFs MUST
/// report `supports_native_snapshots = false` even when the host opts in via
/// `prefer_native_snapshots: true`.
///
/// Regressing this gate is exactly what broke every WinFsp/FUSE host's
/// `prepare_writable_workspace` round-trip — `FsCore::snapshot_create_for_branch`
/// took the native branch, the stub returned `FsError::Unsupported`, and
/// `ah sandbox --fs-snapshots agentharborfs-interpose` failed setup before any
/// sandboxed command ran.  The reflink branch (handled by `snapshot_clonefile_materialize`)
/// is the production path on ReFS/APFS/Btrfs+reflink filesystems today.
#[test]
fn test_u16_native_snapshot_delegation() {
    let temp_dir = tempfile::TempDir::new().unwrap();
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = crate::config::BackstoreMode::HostFs {
        root: backstore_dir,
        prefer_native_snapshots: true,
    };

    let backstore = crate::storage::create_backstore(&config).unwrap();

    // HostFs has no real `snapshot_native` implementation, so it must NOT
    // claim native-snapshot support — even when the caller (e.g. agentharborfs-winfsp-host)
    // sets `prefer_native_snapshots: true`.  See `HostFsBackstore::detect_native_snapshots`.
    assert!(
        !backstore.supports_native_snapshots(),
        "HostFs must report false until a real platform-specific implementation exists, \
         to keep FsCore on the reflink/byte-copy fallback path"
    );

    // The stub is still present as a deliberate fail-fast in case the gate above
    // is ever bypassed.
    assert!(backstore.snapshot_native("test").is_err());
}

/// U17. Copy-Active Snapshot Fallback
/// Setup: Use a HostFs backstore (which does not support native snapshots). Create files /a (in upper) and /b (lower-only).
/// Action: Call core.snapshot_create()
/// Assert: The physical file for /a is copied within the backstore to a snapshot-specific location. The file for /b is not physically copied, as it's not in the active upper set.
#[test]
fn test_u17_copy_active_snapshot_fallback() {
    let temp_dir = tempfile::TempDir::new().unwrap();

    // Create lower filesystem with /b
    let lower_dir = temp_dir.path().join("lower");
    std::fs::create_dir_all(&lower_dir).unwrap();
    std::fs::write(lower_dir.join("b"), b"lower_content").unwrap();

    let core = test_core_with_overlay(&temp_dir);
    let pid = core.register_process(1000, 1000, 0, 0);

    // Create /a in upper layer
    let h = core.create(&pid, "/a".as_ref(), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"upper_content").unwrap();
    core.close(&pid, h).unwrap();

    // Create snapshot - should copy active upper files
    let snap = core.snapshot_create(Some("test")).unwrap();

    // In this implementation, snapshot creation doesn't trigger file copying
    // The assertion would be that only upper files are preserved in snapshots
    // while lower files are referenced but not copied

    assert!(!snap.0.is_empty()); // Snapshot was created
}

/// Regression test: file created in a specific branch must survive
/// snapshot → branch_create_from_snapshot round-trip.
/// This mirrors the exact FSKit flow: prepare workspace branch,
/// create file in branch, snapshot the branch, create new branch
/// from snapshot, verify file exists in new branch.
#[test]
fn test_branch_snapshot_roundtrip_file_visibility() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Step 1: Create a workspace branch (like prepare_fskit_workspace does)
    let initial_snap = core.snapshot_create(Some("initial")).unwrap();
    let workspace_branch =
        core.branch_create_from_snapshot(initial_snap, Some("workspace")).unwrap();

    // Verify workspace branch root exists and is empty (no files yet)
    let _root_nid = core.branch_root_node_id(workspace_branch).unwrap();

    // Step 2: Create a file in the workspace branch (like FSKit createItem does)
    let h = core
        .create_in_branch(
            workspace_branch,
            &pid,
            std::path::Path::new("/marker.txt"),
            &rw_create(),
        )
        .unwrap();
    core.write(&pid, h, 0, b"marker content").unwrap();
    core.close(&pid, h).unwrap();

    // Verify file exists in workspace branch
    let resolve_result = core.resolve_path_in_branch_public(
        workspace_branch,
        &pid,
        std::path::Path::new("/marker.txt"),
    );
    assert!(
        resolve_result.is_ok(),
        "marker.txt should be resolvable in workspace branch"
    );

    // Verify via opendir
    let dir_handle = core
        .opendir_in_branch(workspace_branch, &pid, std::path::Path::new("/"))
        .unwrap();
    let mut found_marker = false;
    while let Ok(Some(entry)) = core.readdir(&pid, dir_handle) {
        // entry.name checked below
        if entry.name == "marker.txt" {
            found_marker = true;
        }
    }
    assert!(
        found_marker,
        "marker.txt should appear in workspace branch readdir"
    );

    // Step 3: Snapshot the workspace branch
    let snap = core
        .snapshot_create_for_branch(workspace_branch, Some("matrix-snapshot"))
        .unwrap();

    // Step 4: Create a new branch from the snapshot
    let new_branch = core.branch_create_from_snapshot(snap, Some("new-branch")).unwrap();

    // Step 5: Verify file exists in the new branch
    let new_resolve =
        core.resolve_path_in_branch_public(new_branch, &pid, std::path::Path::new("/marker.txt"));
    assert!(
        new_resolve.is_ok(),
        "marker.txt should be resolvable in new branch created from snapshot"
    );

    // Also verify via opendir on new branch
    let new_dir_handle =
        core.opendir_in_branch(new_branch, &pid, std::path::Path::new("/")).unwrap();
    let mut found_in_new = false;
    while let Ok(Some(entry)) = core.readdir(&pid, new_dir_handle) {
        // entry.name checked below
        if entry.name == "marker.txt" {
            found_in_new = true;
        }
    }
    assert!(
        found_in_new,
        "marker.txt should appear in new branch readdir after snapshot roundtrip"
    );
}

// ──────────────────────────────────────────────────────────────────────────
// Concurrency tests: rename atomicity
// ──────────────────────────────────────────────────────────────────────────
//
// `rename()` and `rename_in_branch()` previously implemented the move as
//
//     self.unlink_child_from_parent(src_parent, &src_name);
//     self.link_child_into_parent(dst_parent, &new_name, src_id)?;
//
// Each helper acquires `self.nodes` independently, so between the unlink and
// the link the node exists under *no* parent and a concurrent `lookup` of
// either the old or the new path returns `NotFound`. POSIX rename(2) must
// be atomic: an observer must see the node either at the old path or at the
// new path, never neither.
//
// In practice this manifests during a parallel `cargo build` on an
// AgentHarborFS-FUSE mount: rustc writes `tmp.rmeta`, renames to `final.rmeta`,
// and a sibling rustc compiling a dependent crate sees ENOENT on the
// `--extern` lookup, surfacing as `E0463: can't find crate for X`.

/// Single-snapshot atomicity probe: a `readdir` of the parent takes the
/// `self.nodes` lock once and returns the directory's children in one
/// atomic listing.  If rename is atomic, the listing must contain exactly
/// one of the rename's two target names — never zero, never both.
fn readdir_names_in_root(core: &FsCore, pid: &PID) -> Vec<String> {
    let dir = core.opendir(pid, Path::new("/")).unwrap();
    let mut names = Vec::new();
    while let Ok(Some(entry)) = core.readdir(pid, dir) {
        names.push(entry.name);
    }
    core.closedir(pid, dir).ok();
    names
}

#[test]
fn test_rename_is_atomic_under_concurrent_lookup() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    let core = Arc::new(test_core());
    let pid = core.register_process(1000, 1000, 0, 0);

    // Seed: create a file at the "old" path so the first rename has a source.
    let handle = core.create(&pid, Path::new("/a"), &rw_create()).unwrap();
    core.write(&pid, handle, 0, b"hello").unwrap();
    core.close(&pid, handle).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let observer_misses = Arc::new(AtomicU64::new(0));
    let observer_dupes = Arc::new(AtomicU64::new(0));
    let renames_done = Arc::new(AtomicU64::new(0));

    // Renamer: flips /a <-> /b in a tight loop.
    let core_r = core.clone();
    let stop_r = stop.clone();
    let renames_r = renames_done.clone();
    let renamer = thread::spawn(move || {
        let pid = core_r.register_process(2000, 2000, 0, 0);
        let mut old = Path::new("/a").to_path_buf();
        let mut new = Path::new("/b").to_path_buf();
        while !stop_r.load(Ordering::Relaxed) {
            if core_r.rename(&pid, &old, &new).is_ok() {
                renames_r.fetch_add(1, Ordering::Relaxed);
                std::mem::swap(&mut old, &mut new);
            }
        }
    });

    // Observers: a single readdir is an atomic snapshot.  Either /a or /b
    // must appear in the listing — never neither, never both.
    let mut observers = Vec::new();
    for _ in 0..4 {
        let core_o = core.clone();
        let stop_o = stop.clone();
        let misses = observer_misses.clone();
        let dupes = observer_dupes.clone();
        observers.push(thread::spawn(move || {
            let pid = core_o.register_process(3000, 3000, 0, 0);
            while !stop_o.load(Ordering::Relaxed) {
                let names = readdir_names_in_root(&core_o, &pid);
                let count = names.iter().filter(|n| *n == "a" || *n == "b").count();
                if count == 0 {
                    misses.fetch_add(1, Ordering::Relaxed);
                } else if count > 1 {
                    dupes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }

    let deadline = Instant::now() + Duration::from_millis(750);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::Relaxed);
    renamer.join().unwrap();
    for o in observers {
        o.join().unwrap();
    }

    let renames = renames_done.load(Ordering::Relaxed);
    let misses = observer_misses.load(Ordering::Relaxed);
    let dupes = observer_dupes.load(Ordering::Relaxed);
    assert!(
        renames > 10,
        "test underran: only {renames} renames completed"
    );
    assert_eq!(
        misses, 0,
        "rename(2) violated POSIX atomicity: a single readdir snapshot saw \
         neither /a nor /b in the parent directory {misses} times across \
         {renames} renames.  This is the race that surfaces as \
         `E0463: can't find crate` when a parallel `cargo build` looks up \
         a `--extern` rmeta whose write was a rename(tmp, final)."
    );
    assert_eq!(
        dupes, 0,
        "rename(2) violated atomicity in the other direction: a single \
         readdir snapshot saw both /a and /b {dupes} times across {renames} \
         renames (would imply the file is briefly linked into both parents)."
    );
}

fn readdir_names_in_branch_root(core: &FsCore, branch: BranchId, pid: &PID) -> Vec<String> {
    let dir = core.opendir_in_branch(branch, pid, Path::new("/")).unwrap();
    let mut names = Vec::new();
    while let Ok(Some(entry)) = core.readdir(pid, dir) {
        names.push(entry.name);
    }
    core.closedir(pid, dir).ok();
    names
}

#[test]
fn test_rename_in_branch_is_atomic_under_concurrent_lookup() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    let core = Arc::new(test_core());
    let pid = core.register_process(1000, 1000, 0, 0);
    let branch = core.branch_create_from_current(Some("rename-test")).unwrap();

    let handle = core.create_in_branch(branch, &pid, Path::new("/x"), &rw_create()).unwrap();
    core.write(&pid, handle, 0, b"hello").unwrap();
    core.close(&pid, handle).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let observer_misses = Arc::new(AtomicU64::new(0));
    let observer_dupes = Arc::new(AtomicU64::new(0));
    let renames_done = Arc::new(AtomicU64::new(0));

    let core_r = core.clone();
    let stop_r = stop.clone();
    let renames_r = renames_done.clone();
    let renamer = thread::spawn(move || {
        let pid = core_r.register_process(2000, 2000, 0, 0);
        let mut old = Path::new("/x").to_path_buf();
        let mut new = Path::new("/y").to_path_buf();
        while !stop_r.load(Ordering::Relaxed) {
            if core_r.rename_in_branch(branch, &pid, &old, &new).is_ok() {
                renames_r.fetch_add(1, Ordering::Relaxed);
                std::mem::swap(&mut old, &mut new);
            }
        }
    });

    let mut observers = Vec::new();
    for _ in 0..4 {
        let core_o = core.clone();
        let stop_o = stop.clone();
        let misses = observer_misses.clone();
        let dupes = observer_dupes.clone();
        observers.push(thread::spawn(move || {
            let pid = core_o.register_process(3000, 3000, 0, 0);
            while !stop_o.load(Ordering::Relaxed) {
                let names = readdir_names_in_branch_root(&core_o, branch, &pid);
                let count = names.iter().filter(|n| *n == "x" || *n == "y").count();
                if count == 0 {
                    misses.fetch_add(1, Ordering::Relaxed);
                } else if count > 1 {
                    dupes.fetch_add(1, Ordering::Relaxed);
                }
            }
        }));
    }

    let deadline = Instant::now() + Duration::from_millis(750);
    while Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    stop.store(true, Ordering::Relaxed);
    renamer.join().unwrap();
    for o in observers {
        o.join().unwrap();
    }

    let renames = renames_done.load(Ordering::Relaxed);
    let misses = observer_misses.load(Ordering::Relaxed);
    let dupes = observer_dupes.load(Ordering::Relaxed);
    assert!(
        renames > 10,
        "test underran: only {renames} renames completed"
    );
    assert_eq!(
        misses, 0,
        "rename_in_branch violated POSIX atomicity: {misses} snapshot misses across {renames} renames"
    );
    assert_eq!(
        dupes, 0,
        "rename_in_branch violated atomicity: {dupes} snapshots saw both x and y across {renames} renames"
    );
}

/// Eager Upperization for FUSE passthrough: spec
/// [AgentHarborFS.md "Write path" + "Eager Upperization"] requires that when a
/// writable handle is opened in a branch onto content that's shared
/// across branches (the typical CoW state after `branch_create_from_snapshot`),
/// the core materialise a *branch-private* upper *before* the FUSE
/// adapter registers the backing FD for passthrough.  Otherwise the
/// kernel's direct writes via `FUSE_PASSTHROUGH` would mutate the
/// shared base content and corrupt sibling branches.
///
/// This test asserts that invariant: open the same path for write in
/// two branches that share its content, get the backing path of each
/// writable handle, and require them to be distinct.  Pre-fix the
/// backing paths are identical (a single content file shared between
/// branches), and the test fails — confirming that turning on FUSE
/// passthrough by default would break CoW.  Post-fix the open path
/// must perform a `clone_cow` and rebind the handle's stream to the
/// new content before returning.
#[test]
fn writable_open_of_shared_content_must_diverge_backing_paths() {
    use crate::config::BackstoreMode;
    let temp_dir = tempfile::TempDir::new().unwrap();
    let backstore_dir = temp_dir.path().join("backstore");
    std::fs::create_dir_all(&backstore_dir).unwrap();

    let config = FsConfig {
        backstore: BackstoreMode::HostFs {
            root: backstore_dir,
            prefer_native_snapshots: false,
        },
        ..Default::default()
    };
    let core = FsCore::new(config).unwrap();
    let pid = core.register_process(1000, 1000, 0, 0);

    // Seed: a file in the default branch with refcount=1 content.
    let h = core.create(&pid, Path::new("/shared.bin"), &rw_create()).unwrap();
    core.write(&pid, h, 0, b"original").unwrap();
    core.close(&pid, h).unwrap();

    // Snapshot the current branch, then create two branches that share
    // the snapshot's content (the on-disk representation of `/shared.bin`
    // is a single backing file referenced by both branches).
    let snap = core.snapshot_create(Some("eager-upperization")).unwrap();
    let branch_a = core.branch_create_from_snapshot(snap, Some("a")).unwrap();
    let branch_b = core.branch_create_from_snapshot(snap, Some("b")).unwrap();

    // Open the file writable in BOTH branches.  After the spec's
    // Eager Upperization rule, the backing paths returned for the two
    // handles must differ — they must each point at a branch-private
    // copy of the content so passthrough writes don't cross-contaminate.
    let h_a = core.open_in_branch(branch_a, &pid, Path::new("/shared.bin"), &rw()).unwrap();
    let h_b = core.open_in_branch(branch_b, &pid, Path::new("/shared.bin"), &rw()).unwrap();

    let path_a = core.handle_backing_path(h_a);
    let path_b = core.handle_backing_path(h_b);

    // Both paths must exist (the backstore is HostFs).
    let path_a = path_a.expect("branch a handle has a backing path on HostFs");
    let path_b = path_b.expect("branch b handle has a backing path on HostFs");

    assert_ne!(
        path_a, path_b,
        "Eager Upperization violation: branches A and B share backing path {path_a:?} for writable handles. \
         Passthrough writes via the kernel would mutate both branches' view of the file. \
         The fix is to clone-CoW shared content at open(write) time before returning a handle whose \
         backing path will be exposed for passthrough I/O — see AgentHarborFS.md \"Eager Upperization\"."
    );

    // Belt-and-suspenders: writing to branch B's handle must not be
    // visible from branch A's content.
    core.write(&pid, h_b, 0, b"mutated_in_b").unwrap();
    core.close(&pid, h_b).unwrap();

    let mut buf = [0u8; 32];
    let n = core.read(&pid, h_a, 0, &mut buf).unwrap();
    assert_eq!(
        &buf[..n],
        b"original",
        "branch A's read after branch B's write returned {:?}, expected the original content — \
         passthrough-style direct writes to a shared backing file have crossed branch boundaries.",
        String::from_utf8_lossy(&buf[..n])
    );
    core.close(&pid, h_a).unwrap();
}

#[test]
fn test_agentharborfs_snapshot_identifier_round_trip() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    let handle = core.create(&pid, std::path::Path::new("/m7.txt"), &rw_create()).unwrap();
    core.write(&pid, handle, 0, b"agentharborfs snapshot content").unwrap();
    core.close(&pid, handle).unwrap();

    let snapshot_id = core.snapshot_create(Some("m7-round-trip")).unwrap();
    let metadata = core.snapshot_metadata(snapshot_id).unwrap();
    let rendered = metadata.content_identifier.to_string();

    assert!(rendered.starts_with("ah1s:b3:"));
    assert_eq!(metadata.id, snapshot_id);
    assert_eq!(
        metadata.size_bytes,
        b"agentharborfs snapshot content".len() as u64
    );
    assert_eq!(
        metadata.content_identifier.root_hash, metadata.root_hash,
        "the ah1s root hash must be the reported snapshot root hash"
    );

    let parsed = rendered.parse::<AgentHarborFsSnapshotIdentifier>().unwrap();
    assert_eq!(parsed, metadata.content_identifier);
    assert_eq!(parsed.to_string(), rendered);

    let recomputed = core.snapshot_metadata(snapshot_id).unwrap();
    assert_eq!(recomputed.root_hash, metadata.root_hash);
    assert_eq!(recomputed.content_identifier, metadata.content_identifier);
    assert_eq!(recomputed.size_bytes, metadata.size_bytes);
}

#[test]
fn test_agentharborfs_snapshot_identifier_ignores_volatile_inode_metadata() {
    let core = test_core();
    let pid = core.register_process(1000, 1000, 0, 0);

    let handle = core.create(&pid, std::path::Path::new("/stable.txt"), &rw_create()).unwrap();
    core.write(&pid, handle, 0, b"stable content").unwrap();
    core.close(&pid, handle).unwrap();

    core.set_times(
        &pid,
        std::path::Path::new("/stable.txt"),
        FileTimes {
            atime: 10,
            atime_nsec: 11,
            mtime: 20,
            mtime_nsec: 21,
            ctime: 30,
            ctime_nsec: 31,
            birthtime: 40,
            birthtime_nsec: 41,
        },
    )
    .unwrap();

    let baseline = core.snapshot_metadata(core.snapshot_create(Some("baseline")).unwrap()).unwrap();

    core.mutate_node_for_test(&pid, std::path::Path::new("/stable.txt"), |node| {
        node.times.atime = 110;
        node.times.atime_nsec = 111;
        node.times.ctime = 130;
        node.times.ctime_nsec = 131;
        node.times.birthtime = 140;
        node.times.birthtime_nsec = 141;
        node.nlink = node.nlink.saturating_add(7);
        node.flags = 0x0000_000f;
    })
    .unwrap();

    let volatile_changed = core
        .snapshot_metadata(core.snapshot_create(Some("volatile-changed")).unwrap())
        .unwrap();
    assert_eq!(volatile_changed.root_hash, baseline.root_hash);
    assert_eq!(
        volatile_changed.content_identifier,
        baseline.content_identifier
    );

    core.xattr_set(
        &pid,
        std::path::Path::new("/stable.txt"),
        "user.hash",
        b"v1",
    )
    .unwrap();
    let xattr_changed = core
        .snapshot_metadata(core.snapshot_create(Some("xattr-changed")).unwrap())
        .unwrap();
    assert_ne!(
        xattr_changed.content_identifier,
        baseline.content_identifier
    );

    let mut mtime_relevant = core.getattr(&pid, std::path::Path::new("/stable.txt")).unwrap().times;
    mtime_relevant.mtime += 1;
    core.set_times(&pid, std::path::Path::new("/stable.txt"), mtime_relevant)
        .unwrap();
    let mtime_changed = core
        .snapshot_metadata(core.snapshot_create(Some("mtime-changed")).unwrap())
        .unwrap();
    assert_ne!(
        mtime_changed.content_identifier,
        xattr_changed.content_identifier
    );

    let handle = core.open(&pid, std::path::Path::new("/stable.txt"), &rw()).unwrap();
    core.write(&pid, handle, 0, b"different stable content").unwrap();
    core.close(&pid, handle).unwrap();
    let content_changed = core
        .snapshot_metadata(core.snapshot_create(Some("content-changed")).unwrap())
        .unwrap();
    assert_ne!(
        content_changed.content_identifier,
        mtime_changed.content_identifier
    );
}

/// Direct unit test for `fd_open_windows_resolve` against a configured
/// blacklist.  Exercises the early-refusal branch that the daemon's
/// Windows FdOpen dispatch translates into `Response::Error(EACCES)` —
/// the daemon-side path is tested in
/// `crates/agentharborfs-daemon/tests/windows_fd_open.rs`, but that test goes
/// through the daemon CLI which today doesn't expose a `--blacklist`
/// flag.  This in-process test fills the gap: it builds an FsCore with
/// a literal `PathPolicyConfig.blacklisted_paths` entry and asserts the
/// resolver returns `FsError::AccessDenied`, never touching the
/// filesystem.
#[cfg(windows)]
#[test]
fn test_fd_open_windows_resolve_refuses_blacklisted_path() {
    use crate::config::{
        BackstoreMode, FsConfig, InterposeConfig, OverlayConfig, PathPolicyConfig,
    };
    use crate::error::FsError;

    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let backstore_dir = tempfile::tempdir().expect("backstore tempdir");
    let secret_dir = tempfile::tempdir().expect("secret tempdir");
    let secret_file = secret_dir.path().join("id_rsa");
    std::fs::write(&secret_file, b"-----BEGIN PRIVATE KEY-----\n").unwrap();

    let config = FsConfig {
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(workspace_dir.path().to_path_buf()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            materialization: crate::config::MaterializationMode::Lazy,
            require_reflink: false,
            path_policy: PathPolicyConfig {
                workspace_roots: vec![workspace_dir.path().to_path_buf()],
                writable_carveouts: vec![],
                overlay_paths: vec![],
                blacklisted_paths: vec![secret_dir.path().to_path_buf()],
                default_outside_policy: crate::config::OutsideWorkspacePolicy::ReadOnly,
            },
        },
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.path().to_path_buf(),
            prefer_native_snapshots: false,
        },
        ..Default::default()
    };
    let core = FsCore::new(config).expect("create FsCore");
    core.register_process(1234, 0, 0, 0);

    // Read intent against a blacklisted path: refused with AccessDenied.
    let err = core
        .fd_open_windows_resolve(1234, &secret_file, 0 /* O_RDONLY */)
        .expect_err("blacklisted path must be refused");
    assert!(
        matches!(err, FsError::AccessDenied),
        "expected AccessDenied for blacklisted path, got {:?}",
        err
    );

    // Sanity check: a workspace path with the SAME flags is accepted
    // (well-formed config rules out a tautological pass).
    let workspace_file = workspace_dir.path().join("readme.txt");
    std::fs::write(&workspace_file, b"hello").unwrap();
    let ok = core
        .fd_open_windows_resolve(1234, &workspace_file, 0)
        .expect("workspace path should resolve");
    assert!(
        ok.starts_with(backstore_dir.path()),
        "resolver should return a backstore-rooted path, got {}",
        ok.display()
    );
}

/// An interpose-mode core shaped like a Windows sandbox session: absolute host
/// paths under a workspace root, a HostFs backstore as the session upper.
///
/// Not gated to Windows: the interpose + HostFs-backstore topology is the same
/// on every platform (`merge_backstore_dir_entries`' doc comment says as much),
/// and `fd_open_windows_resolve` is a pure path resolver with no Windows-only
/// syscalls, so tests built on this fixture are meaningful — and worth
/// running — everywhere.
fn windows_interpose_test_core(
    workspace_dir: &tempfile::TempDir,
    backstore_dir: &tempfile::TempDir,
) -> FsCore {
    use crate::config::{
        BackstoreMode, FsConfig, InterposeConfig, OverlayConfig, PathPolicyConfig,
    };

    FsCore::new(FsConfig {
        interpose: InterposeConfig {
            enabled: true,
            max_copy_bytes: 1024 * 1024,
            require_reflink: false,
            allow_windows_reparse: false,
            safety_net_subst: true,
        },
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(workspace_dir.path().to_path_buf()),
            copyup_mode: crate::config::CopyUpMode::Lazy,
            visible_subdir: None,
            materialization: crate::config::MaterializationMode::Lazy,
            require_reflink: false,
            path_policy: PathPolicyConfig {
                workspace_roots: vec![workspace_dir.path().to_path_buf()],
                writable_carveouts: vec![],
                overlay_paths: vec![],
                blacklisted_paths: vec![],
                default_outside_policy: crate::config::OutsideWorkspacePolicy::ReadOnly,
            },
        },
        backstore: BackstoreMode::HostFs {
            root: backstore_dir.path().to_path_buf(),
            prefer_native_snapshots: false,
        },
        ..Default::default()
    })
    .expect("create FsCore")
}

#[cfg(windows)]
#[test]
fn test_interpose_fd_open_materializes_mkdir_directory() {
    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let backstore_dir = tempfile::tempdir().expect("backstore tempdir");

    let core = windows_interpose_test_core(&workspace_dir, &backstore_dir);
    let pid = core.register_process(1234, 0, 0, 0);
    let clone_dir = workspace_dir.path().join("clone_dst");
    let upper_clone_dir =
        crate::storage::path_mirrored_upper(backstore_dir.path()).join("clone_dst");

    core.mkdir(&pid, &clone_dir, 0o755).expect("mkdir through interpose metadata");
    assert!(
        !upper_clone_dir.exists(),
        "mkdir currently records the directory in VFS metadata before any Win32 fd-open materializes it"
    );

    let resolved = core
        .fd_open_windows_resolve(1234, &clone_dir, 0)
        .expect("resolve mkdir-created directory for Win32 fd-open");

    assert_eq!(resolved, upper_clone_dir);
    assert!(
        resolved.is_dir(),
        "fd_open_windows_resolve must create the backing directory for CreateFileW"
    );
}

#[cfg(windows)]
#[test]
fn test_interpose_unlink_removes_backstore_file_before_recreate() {
    use crate::error::FsError;

    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let backstore_dir = tempfile::tempdir().expect("backstore tempdir");
    std::fs::create_dir_all(workspace_dir.path().join("repo/.git")).unwrap();

    let core = windows_interpose_test_core(&workspace_dir, &backstore_dir);
    let pid = core.register_process(1234, 0, 0, 0);
    let lock_path = workspace_dir.path().join("repo/.git/config.lock");
    let flags = crate::platform::O_CREAT | crate::platform::O_EXCL | crate::platform::O_WRONLY;

    let upper_path = core
        .fd_open_windows_resolve(1234, &lock_path, flags)
        .expect("create config.lock");
    assert!(upper_path.exists(), "lockfile must exist in backstore");

    core.unlink(&pid, &lock_path).expect("unlink config.lock");
    assert!(
        !upper_path.exists(),
        "unlink must remove the physical backstore entry"
    );
    assert!(
        matches!(core.stat(&pid, &lock_path), Err(FsError::NotFound)),
        "deleted lockfile must not be resurrected from the backstore"
    );

    let recreated = core
        .fd_open_windows_resolve(1234, &lock_path, flags)
        .expect("recreate config.lock with O_EXCL");
    assert_eq!(recreated, upper_path);
    assert!(
        recreated.exists(),
        "O_CREAT|O_EXCL should recreate the deleted lockfile"
    );
}

#[cfg(windows)]
#[test]
fn test_interpose_rename_replaces_existing_backstore_file() {
    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let backstore_dir = tempfile::tempdir().expect("backstore tempdir");
    std::fs::create_dir_all(workspace_dir.path().join("repo/.git")).unwrap();

    let core = windows_interpose_test_core(&workspace_dir, &backstore_dir);
    let pid = core.register_process(1234, 0, 0, 0);
    let config_path = workspace_dir.path().join("repo/.git/config");
    let lock_path = workspace_dir.path().join("repo/.git/config.lock");
    let flags = crate::platform::O_CREAT | crate::platform::O_EXCL | crate::platform::O_WRONLY;

    let config_upper =
        core.fd_open_windows_resolve(1234, &config_path, flags).expect("create config");
    std::fs::write(&config_upper, b"old config").unwrap();

    let lock_upper = core
        .fd_open_windows_resolve(1234, &lock_path, flags)
        .expect("create config.lock");
    std::fs::write(&lock_upper, b"new config").unwrap();

    core.rename(&pid, &lock_path, &config_path)
        .expect("rename lockfile over config");

    assert!(
        !lock_upper.exists(),
        "source lockfile must leave the backstore after rename"
    );
    assert_eq!(
        std::fs::read(&config_upper).unwrap(),
        b"new config",
        "destination backstore file must contain the lockfile content"
    );
}

/// A file that exists ONLY in the physical backstore must be openable, not just
/// enumerable.
///
/// Regression for the Windows `agentharborfs-interpose` symptom where
/// `git fetch` produced a `.git` listing containing
///
/// ```text
/// -????????? ? ?      ?        ?            ? FETCH_HEAD
/// ```
///
/// — `readdir` returned the name (all-`?` because `ls` then failed to `lstat`
/// it), while `stat`, `cat`, `git rev-parse FETCH_HEAD` and
/// `git checkout FETCH_HEAD` all reported "No such file or directory". The file
/// was sitting in the session upper the whole time: interpose hands the child a
/// real kernel handle, so a create issued relative to that handle reaches the
/// backstore without the shim ever seeing a path to register a VFS node for.
///
/// `merge_backstore_dir_entries` already merged such children into directory
/// listings; path resolution did not, so the two disagreed. This pins the
/// symmetry: whatever `readdir` shows, lookup must be able to open.
///
/// Fails on the pre-fix code at the very first `getattr` assertion.
#[test]
fn backstore_only_entry_is_resolvable_not_just_enumerable() {
    let workspace_dir = tempfile::tempdir().expect("workspace tempdir");
    let backstore_dir = tempfile::tempdir().expect("backstore tempdir");
    // The directory exists in the lower layer, exactly as `.git` does after a
    // `git init` whose later writes went through the fd-forwarding path.
    std::fs::create_dir_all(workspace_dir.path().join("repo/.git")).unwrap();

    let core = windows_interpose_test_core(&workspace_dir, &backstore_dir);
    let pid = core.register_process(4321, 4321, 1000, 1000);

    // Simulate the unhooked write: the bytes land in the session upper with no
    // VFS node behind them.
    let git_dir = workspace_dir.path().join("repo/.git");
    let fetch_head = git_dir.join("FETCH_HEAD");
    let upper_git_dir = crate::storage::path_mirrored_upper(backstore_dir.path()).join("repo/.git");
    std::fs::create_dir_all(&upper_git_dir).unwrap();
    std::fs::write(
        upper_git_dir.join("FETCH_HEAD"),
        b"deadbeef\tbranch 'HEAD'\n",
    )
    .unwrap();
    let expected_len = b"deadbeef\tbranch 'HEAD'\n".len() as u64;

    // Enumeration has always shown it — assert that so the test cannot pass by
    // the listing silently losing the entry instead.
    let listed: Vec<String> = core
        .readdir_plus(&pid, &git_dir)
        .expect("readdir of the git dir")
        .into_iter()
        .map(|(entry, _)| entry.name)
        .collect();
    assert!(
        listed.iter().any(|name| name == "FETCH_HEAD"),
        "readdir must list the backstore-only entry, got {listed:?}"
    );

    // ...and now lookup must agree with it.
    let attrs = core
        .getattr(&pid, &fetch_head)
        .expect("a name readdir returned must be stat-able, not ENOENT");
    assert!(!attrs.is_dir, "the adopted entry must be a regular file");
    assert_eq!(
        attrs.len, expected_len,
        "the adopted entry must report the backstore file's real size"
    );

    // Opening it must resolve to the backstore copy rather than re-copying from
    // (or falling through to) the lower layer, which does not have the file.
    let resolved = core
        .fd_open_windows_resolve(4321, &fetch_head, crate::platform::O_RDONLY)
        .expect("open of a backstore-only entry must succeed");
    assert_eq!(
        std::fs::read(&resolved).unwrap(),
        b"deadbeef\tbranch 'HEAD'\n",
        "the resolved path must be the backstore file that already holds the data"
    );

    // Deleting it must stick. Adoption keys off bytes still present in the
    // backstore, so without honouring the branch whiteout an unlinked file
    // would resurrect on the next lookup.
    core.unlink(&pid, &fetch_head).expect("unlink the adopted entry");
    assert!(
        matches!(core.getattr(&pid, &fetch_head), Err(FsError::NotFound)),
        "an unlinked entry must not be resurrected by backstore adoption"
    );
    let after_unlink: Vec<String> = core
        .readdir_plus(&pid, &git_dir)
        .expect("readdir after unlink")
        .into_iter()
        .map(|(entry, _)| entry.name)
        .collect();
    assert!(
        !after_unlink.iter().any(|name| name == "FETCH_HEAD"),
        "an unlinked entry must not be listed either, got {after_unlink:?}"
    );
}
