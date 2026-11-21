// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1: daemon-owned mirrors are blob-less on a user's machine and full
//! when configured so, fetch only into the fetcher's namespace, are
//! maintained by the fetcher itself, and are deleted with their model after
//! `mirror-retention` (`specs/Repository-State-Fetcher.md` § "Daemon-owned
//! mirrors").
//!
//! # Stand-ins
//!
//! None: real Git, local bare remotes, real mirrors and a migrated SQLite
//! database. The retention clock is the mirror's own stamp file, rewritten
//! to an old time rather than waiting thirty days.

#![cfg(unix)]

mod common;

use ah_process_output::ReliableOutput as _;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use ah_repository_fetcher::mirror::{LAST_USED_STAMP, write_stamp};
use ah_repository_fetcher::{
    DaemonMirrors, FetcherSettings, MirrorFilter, MirrorLocation as _, RepositoryFetcher,
};
use common::{Remote, TestLog, base_environment, database, git};

/// How many objects reachable from the mirror's branches it lacks.
fn missing_objects(mirror: &std::path::Path) -> usize {
    let listed = std::process::Command::new(common::real_git())
        .arg("-C")
        .arg(mirror)
        .args(["rev-list", "--objects", "--missing=print", "--all"])
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .reliable_output()
        .expect("rev-list");
    String::from_utf8_lossy(&listed.stdout)
        .lines()
        .filter(|l| l.starts_with('?'))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn daemon_mirrors_are_blobless_namespaced_maintained_and_retired() {
    let mut log = TestLog::new("daemon_mirrors_are_blobless_namespaced_maintained_and_retired");
    let dir = tempfile::tempdir().expect("tempdir");
    let remote = Remote::new(dir.path(), "widget");
    remote.commit("second");
    remote.push("main");
    let checkout = remote.clone_to(&dir.path().join("ws/widget"));
    let db = database(dir.path()).await;
    let environment = base_environment(&dir.path().join("home"), &[]);

    let mut mirrors_of = Vec::new();
    for (name, filter) in [
        ("blobless", MirrorFilter::BlobNone),
        ("full", MirrorFilter::None),
    ] {
        let root = dir.path().join(name);
        let mut settings = FetcherSettings::daemon(dir.path().join("scratch"));
        settings.base_environment = Some(environment.clone());
        let location = Arc::new(DaemonMirrors::new(&root, filter));
        let fetcher = RepositoryFetcher::new(db.clone(), location.clone(), settings);
        let org = format!("org-{name}");
        let id = fetcher
            .register_checkout(&org, &checkout, "origin", None, None)
            .await
            .expect("register")
            .remote_id;
        fetcher.run_round(&org, &id).await.expect("round");
        let mirror = fetcher.mirror(&org, &id).expect("mirror");
        let refs = git(&mirror.path, &["for-each-ref", "--format=%(refname)"]);
        log.record(format_args!(
            "{name}: refs {refs:?}, missing {}",
            missing_objects(&mirror.path)
        ));
        assert_eq!(
            refs, "refs/rsf/heads/main",
            "{name}: only the fetcher's namespace"
        );
        assert_eq!(git(&mirror.path, &["config", "gc.auto"]), "0");
        assert_eq!(git(&mirror.path, &["config", "maintenance.auto"]), "false");
        match filter {
            MirrorFilter::BlobNone => {
                assert_eq!(
                    git(&mirror.path, &["config", "extensions.partialClone"]),
                    "origin"
                );
                assert!(
                    missing_objects(&mirror.path) > 0,
                    "a blob-less mirror lacks blobs"
                );
            }
            MirrorFilter::None => assert_eq!(missing_objects(&mirror.path), 0),
        }
        assert_eq!(mirror.kind, ah_local_db::MirrorKind::Daemon);
        // The origin URL in the mirror's configuration is the URL fetched.
        assert_eq!(
            git(&mirror.path, &["config", "remote.origin.url"]),
            remote.bare.display().to_string()
        );
        mirrors_of.push((fetcher, location, org, id, mirror));
    }

    // Maintenance: not due right after creation; due once the interval has
    // passed; runs `git maintenance run --task=gc` and keeps the branch.
    let (fetcher, location, org, id, mirror) = mirrors_of.remove(0);
    let base = ah_repository_fetcher::GitRunner::inherited(common::real_git())
        .with_base_environment(environment.clone())
        .without_prompts();
    assert!(!location.maintain_if_due(&base, &mirror, false).expect("not due"));
    let eager = DaemonMirrors::new(location.root(), MirrorFilter::BlobNone)
        .with_maintenance_interval(Duration::ZERO);
    assert!(eager.maintain_if_due(&base, &mirror, false).expect("maintained"));
    assert_eq!(
        git(&mirror.path, &["rev-parse", "refs/rsf/heads/main"]),
        remote.tip("main"),
        "maintenance keeps the fetcher's refs"
    );

    // Retention: a mirror still in the set, or used recently, is kept; one
    // out of the set and unused for longer than the retention is deleted with
    // its model.
    let retention = Duration::from_secs(30 * 24 * 60 * 60);
    let keep: BTreeSet<String> = [id.clone()].into();
    assert!(fetcher.retire_unused(&org, &keep, retention).await.expect("kept").is_empty());
    assert!(
        fetcher
            .retire_unused(&org, &BTreeSet::new(), retention)
            .await
            .expect("recent")
            .is_empty()
    );
    // Retention deletes only what `mirror_for` names, never through a link:
    // a directory that is not `<hex id>.git` and a `<hex id>.git` symbolic
    // link to a directory outside the root both survive.
    let org_dir = mirror.path.parent().expect("org dir").to_path_buf();
    let foreign = org_dir.join("notes.git");
    std::fs::create_dir(&foreign).expect("foreign dir");
    let outside = dir.path().join("outside");
    std::fs::create_dir(&outside).expect("outside");
    std::fs::write(outside.join("precious"), "x").expect("precious");
    let link = org_dir.join(format!("{}.git", "ab".repeat(16)));
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    write_stamp(&mirror.path.join(LAST_USED_STAMP), 0).expect("age the mirror");
    let retired = fetcher.retire_unused(&org, &BTreeSet::new(), retention).await.expect("retire");
    assert_eq!(retired, std::slice::from_ref(&id));
    assert!(!mirror.path.exists(), "the mirror is deleted");
    assert!(
        foreign.is_dir(),
        "a directory the fetcher did not name is kept"
    );
    assert!(
        link.is_symlink() && outside.join("precious").is_file(),
        "a link is neither followed nor removed"
    );
    assert!(
        fetcher.remote(&org, &id).await.expect("read").is_none(),
        "its model too"
    );
    assert!(location.mirror_for(&org, &id).is_ok());
    // The other organization's mirror of the same remote is untouched.
    let (_, _, _, _, other) = &mirrors_of[0];
    assert!(other.path.exists());
}
