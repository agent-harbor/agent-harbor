// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1: the fetcher never writes a user's checkout, and one remote named
//! by several checkouts, workspaces and URL forms has one mirror per
//! organization (`specs/Repository-State-Fetcher.md` § "Where it fetches",
//! RSF-AREQ2 and RSF-AREQ4).
//!
//! # Stand-ins
//!
//! Real Git, local bare remotes, checkouts cloned from them, real mirrors and
//! a migrated SQLite database. `one_mirror_per_remote_across_workspaces_and_url_forms`
//! counts the fetches a round starts through a Git wrapper that records its
//! arguments and runs the real Git (nothing else observes the count). The
//! checkout's hooks are real hooks that would record a run.

#![cfg(unix)]

mod common;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use common::{ORG, Remote, TestLog, base_environment, count_invocations, database, fetcher, git};

/// Every file under `root` with its bytes (directories by their listing).
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("read dir") {
            let path = entry.expect("entry").path();
            let relative = path.strip_prefix(root).expect("relative").to_path_buf();
            if path.is_dir() {
                files.insert(relative, b"<dir>".to_vec());
                pending.push(path);
            } else {
                files.insert(relative, std::fs::read(&path).expect("read"));
            }
        }
    }
    files
}

/// Install hooks in `checkout` that record a run in `marker`.
fn install_recording_hooks(checkout: &Path, marker: &Path) {
    for hook in ["reference-transaction", "post-index-change"] {
        common::script(
            &checkout.join(".git/hooks").join(hook),
            &format!("#!/bin/sh\necho {hook} >> '{}'\n", marker.display()),
        );
    }
}

/// The checkout's `.git` (refs, packed-refs, FETCH_HEAD, config, objects,
/// index, logs) is byte-identical after rounds that observed remote changes;
/// a reference-transaction hook and a post-index-change hook installed in the
/// checkout never run.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fetcher_never_writes_the_users_checkout() {
    let mut log = TestLog::new("fetcher_never_writes_the_users_checkout");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    // A local branch with an upstream, a packed ref and an index, so every
    // kind of file the round could disturb exists.
    git(&checkout, &["branch", "-q", "topic"]);
    git(&checkout, &["pack-refs", "--all"]);
    git(&checkout, &["status", "--short"]);
    let marker = dir.path().join("hooks-ran");
    install_recording_hooks(&checkout, &marker);

    // Positive control: the same hooks in a scratch clone do run on a ref
    // update, so their silence below means something.
    let control = remote.clone_to(&dir.path().join("control"));
    let control_marker = dir.path().join("control-hooks-ran");
    install_recording_hooks(&control, &control_marker);
    git(&control, &["update-ref", "refs/heads/control", "HEAD"]);
    assert!(control_marker.exists(), "vacuity: the recording hooks run");

    let before = snapshot(&checkout.join(".git"));
    let db = database(dir.path()).await;
    let fetcher = fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        None,
    );
    let id = fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    fetcher.run_round(ORG, &id).await.expect("first round");
    remote.commit("upstream-change");
    remote.push("main");
    common::git(&remote.work, &["checkout", "-q", "-b", "fresh"]);
    remote.commit("fresh");
    remote.push("fresh");
    fetcher.run_round(ORG, &id).await.expect("changed round");
    // Registering again (the scheduler re-reads checkouts) reads only.
    fetcher
        .register_checkout(ORG, &checkout, "origin", None, None)
        .await
        .expect("again");
    fetcher.run_round(ORG, &id).await.expect("unchanged round");

    let branches = fetcher.branches(ORG, &id).await.expect("branches");
    log.record(format_args!("model: {branches:?}"));
    assert_eq!(
        branches.get("fresh"),
        Some(&remote.tip("fresh")),
        "vacuity: changes observed"
    );
    let after = snapshot(&checkout.join(".git"));
    let changed: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    assert!(changed.is_empty(), "the checkout changed: {changed:?}");
    assert!(!marker.exists(), "a hook ran in the checkout");
}

/// Three checkouts in two workspace roots naming the same remote (one by
/// path, one by `file://` URL, one by an alias its own `insteadOf` rewrites to
/// that URL) yield one mirror and one fetch per round; two organizations
/// naming the same remote get two mirrors.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_mirror_per_remote_across_workspaces_and_url_forms() {
    let mut log = TestLog::new("one_mirror_per_remote_across_workspaces_and_url_forms");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    let file_url = format!("file://{}", remote.bare.display());
    let by_path = remote.clone_to(&dir.path().join("ws-one/by-path"));
    let by_url = remote.clone_to(&dir.path().join("ws-one/by-url"));
    git(&by_url, &["remote", "set-url", "origin", &file_url]);
    let by_alias = remote.clone_to(&dir.path().join("ws-two/by-alias"));
    let alias_base = "/nonexistent-alias/";
    let alias_url = format!("{alias_base}widget.git");
    git(&by_alias, &["remote", "set-url", "origin", &alias_url]);
    let real_base = format!("file://{}/", dir.path().display());
    git(
        &by_alias,
        &["config", &format!("url.{real_base}.insteadOf"), alias_base],
    );

    let invocations = dir.path().join("git-invocations.log");
    let wrapper = common::recording_git(dir.path(), &invocations);
    let db = database(dir.path()).await;
    let fetcher = fetcher(
        db,
        dir.path(),
        base_environment(&dir.path().join("home"), &[]),
        Some(&wrapper),
    );
    let mut ids = Vec::new();
    for (checkout, root) in [
        (&by_path, "ws-one"),
        (&by_url, "ws-one"),
        (&by_alias, "ws-two"),
    ] {
        let spec = fetcher
            .register_checkout(ORG, checkout, "origin", Some(&dir.path().join(root)), None)
            .await
            .expect("register");
        log.record(format_args!("{}: {spec:?}", checkout.display()));
        ids.push(spec.remote_id);
    }
    assert!(ids.iter().all(|id| *id == ids[0]), "one remote: {ids:?}");
    assert_eq!(fetcher.known_remotes(ORG).len(), 1);
    assert_eq!(fetcher.remotes(ORG).await.expect("remotes").len(), 1);

    std::fs::write(&invocations, "").expect("reset");
    fetcher.run_round(ORG, &ids[0]).await.expect("round");
    assert_eq!(
        count_invocations(&invocations, "fetch", None),
        1,
        "one fetch"
    );
    assert_eq!(
        count_invocations(&invocations, "ls-remote", Some("--symref")),
        1
    );
    let mirrors = |org: &str| -> Vec<PathBuf> {
        std::fs::read_dir(dir.path().join("mirrors").join(org))
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()))
            .map(|paths| paths.filter(|p| p.extension().is_some_and(|e| e == "git")).collect())
            .unwrap_or_default()
    };
    assert_eq!(mirrors(ORG).len(), 1, "one mirror: {:?}", mirrors(ORG));
    for checkout in [&by_path, &by_url, &by_alias] {
        let mapped = fetcher
            .remote_for_checkout(ORG, checkout, "origin")
            .await
            .expect("mapping")
            .expect("mapped");
        assert_eq!(mapped.remote_id, ids[0]);
    }

    // Another organization naming the same remote gets its own mirror.
    let other = fetcher
        .register_checkout("org-b", &by_path, "origin", None, None)
        .await
        .expect("register for org-b");
    fetcher.run_round("org-b", &other.remote_id).await.expect("org-b round");
    assert_eq!(mirrors("org-b").len(), 1);
    assert_eq!(mirrors(ORG).len(), 1);
    assert_ne!(mirrors("org-b")[0], mirrors(ORG)[0]);
}
