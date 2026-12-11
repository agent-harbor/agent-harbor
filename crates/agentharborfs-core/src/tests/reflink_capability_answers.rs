// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The answers `crate::reflink` gives about cloning (the reflink fast path
//! of `specs/AgentHarborFS/AgentHarborFS-Core.md` § "Materialization
//! Modes"):
//!
//! * once a directory's capability is known, `supports_reflink_cached`
//!   answers it, and `volume_supports_block_clone` answers it for a path
//!   below the directory that does not exist yet ("the nearest **existing**
//!   ancestor directory of `path`", on Linux and macOS);
//! * a probed answer agrees with what an actual clone in the directory
//!   does, whichever filesystem the temp directory is on.
//!
//! The capability caches are process-wide; every test keys them by its own
//! fresh temporary directories.

use crate::reflink::{
    set_capability_for_tests, supports_reflink_cached, try_reflink, volume_supports_block_clone,
};

/// The kill-switch makes every capability query answer "no" by design
/// (`AGENTHARBORFS_DISABLE_REFLINK`), which is not what these tests pin.
fn reflink_switched_off() -> bool {
    std::env::var_os("AGENTHARBORFS_DISABLE_REFLINK").is_some()
}

/// A directory whose capability is known ("can clone", pinned the way
/// tests express a backstore's capability, so that the answer differs from
/// what a temp directory without reflink would probe to) is answered from
/// that knowledge, for the directory and for a not-yet-created path below
/// it.
///
/// Another test may clear the whole cache between the pin and a query
/// (`reflink::clear_cache_for_tests`); a clear spoils at most the attempt
/// it lands in, each attempt uses a fresh directory, and one undisturbed
/// attempt is enough.
///
/// Kills `reflink.rs: replace supports_reflink_cached -> bool with false`
/// and `reflink.rs: replace volume_supports_block_clone -> bool with false`.
#[cfg(not(windows))]
#[test]
fn a_known_capability_answers_for_the_directory_and_paths_below_it() {
    if reflink_switched_off() {
        return;
    }
    let base = tempfile::tempdir().unwrap();
    let mut directory_answered = false;
    let mut volume_answered = false;
    for attempt in 0..32 {
        let dir = base.path().join(format!("attempt-{attempt}"));
        std::fs::create_dir(&dir).unwrap();
        set_capability_for_tests(&dir, true);
        directory_answered |= supports_reflink_cached(&dir);
        volume_answered |= volume_supports_block_clone(&dir.join("not-yet").join("created"));
        if directory_answered && volume_answered {
            break;
        }
    }
    assert!(
        directory_answered,
        "a directory known to clone is answered as cloning"
    );
    assert!(
        volume_answered,
        "a path below a directory known to clone is answered as on a cloning volume"
    );
}

/// The probed answer for a directory nobody pinned is what an actual clone
/// between two files in it does: "can clone" exactly where `try_reflink`
/// succeeds there (both no on ext4 or tmpfs, both yes on Btrfs, XFS or
/// APFS). The probe also cleans up the files it clones.
///
/// Kills `reflink.rs: replace probe_reflink -> bool with true` on a host
/// whose temp directory cannot clone (`... with false` needs one that can).
#[cfg(unix)]
#[test]
fn a_probed_capability_agrees_with_an_actual_clone() {
    if reflink_switched_off() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let answered = supports_reflink_cached(dir.path());
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "the probe leaves no files behind"
    );

    let source = dir.path().join("source");
    std::fs::write(&source, b"clone me").unwrap();
    let clone = dir.path().join("clone");
    let cloned = try_reflink(&source, &clone).is_ok();
    assert_eq!(
        answered,
        cloned,
        "the probe answered {answered}; a clone in the same directory {}",
        if cloned { "succeeded" } else { "failed" }
    );
    if cloned {
        assert_eq!(std::fs::read(&clone).unwrap(), b"clone me");
    }
}
