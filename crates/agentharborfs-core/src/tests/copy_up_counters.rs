// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `copy_up_stats`: every overlay copy-up is counted on the path it took,
//! the reflink fast path or the byte-copy slow path, so a benchmark can tell
//! which one is firing.

use super::*;
use crate::config::{BackstoreMode, CopyUpMode, OverlayConfig};
use std::path::Path;

/// An overlay core over `lower` whose backstore is in memory, which can
/// never clone (`StorageBackend::allocate_from_reflink` is `Unsupported`), so
/// every copy-up it makes is a byte copy, on every platform.
fn overlay_core_in_memory(lower: &Path) -> FsCore {
    let mut config = FsConfig {
        backstore: BackstoreMode::InMemory,
        overlay: OverlayConfig {
            enabled: true,
            lower_root: Some(lower.to_path_buf()),
            copyup_mode: CopyUpMode::Lazy,
            ..Default::default()
        },
        ..FsConfig::default()
    };
    config.security.enforce_posix_permissions = false;
    FsCore::new(config).expect("overlay core with an in-memory backstore")
}

/// A copy-up that cannot clone is counted as a byte copy.
///
/// The counters are process-wide and other tests copy up concurrently, so
/// the test asserts growth, not an exact count. Nothing resets them on a
/// non-Windows build; the Windows ladder tests do
/// (`tests/windows_reflink_copy_up.rs`), which would race a before/after
/// reading there.
///
/// Kills `copy_up_stats.rs: replace byte_copy_count -> u64 with 0` and
/// `copy_up_stats.rs: replace byte_copy_count -> u64 with 1`.
#[cfg(not(windows))]
#[test]
fn a_copy_up_the_backstore_cannot_clone_is_counted_as_a_byte_copy() {
    let tmp = tempfile::tempdir().expect("temp dir");
    let lower = tmp.path().join("lower");
    std::fs::create_dir(&lower).expect("mkdir lower");
    std::fs::write(lower.join("file.txt"), b"LOWER").expect("write lower file");

    let core = overlay_core_in_memory(&lower);
    let pid = core.register_process(1000, 1000, 0, 0);

    let before = crate::copy_up_stats::byte_copy_count();
    let h = core
        .open(&pid, Path::new("/file.txt"), &rw())
        .expect("open the lower file for writing");
    core.write(&pid, h, 0, b"UPPER").expect("write the copy");
    core.close(&pid, h).expect("close");
    assert!(
        core.has_upper_entry(&pid, Path::new("/file.txt")).expect("has_upper_entry"),
        "the write copied the file up"
    );
    let after = crate::copy_up_stats::byte_copy_count();

    assert!(
        after > before,
        "a byte-copy copy-up must be counted (before={before}, after={after})"
    );
}
