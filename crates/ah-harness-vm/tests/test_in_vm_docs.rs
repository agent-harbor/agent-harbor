// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M36 documentation verification probe.
//!
//! This test implements the M36 verification entry
//! `verify_documentation_warns_against_host_test_invocation`: it
//! audits the AH README, AGENTS, and CLAUDE files to make sure the
//! "do not run just test-all on the host" warning is present and that
//! `just test-in-vm` is documented as the recommended path.
//!
//! The audit is byte-level — it grepss for required marker strings —
//! so a future doc rewrite that drops the safety guidance will fail
//! this test loudly. The Justfile's own `test-all` recipe is also
//! audited to make sure the in-recipe warning isn't accidentally
//! removed.
//!
//! Why this lives in `ah-harness-vm/tests/` rather than a standalone
//! doc-lint crate:
//!
//! - The warning + recommended path concern the test-isolation harness
//!   this crate owns; co-locating the audit keeps it discoverable by
//!   anyone touching the harness code.
//! - The probe is cheap (a handful of file reads + substring searches);
//!   it adds <50 ms to the test wall-clock.

use std::path::PathBuf;

fn workspace_root() -> PathBuf {
    // CARGO_MANIFEST_DIR is `<repo>/crates/ah-harness-vm`. Two `..`s
    // get us back to the workspace root.
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .canonicalize()
        .expect("workspace root canonicalises")
}

fn read(path: &PathBuf) -> String {
    std::fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {}", path.display(), e))
}

fn assert_contains(haystack: &str, needle: &str, label: &str) {
    assert!(
        haystack.contains(needle),
        "{label}: expected to contain {needle:?}",
    );
}

/// M36 verification: `verify_documentation_warns_against_host_test_invocation`.
///
/// Audits README.md + AGENTS.md + CLAUDE.md (symlink → AGENTS.md) +
/// the Justfile to make sure every place a contributor or agent would
/// look for test-running guidance explicitly warns against
/// `just test-all` on the host and points to `just test-in-vm`.
#[test]
fn verify_documentation_warns_against_host_test_invocation() {
    let root = workspace_root();

    // 1. README — must have the warning + the recommended path.
    let readme = read(&root.join("README.md"));
    assert_contains(
        &readme,
        "just test-all",
        "README.md must reference the dangerous recipe by name",
    );
    assert_contains(
        &readme,
        "just test-in-vm",
        "README.md must recommend `just test-in-vm`",
    );
    assert_contains(
        &readme,
        "just test-in-vm-smoke",
        "README.md must document the explicit mock smoke path",
    );
    assert_contains(
        &readme,
        "never falls back to mock",
        "README.md must state that full-suite test-in-vm does not use mock fallback",
    );
    assert!(
        !readme.contains("binary defaults to a mock backend"),
        "README.md must not claim that the full-suite binary defaults to mock"
    );
    assert!(
        readme.to_ascii_lowercase().contains("hang")
            || readme.to_ascii_lowercase().contains("lock up"),
        "README.md must explain the host hang/lock-up risk so the reader \
         understands why `just test-in-vm` is mandatory"
    );
    assert!(
        readme.contains("[!WARNING]")
            || readme.to_ascii_lowercase().contains("warning:")
            || readme.to_ascii_lowercase().contains("**warning**"),
        "README.md must mark the guidance as a warning (GFM admonition \
         or explicit Warning prefix)"
    );

    // 2. AGENTS.md — the agent guidance file. Must be unmissable for
    //    implementation agents.
    let agents = read(&root.join("AGENTS.md"));
    assert_contains(
        &agents,
        "just test-in-vm",
        "AGENTS.md must mention `just test-in-vm`",
    );
    assert_contains(
        &agents,
        "just test-all",
        "AGENTS.md must name the dangerous recipe",
    );
    assert!(
        agents.contains("NEVER") || agents.contains("never"),
        "AGENTS.md must include an explicit NEVER/never directive against \
         the host-side invocation"
    );

    // 3. CLAUDE.md — by repo convention this is a symlink to
    //    AGENTS.md. We check via symlink metadata (the symlink itself
    //    may be present even if its target lookup fails on a given
    //    host configuration). The semantic contract is "agents reading
    //    either file get the same guidance"; that holds iff CLAUDE.md
    //    is a symlink pointing at AGENTS.md *or* its content matches
    //    AGENTS.md byte-for-byte *or* (on Windows checkouts with
    //    `core.symlinks=false`, which is the default) it is a regular
    //    file whose content is literally the symlink target path.
    let claude_path = root.join("CLAUDE.md");
    let claude_meta = std::fs::symlink_metadata(&claude_path)
        .unwrap_or_else(|e| panic!("CLAUDE.md must exist: {e}"));
    if claude_meta.file_type().is_symlink() {
        // Symlink shape — the target must mention AGENTS so the
        // resolution is unambiguous to any contributor inspecting the
        // file.
        let target = std::fs::read_link(&claude_path).expect("read_link CLAUDE.md");
        let target_str = target.to_string_lossy();
        assert!(
            target_str.trim().ends_with("AGENTS.md"),
            "CLAUDE.md symlink target must point at AGENTS.md, got {:?}",
            target_str
        );
    } else {
        // Regular file. Two valid shapes:
        //
        //   (a) byte-for-byte copy of AGENTS.md — the original
        //       "regular file" case the test was written for.
        //   (b) on Windows, `git` clones with `core.symlinks=false`
        //       by default (creating real symlinks requires either
        //       admin rights or Developer Mode), so a git-tracked
        //       symlink is checked out as a regular file containing
        //       the link target name (the same blob bytes that
        //       `read-tree` would write for mode 120000). The
        //       semantic contract still holds: a contributor opening
        //       CLAUDE.md is unambiguously redirected to AGENTS.md
        //       by name, and any tooling that follows links via
        //       `git cat-file -p HEAD:CLAUDE.md` resolves correctly.
        //
        // Reject any other regular-file content because it would
        // mean Claude-vs-other-agents guidance has been forked.
        let claude_content = read(&claude_path);
        if claude_content == agents {
            // (a) byte-for-byte copy.
        } else {
            // (b) git symlink fallback: file content is the literal
            // target path. Accept if the trimmed content ends with
            // "AGENTS.md" and the whole file is small enough to be a
            // pathname rather than a forked document.
            assert!(
                claude_content.trim().ends_with("AGENTS.md") && claude_content.len() <= 32,
                "CLAUDE.md (regular file) must either match AGENTS.md byte-for-byte \
                 or be a git symlink fallback whose content is the literal target \
                 path \"AGENTS.md\"; got {claude_content:?} ({} bytes). Otherwise \
                 Claude-vs-other-agents guidance can diverge.",
                claude_content.len(),
            );
        }
    }

    // 4. Justfile — the `test-all` recipe itself must print the
    //    warning so even a contributor who skips the docs sees it.
    let justfile = read(&root.join("Justfile"));
    assert_contains(
        &justfile,
        "test-in-vm",
        "Justfile must define the `test-in-vm` recipe",
    );
    // The recipe body shows the warning unconditionally — look for a
    // marker that's likely to survive minor cosmetic edits.
    assert!(
        justfile.contains("just test-in-vm") && justfile.contains("test-all"),
        "Justfile's `test-all` recipe must reference `just test-in-vm` \
         in its warning text"
    );
}
