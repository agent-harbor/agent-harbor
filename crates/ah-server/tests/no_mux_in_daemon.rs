// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M13c Pass D / N3f: build-time invariant — the daemon binary's transitive
//! dependency graph must not include any multiplexer code.
//!
//! After M13c Pass B, `ah-core` dropped its `ah-mux` / `ah-mux-core` /
//! `ah-tui-multiplexer` dependencies, and the multiplexer driver moved into
//! `ah-tui-multiplexer::SessionLauncher` (TUI-side only). This test codifies
//! the resulting invariant — a future regression (e.g., `ah-core` re-acquires
//! a mux dep, or some other daemon dependency starts pulling one in) is
//! caught at test time rather than slipping past review.

/// Verifies the daemon binary's transitive dependency graph does not
/// include any multiplexer code. After M13c Pass B, ah-core dropped its
/// ah-mux/ah-mux-core/ah-tui-multiplexer deps. This test codifies the
/// invariant so a future regression (e.g., ah-core re-acquires a mux dep)
/// is caught at test time.
use ah_process_output::ReliableOutput;

#[test]
fn daemon_does_not_link_multiplexer_code() {
    let output = std::process::Command::new(env!("CARGO"))
        .args(["tree", "-p", "ah-server", "--prefix", "none"])
        .reliable_output()
        .expect("cargo tree should run");
    assert!(output.status.success(), "cargo tree failed: {:?}", output);
    let tree = String::from_utf8(output.stdout).expect("utf8");
    for forbidden in &["ah-mux", "ah-mux-core", "ah-tui-multiplexer"] {
        assert!(
            !tree.lines().any(|l| l.split_whitespace().next() == Some(forbidden)),
            "ah-server must not depend on {forbidden}; got cargo tree output:\n{tree}"
        );
    }
}
