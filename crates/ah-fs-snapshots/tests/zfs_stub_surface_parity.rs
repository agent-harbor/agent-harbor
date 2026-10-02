// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The non-unix ZFS stub must keep up with the real provider's public surface.
//!
//! `ah-fs-snapshots` compiles `src/zfs.rs` only for `all(feature = "zfs",
//! unix)` and `src/zfs_stub.rs` for `all(feature = "zfs", not(unix))`. Callers
//! such as `ah-cli` gate their ZFS code on the `zfs` FEATURE only — `zfs` is one
//! of `ah-cli`'s default features — so every `ZfsProvider` function they call
//! must exist in both files, or the default build breaks on Windows.
//!
//! Nothing a unix developer runs notices when it does not: on unix the stub is
//! not compiled at all, and the `agents` branch has no CI, so the break first
//! surfaces when somebody builds on Windows. That has happened three times —
//! `allocate_zfs_after_intent` (fixed in 0c58d3a0d), and
//! `ZfsProvider::mounted_dataset_mountpoint`, called by `ah branch exec` /
//! `ah branch enter` since 14022f0e4, which also took down the `milestone-lint`
//! pre-commit hook on Windows because that hook builds `ah-cli`.
//!
//! This test reads both source files, so it runs — and fails — on every
//! platform, including the unix host where the new function was written. A new
//! public `ZfsProvider` function must either get a stub that fails closed
//! (the stub's documented posture) or be listed in [`UNIX_ONLY`] with the reason
//! no non-unix build can reach it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Public inherent `ZfsProvider` functions that deliberately have no stub.
///
/// Each one's only callers are themselves `cfg(unix)` (or live in crates that
/// only build on unix), so a non-unix build never names it. Adding an entry is
/// a claim about every caller; check them before adding one, and remove the
/// entry if the function ever gains a caller that is gated on the feature only.
const UNIX_ONLY: &[(&str, &str)] = &[
    (
        "plan_retained_snapshot",
        "retained snapshots: ah-snapshot-service / ah-starting-point host_fs, unix-gated",
    ),
    (
        "allocate_retained_snapshot_after_intent",
        "retained snapshots: ah-snapshot-service / ah-starting-point host_fs, unix-gated",
    ),
    (
        "delete_retained_snapshot_after_intent",
        "retained snapshots: ah-snapshot-service / ah-starting-point host_fs, unix-gated",
    ),
    (
        "plan_starting_point",
        "starting points: ah-starting-point host_fs, unix-gated",
    ),
    (
        "allocate_starting_point_after_candidate",
        "starting points: ah-starting-point host_fs, unix-gated",
    ),
    (
        "snapshot_starting_point_candidate",
        "starting points: ah-starting-point host_fs, unix-gated",
    ),
    (
        "delete_starting_point_closure_exact",
        "starting points: ah-starting-point host_fs, unix-gated",
    ),
    (
        "confirm_starting_point_closure_absent_exact",
        "starting points: ah-starting-point host_fs, unix-gated",
    ),
    (
        "allocate_plan_after_intent",
        "ah-rest-server resume machinery and ah-starting-point host_fs, unix-gated; \
         cross-platform callers use allocate_plan_after_intent_with_kind",
    ),
    (
        "renew_workspace_lease",
        "lease renewal in ah-starting-point host_fs, unix-gated",
    ),
];

/// Names of the `pub fn` / `pub async fn` items in every top-level
/// `impl <type_name> {` block of `src`.
///
/// Deliberately a line scanner, not a parser: both files are rustfmt-formatted,
/// so an inherent impl opens with `impl ZfsProvider {` at column 0, closes with
/// `}` at column 0, and its items sit at exactly four spaces. Trait impls
/// (`impl FsSnapshotProvider for ZfsProvider`) and `pub(crate)` items are not
/// matched, which is what we want: trait methods are checked by the compiler
/// on every platform, and crate-private items have no external callers.
fn inherent_pub_fns(src: &str, type_name: &str) -> BTreeSet<String> {
    let opener = format!("impl {type_name} {{");
    let mut in_block = false;
    let mut names = BTreeSet::new();
    for line in src.lines() {
        if !in_block {
            in_block = line == opener;
            continue;
        }
        if line == "}" {
            in_block = false;
            continue;
        }
        let Some(rest) = line.strip_prefix("    pub ") else {
            continue;
        };
        let rest = rest.strip_prefix("async ").unwrap_or(rest);
        let Some(rest) = rest.strip_prefix("fn ") else {
            continue;
        };
        let name: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
        assert!(!name.is_empty(), "unparseable item line: {line:?}");
        names.insert(name);
    }
    assert!(!in_block, "unterminated `{opener}` block");
    names
}

fn read_src(file: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

#[test]
fn zfs_stub_mirrors_every_cross_platform_provider_function() {
    let real = inherent_pub_fns(&read_src("zfs.rs"), "ZfsProvider");
    let stub = inherent_pub_fns(&read_src("zfs_stub.rs"), "ZfsProvider");
    // Guard the scanner itself: if a formatting change made it see nothing,
    // every assertion below would pass vacuously.
    assert!(real.contains("new") && real.contains("cleanup_workspace_exact"));
    assert!(stub.contains("new") && stub.contains("cleanup_workspace_exact"));

    let unix_only: BTreeMap<&str, &str> = UNIX_ONLY.iter().copied().collect();
    assert_eq!(
        unix_only.len(),
        UNIX_ONLY.len(),
        "duplicate UNIX_ONLY entry"
    );

    let missing: Vec<&String> = real
        .iter()
        .filter(|name| !stub.contains(*name) && !unix_only.contains_key(name.as_str()))
        .collect();
    assert!(
        missing.is_empty(),
        "public `ZfsProvider` functions with no non-unix stub: {missing:?}.\n\
         `ah-cli` gates ZFS code on the `zfs` feature (a default feature), not on \
         `unix`, so any of these called from it breaks the default Windows build. \
         Add a fail-closed stub to src/zfs_stub.rs, or — only if every caller is \
         itself unix-gated — list it in UNIX_ONLY with the reason."
    );

    let extraneous: Vec<&String> = stub.iter().filter(|name| !real.contains(*name)).collect();
    assert!(
        extraneous.is_empty(),
        "src/zfs_stub.rs stubs functions the real provider does not have: {extraneous:?}"
    );

    for name in unix_only.keys() {
        assert!(
            real.contains(*name),
            "UNIX_ONLY lists `{name}`, which src/zfs.rs no longer defines; remove the entry"
        );
        assert!(
            !stub.contains(*name),
            "UNIX_ONLY lists `{name}`, but src/zfs_stub.rs stubs it; remove the entry"
        );
    }
}

#[test]
fn inherent_pub_fns_reads_only_inherent_public_items() {
    let src = "\
impl Foo {
    pub fn a() {}
    pub async fn b_c(&self) {}
    pub(crate) fn hidden() {}
    fn private() {}
    pub fn generic<T>(t: T) {}
        pub fn nested() {}
}

impl Bar for Foo {
    pub fn trait_item() {}
}

impl Foo {
    pub fn later() {}
}
";
    let names: Vec<String> = inherent_pub_fns(src, "Foo").into_iter().collect();
    assert_eq!(names, ["a", "b_c", "generic", "later"]);
}
