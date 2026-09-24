// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Selection invariants shared by `provider_for` and `probe_all_providers`.
//!
//! `provider_for` returns only the winning provider and throws away every other
//! provider's capability notes. Those notes are the only explanation a caller
//! can offer for a surprising selection — for example a ZFS dataset that was
//! detected but that the snapshots daemon refuses to manage scores 0 and loses
//! to the Git fallback. `probe_all_providers` preserves them.

use ah_fs_snapshots::{probe_all_providers, provider_for};
use ah_fs_snapshots_traits::SnapshotProviderKind;
use std::process::Command;
use tempfile::TempDir;

/// Create a git repository so the Git provider reports a usable score.
fn git_repo() -> TempDir {
    let dir = TempDir::new().expect("temp dir");
    let status = Command::new("git")
        .args(["init", "--quiet"])
        .current_dir(dir.path())
        .status()
        .expect("git init runs");
    assert!(status.success(), "git init failed");
    dir
}

/// Every provider compiled into the build is reported, not just the winner.
#[test]
fn probe_reports_every_compiled_provider() {
    let repo = git_repo();
    let probed = probe_all_providers(repo.path()).expect("probing succeeds for a valid path");

    let kinds: Vec<SnapshotProviderKind> = probed.iter().map(|caps| caps.kind.clone()).collect();
    assert!(
        kinds.contains(&SnapshotProviderKind::Git),
        "Git is the portability fallback and must always be probed: {kinds:?}"
    );
    assert!(
        kinds.contains(&SnapshotProviderKind::AgentHarborFs),
        "AgentHarborFS is compiled in unconditionally: {kinds:?}"
    );

    #[cfg(feature = "zfs")]
    assert!(
        kinds.contains(&SnapshotProviderKind::Zfs),
        "the zfs feature is enabled, so ZFS must be probed: {kinds:?}"
    );
    #[cfg(feature = "btrfs")]
    assert!(
        kinds.contains(&SnapshotProviderKind::Btrfs),
        "the btrfs feature is enabled, so Btrfs must be probed: {kinds:?}"
    );

    // A provider that is unusable here still has to say why, otherwise a
    // fallback cannot be explained to the operator.
    for caps in &probed {
        assert!(
            !caps.notes.is_empty(),
            "provider {:?} reported no notes, so it cannot explain its score",
            caps.kind
        );
    }
}

/// Probing must agree with selection: the provider `provider_for` picks is the
/// highest-scoring probed provider, with earlier providers keeping a tie.
#[test]
fn selection_agrees_with_the_probe_results() {
    let repo = git_repo();
    let probed = probe_all_providers(repo.path()).expect("probing succeeds");
    let selected = provider_for(repo.path()).expect("a provider is selectable in a git repo");

    let best_score = probed.iter().map(|caps| caps.score).max().expect("probed");
    let selected_caps = probed
        .iter()
        .find(|caps| caps.kind == selected.kind())
        .expect("the selected provider appears in the probe results");
    assert_eq!(
        selected_caps.score,
        best_score,
        "provider_for chose {:?} (score {}) over a better-scoring provider (score {best_score})",
        selected.kind(),
        selected_caps.score
    );

    // First-wins-on-tie: no earlier provider may share the winning score.
    let winner_index = probed
        .iter()
        .position(|caps| caps.kind == selected.kind())
        .expect("selected provider is present");
    assert!(
        probed[..winner_index].iter().all(|caps| caps.score < best_score),
        "an earlier provider tied the winning score and should have been kept instead"
    );
}

// The zero-score invariant ("a provider that scores 0 is never selected") is
// unit-tested against the selection rule directly in `src/lib.rs`, not here: on
// a real host the AgentHarborFS provider always scores at least 5 on Linux, so
// the all-unusable case is unreachable through the public API and a test
// written at this level passes regardless of what the rule does.
