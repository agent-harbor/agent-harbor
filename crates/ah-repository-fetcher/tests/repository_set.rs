// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 2: the repository set (`specs/Repository-State-Fetcher.md`
//! § "Which repositories"). From known checkouts, enrolled workspaces'
//! repositories and consumers' interests, the fetcher takes per checkout the
//! identity remote and the remotes its branches name as upstream or push
//! remote — not a teammate's fork the checkout merely has; `exclude` removes
//! remotes by canonical form and checkouts by path (an excluded remote gets
//! no model row); a remote is active when a checkout of it was used within
//! the active window, when it is an enrolled workspace's repository or when a
//! consumer registered interest, and dormant otherwise, in the set and in the
//! store.
//!
//! # Stand-ins
//!
//! The repository set's inputs come from the fixed source of `common`
//! (`FixedSource`), standing in for the server's, which reads its catalog,
//! tasks and sessions, applies the workspace detection rules and plans
//! enrolled workspaces' closures (covered by the server's tests). The
//! checkouts, remotes, Git and database are real; `forge.test` is a local
//! bare repository reached through `url.<path>.insteadOf` in the fetcher's
//! private global configuration, so a remote with a canonical form needs no
//! network. Nothing is fetched.

#![cfg(unix)]

mod common;

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{RemoteTier, RepositoryFetcherStore};
use ah_repository_fetcher::{
    EnrolledRepository, FetcherConfig, FetcherService, RemoteKey, SetInputs,
};
use common::{
    FixedSource, ORG, Remote, TestLog, base_environment, checkout_candidate, configured_fetcher,
    database, git, unix_now,
};

fn path_id(path: &Path) -> String {
    RemoteKey::LocalPath(std::fs::canonicalize(path).expect("canonical")).remote_id()
}

