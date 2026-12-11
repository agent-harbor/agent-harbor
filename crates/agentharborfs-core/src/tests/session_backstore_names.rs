// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session backstores created side by side
//! (`specs/AgentHarborFS/AgentHarborFS-Backing-Storage-Lifecycle.md`
//! § "Session backstore lifecycle"): every `SessionBackstore::create_in`
//! names a new `<prefix><token>` directory with its own lease, so sessions
//! that share a parent and a prefix never share a backstore.

use crate::session_backstore::{SessionBackstore, TeardownOutcome};

/// Two backstores created under one parent with one prefix get distinct
/// directories and leases, both live, and closing one leaves the other.
///
/// Kills `session_backstore.rs: replace unique_token -> String with
/// "xyzzy".into()`.
#[test]
fn backstores_created_under_one_parent_and_prefix_are_distinct() {
    let parent = tempfile::tempdir().unwrap();
    let first =
        SessionBackstore::create_in(parent.path(), "shared-prefix-").expect("the first backstore");
    let second = SessionBackstore::create_in(parent.path(), "shared-prefix-")
        .expect("a second backstore under the same parent and prefix");
    assert_ne!(first.root(), second.root());
    assert_ne!(first.lease_path(), second.lease_path());
    assert!(first.root().is_dir() && second.root().is_dir());

    let second_root = second.root().to_path_buf();
    assert!(matches!(first.close(), TeardownOutcome::Removed));
    assert!(
        second_root.is_dir(),
        "closing one backstore leaves the other"
    );
    assert!(matches!(second.close(), TeardownOutcome::Removed));
}
