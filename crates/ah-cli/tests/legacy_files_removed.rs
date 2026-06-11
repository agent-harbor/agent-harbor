// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR4 regression: the legacy M4–M6 SSH-tunnel + Tart `--dir`
//! cred-mount transport was deleted from the tree as the final
//! deliverable of
//! [`specs/Public/Legacy-Retirement-Integration.plan.org` §LR4][lr4].
//!
//! [lr4]: ../../../../specs/Public/Legacy-Retirement-Integration.plan.org
//!
//! This test pins the deletion in place by asserting via
//! `std::fs::exists` that the three retired paths are GONE from the
//! working tree. It catches accidental re-introduction during cherry-
//! picks, merge conflicts, or backports.
//!
//! The three retired paths are:
//!
//! 1. `crates/ah-cli/src/agent/legacy_in_vm_tunnel.rs` — the renamed
//!    `in_vm_tunnel.rs` M4 SSH-R reverse-tunnel + remote agent command
//!    builder.
//! 2. `crates/ah-cli/scripts/ah-vm-cred-bootstrap` — the M5 shell-side
//!    bootstrap script scp'd into the in-VM agent runner.
//! 3. `crates/ah-cli/src/agent/cred_mounts.rs` — the M5 credential-
//!    mount manifest helpers (`standard_credential_manifest`,
//!    `filter_present`, `credential_mounts_as_vm_mounts`,
//!    `warn_if_named_vm_may_lack_credential_mounts`).

use std::path::{Path, PathBuf};

/// Resolve a path relative to this crate's `Cargo.toml`. The legacy
/// files lived under `crates/ah-cli/`; this test crate IS `ah-cli`,
/// so `CARGO_MANIFEST_DIR` is the crate root.
fn crate_relative(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(rel)
}

#[test]
fn legacy_files_are_deleted() {
    let retired = [
        "src/agent/legacy_in_vm_tunnel.rs",
        "scripts/ah-vm-cred-bootstrap",
        "src/agent/cred_mounts.rs",
    ];
    for rel in retired {
        let path = crate_relative(rel);
        let exists = std::fs::exists(&path).unwrap_or(false);
        assert!(
            !exists,
            "legacy file '{}' must be deleted per LR4; found at {}",
            rel,
            path.display(),
        );
    }
}