fn canonical_id(canonical: &str) -> String {
    RemoteKey::Canonical(canonical.to_string()).remote_id()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn repository_set_takes_the_remotes_that_matter_with_excludes_and_tiers() {
    let mut log =
        TestLog::new("repository_set_takes_the_remotes_that_matter_with_excludes_and_tiers");
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    let environment = base_environment(&home, &[]);
    let global = home.join("gitconfig");

    let origin = Remote::new(dir.path(), "origin");
    let fork = Remote::new(dir.path(), "fork");
    let upstream = Remote::new(dir.path(), "upstream");
    let teammate = Remote::new(dir.path(), "teammate");
    let old = Remote::new(dir.path(), "old");
    let enrolled = Remote::new(dir.path(), "enrolled");
    let scratch = Remote::new(dir.path(), "scratch-only");
    // `https://forge.test/acme/upstream.git` is the local bare `upstream`.
    git(
        dir.path(),
        &[
            "config",
            "--file",
            &global.display().to_string(),
            &format!("url.{}.insteadOf", upstream.bare.display()),
            "https://forge.test/acme/upstream.git",
        ],
    );

    // The workspace checkout: origin, a fork its branch pushes to, the
    // upstream another branch tracks, a teammate's fork it merely has, and
    // an excluded remote a branch tracks.
    let checkout = origin.clone_to(&dir.path().join("ws/widget"));
    for (name, url) in [
        ("fork", fork.bare.display().to_string()),
        (
            "upstream",
            "https://forge.test/acme/upstream.git".to_string(),
        ),
        ("teammate", teammate.bare.display().to_string()),
        (
            "vendor",
            "https://forge.test/excluded/vendor.git".to_string(),
        ),
    ] {
        git(&checkout, &["remote", "add", name, &url]);
    }
    for (key, value) in [
        ("branch.main.pushRemote", "fork"),
        ("branch.dev.remote", "upstream"),
        ("branch.vendored.remote", "vendor"),
        ("branch.local.remote", "."),
    ] {
        git(&checkout, &["config", key, value]);
    }
    // A checkout last used a month ago, and one under an excluded path.
    let old_checkout = old.clone_to(&dir.path().join("ws/old"));
    let scratch_checkout = scratch.clone_to(&dir.path().join("scratch/tmp"));

    let month = 31 * 24 * 60 * 60;
    let inputs = SetInputs {
        checkouts: vec![
            checkout_candidate(ORG, &checkout, Some(unix_now() - 60)),
            checkout_candidate(ORG, &old_checkout, Some(unix_now() - month)),
            checkout_candidate(ORG, &scratch_checkout, Some(unix_now())),
        ],
        vanished: vec![(ORG.to_string(), dir.path().join("ws/gone"))],
        enrolled: vec![EnrolledRepository {
            org_id: ORG.to_string(),
            workspace_id: "ws_01J9Z3K7Q8M2N4P6R8S0T2V4W6".to_string(),
            url: enrolled.bare.display().to_string(),
            credential: None,
        }],
    };
    let config = FetcherConfig {
        exclude: vec![
            "forge.test/excluded/*".to_string(),
            format!("{}/scratch/**", dir.path().display()),
        ],
        ..FetcherConfig::daemon()
    };
    let db = database(dir.path()).await;
    let fetcher = configured_fetcher(
        Arc::clone(&db),
        dir.path(),
        environment,
        None,
        &config,
        Duration::from_secs(86400),
    );
    let source = Arc::new(FixedSource {
        inputs: std::sync::Mutex::new(inputs),
    });
    let service = FetcherService::new(Arc::clone(&fetcher), source, config).expect("service");

    let set = service.refresh_set().await.expect("the set");
    log.record(format_args!("set: {set:#?}"));
    let tier = |id: &str| set.get(&(ORG.to_string(), id.to_string())).map(|member| member.tier);
    let (origin_id, fork_id, upstream_id, old_id, enrolled_id) = (
        path_id(&origin.bare),
        path_id(&fork.bare),
        canonical_id("forge.test/acme/upstream"),
        path_id(&old.bare),
        path_id(&enrolled.bare),
    );
    assert_eq!(
        tier(&origin_id),
        Some(RemoteTier::Active),
        "the identity remote"
    );
    assert_eq!(
        tier(&fork_id),
        Some(RemoteTier::Active),
        "a branch's push remote"
    );
    assert_eq!(
        tier(&upstream_id),
        Some(RemoteTier::Active),
        "a branch's upstream"
    );
    assert_eq!(
        tier(&enrolled_id),
        Some(RemoteTier::Active),
        "an enrolled repository"
    );
    assert_eq!(
        tier(&old_id),
        Some(RemoteTier::Dormant),
        "a checkout unused for a month"
    );
    assert_eq!(set.len(), 5, "nothing else: {set:#?}");
    assert_eq!(
        tier(&path_id(&teammate.bare)),
        None,
        "a teammate's fork is not fetched"
    );
    assert_eq!(
        tier(&path_id(&scratch.bare)),
        None,
        "an excluded checkout adds nothing"
    );
    let upstream_member = &set[&(ORG.to_string(), upstream_id.clone())];
    assert_eq!(upstream_member.host.as_deref(), Some("forge.test"));
    assert!(
        !set[&(ORG.to_string(), origin_id.clone())].network,
        "a local path"
    );

    // The store agrees, and the excluded remote has no row at all.
    let store = RepositoryFetcherStore::new(db.pool());
    let rows = store.remotes(ORG).await.expect("remotes");
    assert_eq!(rows.len(), 5, "{rows:#?}");
    assert!(
        store
            .by_canonical(ORG, "forge.test/excluded/vendor")
            .await
            .expect("by")
            .is_empty()
    );
    let stored_tier = |id: &str| rows.iter().find(|row| row.remote_id == id).map(|row| row.tier);
    assert_eq!(stored_tier(&old_id), Some(RemoteTier::Dormant));
    assert_eq!(stored_tier(&origin_id), Some(RemoteTier::Active));
    assert_eq!(
        store
            .remote_for_checkout(ORG, &checkout.to_string_lossy(), "fork")
            .await
            .expect("mapping"),
        Some(fork_id.clone())
    );

    // A consumer's interest makes the dormant remote active, at once and in
    // every later set; its expiry ends that.
    service
        .register_interest(ORG, &old_id, "badges", "pr-7", Duration::from_secs(2))
        .await
        .expect("interest");
    assert_eq!(
        service.members()[&(ORG.to_string(), old_id.clone())].tier,
        RemoteTier::Active
    );
    let again = service.refresh_set().await.expect("the set again");
    assert_eq!(
        again[&(ORG.to_string(), old_id.clone())].tier,
        RemoteTier::Active
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    let expired = service.refresh_set().await.expect("after the expiry");
    assert_eq!(
        expired[&(ORG.to_string(), old_id.clone())].tier,
        RemoteTier::Dormant
    );
    assert!(store.live_interests().await.expect("interests").is_empty());
}
