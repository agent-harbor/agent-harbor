// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 3: the Reprobuild clone-cache mirror location
//! (`specs/Repository-State-Fetcher.md` § "Reprobuild clone-cache mode").
//!
//! Each test lays out, in a temporary directory, what a Reprobuild pool is on
//! a user's machine: a bare upstream reached as
//! `https://forge.test/acme/<repo>.git` through an `insteadOf` in the test's
//! private global configuration; a pool cloned blob-less from that URL to
//! `<tmp>/clones/forge.test/acme/<repo>.git` and then given exactly the
//! configuration `reprobuild-pm` `spec/Shared-Clone-Pool-Integrity.md` §3.1
//! lists (so with no `remote.origin.partialclonefilter`, which §3.1 does not
//! set, while the clone's promisor packs stay), a `gc.recentObjectsHook`
//! script that records any
//! invocation, a `repro/borrowers` file, a `refs/cache/ws-a/feature` ref;
//! and a leaf checkout that borrows the pool's objects through
//! `objects/info/alternates` and holds only what the pool lacks. The
//! changed-file tests (amendment 35) also lay out the two other pools a
//! machine has: Reprobuild creates every pool full (`clone --bare
//! --no-local`) with the §3.1 promisor keys, and a pool turns blob-less when
//! Git's first lazy fetch in it records
//! `remote.origin.partialclonefilter=blob:none`, as the fleet's blob-less
//! pools have it ([`PoolObjects`]).
//!
//! # Stand-ins (justified)
//!
//! * **No Reprobuild install.** The pool is made with Git alone, as the spec
//!   describes it; the fetcher's `PATH` has every directory holding a `repro`
//!   or `reprobuild` removed, and the test asserts none is left, so nothing
//!   Reprobuild runs can take part.
//! * **The lock holder is this test process.** Reprobuild's lock is
//!   `flock(2)` on `<pool>.repro-lock`; the test opens the file itself and
//!   takes the same lock. `flock` locks belong to an open file description,
//!   so the fetcher's own open of the file conflicts with it exactly as with
//!   another process's (<https://man7.org/linux/man-pages/man2/flock.2.html>),
//!   without a helper program the dev shell may lack.
//! * **The maintenance trace.** "No gc or maintenance ever runs" is shown
//!   with `GIT_TRACE` in the fetcher's environment, which logs every Git
//!   process, including those Git starts itself (`run_command:` lines,
//!   <https://git-scm.com/docs/git#Documentation/git.txt-GITTRACE>), plus
//!   the hook script's record and the absence of `gc.log`.
//! * **The daemon's user, for the ownership check.** A test cannot make a
//!   directory another user owns without privileges (`chown(2)` needs
//!   `CAP_CHOWN`; a user namespace with sub-ids, the unprivileged route, is
//!   not available on every runner), so
//!   [`a_pool_another_user_owns_is_not_used`] tells the location to judge
//!   ownership as another user (`ReprobuildClones::judging_ownership_as`)
//!   while the pool's owner is still read from the real file system; every
//!   other test runs with the effective user, which owns every fixture.
//! * **The foreign fetcher** of
//!   [`retention_in_a_shared_pool_deletes_only_its_own_organizations_refs`]
//!   is a second real fetcher with its own state directory and database,
//!   which is what another Agent Harbor daemon of the same user is.
//!
//! Everything else is real: Git, the pool, the leaf, the database and the
//! fetcher's rounds, keeps and reads.

#![cfg(unix)]

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{MirrorKind, RemoteState};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherSettings, KeepOutcome, MirrorFilter, RepositoryFetcher, ReprobuildClones,
    RoundReport,
};
use common::{ORG, Remote, TestLog, base_environment, database, real_git};
use fs2::FileExt as _;

/// The test's global Git configuration: `https://forge.test/acme/<repo>.git`
/// rewritten to the local upstreams.
struct Forge {
    global: PathBuf,
}

impl Forge {
    fn new(home: &Path) -> Self {
        std::fs::create_dir_all(home).expect("home");
        let global = home.join("gitconfig");
        std::fs::write(&global, "[protocol \"file\"]\n\tallow = always\n").expect("gitconfig");
        Self { global }
    }

    fn url(repo: &str) -> String {
        format!("https://forge.test/acme/{repo}.git")
    }

    /// Route `repo`'s forge URL to `bare`.
    fn serve(&self, repo: &str, bare: &Path) {
        self.git(
            Path::new("/"),
            &[
                "config",
                "--file",
                &self.global.display().to_string(),
                &format!("url.file://{}.insteadOf", bare.display()),
                &Self::url(repo),
            ],
        );
    }

    /// The test's own `git` with this global configuration.
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new(real_git())
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Fetcher Test",
                "-c",
                "user.email=fetcher@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
            ])
            .args(args)
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_DIR")
            .env_remove("GIT_TRACE")
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_NO_LAZY_FETCH", "1")
            .reliable_output()
            .expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }
}

/// How a pool's objects were filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PoolObjects {
    /// Cloned blob-less, then given §3.1's configuration, which sets no
    /// `remote.origin.partialclonefilter`: the clone's key is removed, its
    /// promisor packs stay (the module documentation's pool).
    BlobLessWithoutFilterKey,
    /// Cloned blob-less and keeping the clone's
    /// `remote.origin.partialclonefilter=blob:none`, as the pools observed on
    /// the fleet are (`remote.origin.promisor=true`,
    /// `extensions.partialclone=origin`, `partialclonefilter=blob:none`).
    BlobLessWithFilterKey,
    /// Cloned with every object (Reprobuild's `clone --bare --no-local`),
    /// then given §3.1's configuration: a promisor remote, but no promisor
    /// pack and no filter.
    Full,
    /// Cloned blob-less, then the key removed and its `*.promisor` files
    /// deleted: a pool that lacks blobs with nothing in it that says so,
    /// which `pool_is_blob_less` therefore takes for a full one. Only
    /// `GIT_NO_LAZY_FETCH` on the round's fetch keeps Git from filling the
    /// missing delta base by a lazy fetch that records a filter.
    BlobLessUnmarked,
}

/// Make `<clones>/forge.test/acme/<repo>.git` a pool of `origin_url`, as
/// Reprobuild configures one (module documentation), and answer it.
fn make_pool(forge: &Forge, clones: &Path, slug_repo: &str, origin_url: &str) -> PathBuf {
    make_pool_of(
        forge,
        clones,
        slug_repo,
        origin_url,
        PoolObjects::BlobLessWithoutFilterKey,
    )
}

/// [`make_pool`], its objects filled as `objects` says.
fn make_pool_of(
    forge: &Forge,
    clones: &Path,
    slug_repo: &str,
    origin_url: &str,
    objects: PoolObjects,
) -> PathBuf {
    let pool = clones.join("forge.test/acme").join(format!("{slug_repo}.git"));
    std::fs::create_dir_all(pool.parent().expect("parent")).expect("mkdir");
    let pool_arg = pool.display().to_string();
    let mut clone = vec!["clone", "-q", "--bare"];
    clone.push(if objects == PoolObjects::Full {
        "--no-local"
    } else {
        "--filter=blob:none"
    });
    clone.extend([origin_url, pool_arg.as_str()]);
    forge.git(clones, &clone);
    if matches!(
        objects,
        PoolObjects::BlobLessWithoutFilterKey | PoolObjects::BlobLessUnmarked
    ) {
        forge.git(
            &pool,
            &["config", "--unset", "remote.origin.partialclonefilter"],
        );
    }
    if objects == PoolObjects::BlobLessUnmarked {
        for marker in promisor_files(&pool) {
            std::fs::remove_file(pool.join("objects/pack").join(marker)).expect("remove marker");
        }
    }
    std::fs::create_dir_all(pool.join("repro")).expect("repro dir");
    let hook = pool.join("repro/retain-borrowed.sh");
    let marker = pool.with_extension("hook-ran");
    common::script(
        &hook,
        &format!("#!/bin/sh\necho ran >> '{}'\n", marker.display()),
    );
    for (key, value) in [
        ("remote.origin.fetch", "+refs/heads/*:refs/heads/*"),
        ("remote.origin.prune", "true"),
        ("gc.auto", "0"),
        ("maintenance.auto", "false"),
        ("maintenance.strategy", "none"),
        ("gc.writeCommitGraph", "false"),
        ("fetch.writeCommitGraph", "false"),
        ("gc.pruneExpire", "2.weeks.ago"),
        ("gc.recentObjectsHook", &hook.display().to_string()),
        ("core.repositoryFormatVersion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.promisor", "true"),
    ] {
        forge.git(&pool, &["config", key, value]);
    }
    let main = forge.git(&pool, &["rev-parse", "refs/heads/main"]);
    forge.git(&pool, &["update-ref", "refs/cache/ws-a/feature", &main]);
    pool
}

/// A leaf checkout of `repo` borrowing `pool`'s objects (it keeps only what
/// the pool lacks: the blobs), registered in the pool's borrower list.
fn make_leaf(forge: &Forge, repo: &str, pool: &Path, path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
    forge.git(
        path.parent().expect("parent"),
        &[
            "clone",
            "-q",
            &Forge::url(repo),
            &path.display().to_string(),
        ],
    );
    std::fs::write(
        path.join(".git/objects/info/alternates"),
        format!("{}\n", pool.join("objects").display()),
    )
    .expect("alternates");
    // `-l`: objects the alternate has leave the leaf.
    forge.git(path, &["repack", "-q", "-a", "-d", "-l"]);
    std::fs::write(
        pool.join("repro/borrowers"),
        format!("{}\n", path.display()),
    )
    .expect("borrowers");
    path.to_path_buf()
}

/// The process `PATH` without any directory that holds `repro` or
/// `reprobuild`.
fn path_without_reprobuild() -> OsString {
    let kept: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| !dir.join("repro").exists() && !dir.join("reprobuild").exists())
        .collect();
    std::env::join_paths(kept).expect("PATH")
}

/// The fixture of every test: one remote `widget` with a pool and a leaf.
struct Fixture {
    _dir: tempfile::TempDir,
    root: PathBuf,
    forge: Forge,
    upstream: Remote,
    clones: PathBuf,
    pool: PathBuf,
    leaf: PathBuf,
    trace: PathBuf,
    environment: Arc<Vec<(OsString, OsString)>>,
}

impl Fixture {
    fn new() -> Self {
        Self::with_pool(PoolObjects::BlobLessWithoutFilterKey, |_| {})
    }

    /// The fixture with a pool filled as `objects` says, cloned after
    /// `prepare` has added to the upstream (which then has `main` and `old`).
    fn with_pool(objects: PoolObjects, prepare: impl FnOnce(&Remote)) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().to_path_buf();
        let home = root.join("home");
        let forge = Forge::new(&home);
        let upstream = Remote::new(&root, "widget-upstream");
        forge.serve("widget", &upstream.bare);
        // A branch the upstream deletes later.
        common::git(&upstream.work, &["checkout", "-q", "-b", "old"]);
        upstream.commit("old-work");
        upstream.push("old");
        common::git(&upstream.work, &["checkout", "-q", "main"]);
        prepare(&upstream);
        let clones = root.join("clones");
        let pool = make_pool_of(&forge, &clones, "widget", &Forge::url("widget"), objects);
        let leaf = make_leaf(&forge, "widget", &pool, &root.join("ws-a/widget"));
        let trace = root.join("git-trace.log");
        let path = path_without_reprobuild();
        let environment = base_environment(
            &home,
            &[
                ("PATH", Some(path.to_str().expect("PATH is UTF-8"))),
                ("GIT_TRACE", Some(trace.to_str().expect("UTF-8"))),
            ],
        );
        Self {
            _dir: dir,
            root,
            forge,
            upstream,
            clones,
            pool,
            leaf,
            trace,
            environment,
        }
    }

    fn fetcher(
        &self,
        db: Arc<ah_local_db::Database>,
        probe_timeout: Duration,
    ) -> RepositoryFetcher {
        self.fetcher_in(db, probe_timeout, &self.root, |location| location)
    }

    /// A fetcher whose state (scratch, daemon-owned mirrors and fetcher id)
    /// is under `state`, its location adjusted by `adjust`.
    fn fetcher_in(
        &self,
        db: Arc<ah_local_db::Database>,
        probe_timeout: Duration,
        state: &Path,
        adjust: impl FnOnce(ReprobuildClones) -> ReprobuildClones,
    ) -> RepositoryFetcher {
        let mut settings = FetcherSettings::daemon(state.join("scratch"));
        settings.base_environment = Some(Arc::clone(&self.environment));
        settings.probe_timeout = probe_timeout;
        settings.fetch_timeout = Duration::from_secs(60);
        settings.low_priority = false;
        let location = ReprobuildClones::new(
            &self.clones,
            DaemonMirrors::new(state.join("mirrors"), MirrorFilter::BlobNone),
        )
        .expect("location");
        RepositoryFetcher::new(db, Arc::new(adjust(location)), settings)
    }

    fn daemon_mirror(&self, remote_id: &str) -> PathBuf {
        self.root.join("mirrors").join(ORG).join(format!("{remote_id}.git"))
    }
}

/// What the pool holds that is Reprobuild's: every ref outside the
/// fetcher's prefix, its configuration, its `repro/` directory and hooks.
#[derive(Debug, PartialEq, Eq)]
struct PoolState {
    refs: String,
    config: Vec<u8>,
    repro: BTreeMap<String, Vec<u8>>,
    hooks: BTreeMap<String, Vec<u8>>,
}

fn files_under(dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(current) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                let name = path.strip_prefix(dir).expect("under").display().to_string();
                files.insert(name, std::fs::read(&path).expect("read"));
            }
        }
    }
    files
}

fn pool_state(forge: &Forge, pool: &Path) -> PoolState {
    let refs = forge
        .git(pool, &["for-each-ref", "--format=%(objectname) %(refname)"])
        .lines()
        .filter(|line| !line.contains(" refs/agent-harbor/rsf/"))
        .collect::<Vec<_>>()
        .join("\n");
    PoolState {
        refs,
        config: std::fs::read(pool.join("config")).expect("config"),
        repro: files_under(&pool.join("repro")),
        hooks: files_under(&pool.join("hooks")),
    }
}

/// The `*.promisor` files in `pool`'s `objects/pack`.
fn promisor_files(pool: &Path) -> BTreeSet<String> {
    std::fs::read_dir(pool.join("objects/pack"))
        .expect("packs")
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| name.ends_with(".promisor"))
        .collect()
}

fn packs(pool: &Path) -> BTreeSet<String> {
    std::fs::read_dir(pool.join("objects/pack"))
        .expect("packs")
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| name.ends_with(".pack"))
        .collect()
}

/// The Git subcommands the trace shows were run, by Git or by the fetcher.
fn traced_subcommands(trace: &Path) -> BTreeSet<String> {
    let text = std::fs::read_to_string(trace).unwrap_or_default();
    let mut found = BTreeSet::new();
    for line in text.lines() {
        let Some(at) = ["built-in: git ", "run_command: git ", "exec: git "]
            .iter()
            .find_map(|marker| line.find(marker).map(|at| at + marker.len()))
        else {
            continue;
        };
        let mut words = line[at..].split_whitespace();
        while let Some(word) = words.next() {
            if word == "-c" || word == "-C" {
                words.next();
            } else if word.starts_with('-') {
                continue;
            } else {
                found.insert(word.trim_matches('\'').to_string());
                break;
            }
        }
    }
    found
}

/// Subcommands that maintain or prune a repository, which the fetcher never
/// runs in a pool (rule 1).
const MAINTENANCE: &[&str] = &[
    "gc",
    "repack",
    "prune",
    "prune-packed",
    "maintenance",
    "commit-graph",
    "multi-pack-index",
    "pack-refs",
];

fn recorded(report: RoundReport) -> Box<ah_local_db::RoundRecorded> {
    match report {
        RoundReport::Recorded { recorded, .. } => recorded,
        RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn reprobuild_clone_cache_mode_fetches_only_its_own_refs_and_never_maintains_the_pool() {
    let mut log = TestLog::new("reprobuild_clone_cache_mode_fetches_only_its_own_refs");
    let fx = Fixture::new();
    let path = fx
        .environment
        .iter()
        .find(|(key, _)| key == "PATH")
        .map(|(_, value)| value.clone())
        .expect("PATH");
    for dir in std::env::split_paths(&path) {
        for name in ["repro", "reprobuild"] {
            assert!(
                !dir.join(name).exists(),
                "{name} is on the fetcher's PATH in {}",
                dir.display()
            );
        }
    }
    let before = pool_state(&fx.forge, &fx.pool);
    let packs_before = packs(&fx.pool);
    let old_main = fx.upstream.tip("main");
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let spec = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register");
    let id = spec.remote_id.clone();

    // The first round fetches the branches into the fetcher's namespace.
    let first = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("first round: {first:?}"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    assert_eq!(first.record.mirror_kind, MirrorKind::ReprobuildPool);
    let mirror = fetcher.mirror(ORG, &id).expect("mirror");
    assert_eq!(mirror.path, fx.pool);
    assert_eq!(mirror.kind, MirrorKind::ReprobuildPool);
    assert!(
        mirror.namespace.starts_with("refs/agent-harbor/rsf/")
            && mirror.namespace.ends_with(&format!("/{ORG}")),
        "{}",
        mirror.namespace
    );
    let branches = fetcher.branches(ORG, &id).await.expect("branches");
    assert_eq!(branches.get("main"), Some(&old_main));
    assert!(branches.contains_key("old"));

    // Upstream advances main, deletes `old`, creates `new` and makes it the
    // default branch.
    let new_main = fx.upstream.commit("second");
    fx.upstream.push("main");
    fx.upstream.delete("old");
    common::git(&fx.upstream.work, &["checkout", "-q", "-b", "new"]);
    let new_tip = fx.upstream.commit("new-work");
    fx.upstream.push("new");
    common::git(
        &fx.upstream.bare,
        &["symbolic-ref", "HEAD", "refs/heads/new"],
    );
    let second = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("second round: {second:?}"));
    assert_eq!(second.record.default_branch.as_deref(), Some("new"));
    let branches = fetcher.branches(ORG, &id).await.expect("branches");
    assert_eq!(branches.get("main"), Some(&new_main));
    assert_eq!(branches.get("new"), Some(&new_tip));
    assert!(!branches.contains_key("old"), "{branches:?}");
    let ours = fx.forge.git(
        &fx.pool,
        &["for-each-ref", "--format=%(refname)", "refs/agent-harbor/"],
    );
    log.record(format_args!("fetcher refs: {ours}"));
    assert!(
        ours.lines()
            .all(|reference| reference.starts_with(&format!("{}/", mirror.namespace)))
    );

    // The pool is Reprobuild's as before: refs outside the namespace (still
    // with refs/heads/old and the old main), config, repro/, hooks.
    let after = pool_state(&fx.forge, &fx.pool);
    assert_eq!(after, before);
    assert!(after.refs.contains(&format!("{old_main} refs/heads/main")));
    assert!(after.refs.contains(" refs/heads/old"));
    assert!(
        packs_before.is_subset(&packs(&fx.pool)),
        "no pre-existing pack is gone"
    );
    assert!(!fx.pool.join("gc.log").exists());
    assert!(
        !fx.pool.with_extension("hook-ran").exists(),
        "the retention hook never ran"
    );
    assert!(
        !fx.daemon_mirror(&id).exists(),
        "no daemon-owned mirror for a pooled remote"
    );
    fx.forge.git(&fx.leaf, &["fsck", "--connectivity-only", "--no-dangling"]);

    // A keep of a commit only in the leaf copies it into the pool and pins it
    // in the namespace only.
    std::fs::write(fx.leaf.join("local.txt"), "local\n").expect("write");
    fx.forge.git(&fx.leaf, &["add", "local.txt"]);
    fx.forge.git(&fx.leaf, &["commit", "-q", "-m", "local"]);
    let local = fx.forge.git(&fx.leaf, &["rev-parse", "HEAD"]);
    assert_eq!(
        fetcher
            .keep(ORG, &id, "badges", &local, "pr-7", Some(&fx.leaf))
            .await
            .expect("keep"),
        KeepOutcome::CopiedFromCheckout
    );
    let pin = format!("{}/keep/badges/{local}", mirror.namespace);
    assert_eq!(fx.forge.git(&fx.pool, &["rev-parse", &pin]), local);

    // A patch id of a commit whose blobs the blob-less pool lacks: refused
    // without lazy fetching, computed with it, and the pool's configuration
    // stays as Reprobuild wrote it.
    let root_commit = fx.forge.git(
        &fx.upstream.bare,
        &["rev-list", "--max-parents=0", "refs/heads/main"],
    );
    let reader = fetcher.mirror_reader(ORG, &id).expect("reader");
    assert!(
        reader.patch_ids(&["diff-tree", "-p", "--root", &root_commit]).is_err(),
        "a blob the pool lacks is not fetched without asking"
    );
    let ids = reader
        .clone()
        .fetching_missing_objects(true)
        .patch_ids(&["diff-tree", "-p", "--root", &root_commit])
        .expect("patch id");
    log.record(format_args!("patch ids: {ids:?}"));
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert_eq!(ids[0].1, root_commit);
    assert!(
        reader.patch_ids(&["diff-tree", "-p", "--root", &root_commit]).is_ok(),
        "the blob is now in the pool"
    );
    assert_eq!(
        pool_state(&fx.forge, &fx.pool),
        before,
        "keep and the lazy read changed nothing of Reprobuild's"
    );
    let run = traced_subcommands(&fx.trace);
    log.record(format_args!("traced subcommands: {run:?}"));
    for forbidden in MAINTENANCE {
        assert!(!run.contains(*forbidden), "{forbidden} ran: {run:?}");
    }
    assert!(
        run.contains("fetch") && run.contains("ls-remote"),
        "{run:?}"
    );

    // Out of the set past mirror-retention: the fetcher's refs leave; the
    // pool is otherwise unchanged, and the model is gone.
    let retired = fetcher
        .retire_unused(ORG, &BTreeSet::new(), Duration::ZERO)
        .await
        .expect("retire");
    assert_eq!(retired, vec![id.clone()]);
    assert_eq!(
        fx.forge.git(&fx.pool, &["for-each-ref", "refs/agent-harbor/"]),
        "",
        "the fetcher's refs are gone"
    );
    assert_eq!(pool_state(&fx.forge, &fx.pool), before);
    assert!(fx.pool.join("HEAD").is_file(), "the pool stays");
    assert!(fetcher.remote(ORG, &id).await.expect("remote").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn reprobuild_clone_cache_mode_uses_only_a_matching_pool_and_waits_for_its_lock() {
    let mut log = TestLog::new("reprobuild_clone_cache_mode_uses_only_a_matching_pool");
    let fx = Fixture::new();
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(2));
    let spec = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register");
    let id = spec.remote_id.clone();

    // Reprobuild holds the pool: the round writes nothing and is deferred,
    // with the state, failure count and due time unchanged.
    let lock_file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(fx.pool.with_extension("git.repro-lock"))
        .expect("lock file");
    assert_eq!(
        fx.pool.with_extension("git.repro-lock"),
        ah_repository_fetcher::reprobuild::pool_lock_path(&fx.pool)
    );
    lock_file.try_lock_exclusive().expect("hold the pool");
    let all_refs = |pool: &Path| fx.forge.git(pool, &["for-each-ref"]);
    let refs_before = all_refs(&fx.pool);
    let record_before = fetcher.remote(ORG, &id).await.expect("remote").expect("record");
    match fetcher.run_round(ORG, &id).await.expect("round") {
        RoundReport::Deferred(reason) => {
            log.record(format_args!("deferred: {reason}"));
            assert!(reason.contains("repro-lock"), "{reason}");
        }
        other => panic!("expected a deferred round, got {other:?}"),
    }
    assert_eq!(
        all_refs(&fx.pool),
        refs_before,
        "nothing written while Reprobuild holds it"
    );
    let record = fetcher.remote(ORG, &id).await.expect("remote").expect("record");
    assert_eq!(record.state, record_before.state);
    assert_eq!(record.consecutive_failures, 0);
    assert_eq!(record.next_due_at, record_before.next_due_at, "still due");
    assert!(!fx.daemon_mirror(&id).exists());
    // Released: the next round completes.
    fs2::FileExt::unlock(&lock_file).expect("release");
    let done = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    assert_eq!(done.record.state, RemoteState::Ok, "{done:?}");
    assert_eq!(done.record.mirror_kind, MirrorKind::ReprobuildPool);
    assert!(fetcher.branches(ORG, &id).await.expect("branches").contains_key("main"));

    // Three remotes without a usable pool each get a daemon-owned mirror and
    // leave what is at their slug untouched: a pool of another repository,
    // a non-bare directory, nothing at all.
    let gadget = Remote::new(&fx.root, "gadget-upstream");
    fx.forge.serve("gadget", &gadget.bare);
    let wrong_pool = make_pool(&fx.forge, &fx.clones, "gadget", &Forge::url("widget"));
    let plain = Remote::new(&fx.root, "plain-upstream");
    fx.forge.serve("plain", &plain.bare);
    let plain_dir = fx.clones.join("forge.test/acme/plain.git");
    std::fs::create_dir_all(&plain_dir).expect("plain dir");
    std::fs::write(plain_dir.join("README"), "not a repository\n").expect("write");
    let later = Remote::new(&fx.root, "later-upstream");
    fx.forge.serve("later", &later.bare);
    let wrong_before = (files_under(&wrong_pool), all_refs(&wrong_pool));
    let plain_before = files_under(&plain_dir);
    let mut ids = BTreeMap::new();
    for repo in ["gadget", "plain", "later"] {
        let checkout = fx.root.join(format!("ws-b/{repo}"));
        fx.forge.git(
            &fx.root,
            &[
                "clone",
                "-q",
                &Forge::url(repo),
                &checkout.display().to_string(),
            ],
        );
        let spec = fetcher
            .register_checkout(ORG, &checkout, "origin", None, None)
            .await
            .expect("register");
        let round = recorded(fetcher.run_round(ORG, &spec.remote_id).await.expect("round"));
        log.record(format_args!("{repo}: {round:?}"));
        assert_eq!(round.record.state, RemoteState::Ok, "{repo}: {round:?}");
        assert_eq!(round.record.mirror_kind, MirrorKind::Daemon, "{repo}");
        assert!(
            fx.daemon_mirror(&spec.remote_id).join("HEAD").is_file(),
            "{repo}"
        );
        ids.insert(repo, spec.remote_id);
    }
    assert_eq!(
        (files_under(&wrong_pool), all_refs(&wrong_pool)),
        wrong_before
    );
    assert_eq!(files_under(&plain_dir), plain_before);

    // A commit kept while `later` has a daemon-owned mirror ...
    let later_id = ids["later"].clone();
    let kept = later.tip("main");
    assert_eq!(
        fetcher.keep(ORG, &later_id, "badges", &kept, "pr-1", None).await.expect("keep"),
        KeepOutcome::Pinned
    );
    // ... and a pool created later is adopted at the next round, with the
    // kept commit pinned in it.
    let later_pool = make_pool(&fx.forge, &fx.clones, "later", &Forge::url("later"));
    let adopted = recorded(fetcher.run_round(ORG, &later_id).await.expect("round"));
    assert_eq!(
        adopted.record.mirror_kind,
        MirrorKind::ReprobuildPool,
        "{adopted:?}"
    );
    let namespace = fetcher.mirror(ORG, &later_id).expect("mirror").namespace;
    assert_eq!(
        fx.forge.git(
            &later_pool,
            &["rev-parse", &format!("{namespace}/keep/badges/{kept}")]
        ),
        kept,
        "the kept commit is pinned in the adopted pool"
    );
    assert_eq!(
        fetcher
            .remote(ORG, &later_id)
            .await
            .expect("remote")
            .expect("record")
            .mirror_kind,
        MirrorKind::ReprobuildPool
    );
}

/// Whether `pool` holds a commit-graph (a single file or a chain;
/// <https://git-scm.com/docs/commit-graph#_chains>).
fn has_commit_graph(pool: &Path) -> bool {
    let info = pool.join("objects/info");
    info.join("commit-graph").exists() || info.join("commit-graphs").exists()
}

/// Rule 1: the fetcher writes no commit-graph into a pool, even one that
/// does not set `fetch.writeCommitGraph=false` itself while the user's
/// configuration sets it to `true`. A round's fetch, a keep's copy and a
/// lazy read each fetch a pack, and Git writes a commit-graph after every
/// fetch that does unless `-c fetch.writeCommitGraph=false` says otherwise.
#[tokio::test(flavor = "multi_thread")]
async fn the_fetcher_writes_no_commit_graph_into_a_pool_whatever_the_users_configuration() {
    let mut log = TestLog::new("the_fetcher_writes_no_commit_graph_into_a_pool");
    let fx = Fixture::new();
    fx.forge.git(&fx.pool, &["config", "--unset", "fetch.writeCommitGraph"]);
    let mut global = std::fs::read_to_string(&fx.forge.global).expect("global config");
    global.push_str("[fetch]\n\twriteCommitGraph = true\n");
    std::fs::write(&fx.forge.global, global).expect("global config");
    assert!(
        !has_commit_graph(&fx.pool),
        "the fixture starts without one"
    );
    let before = pool_state(&fx.forge, &fx.pool);
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    // Two rounds, the second fetching a pack the pool lacks.
    recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    fx.upstream.commit("graph-work");
    fx.upstream.push("main");
    let round = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("round: {round:?}"));
    assert_eq!(round.record.state, RemoteState::Ok, "{round:?}");
    // A keep copying a commit of the leaf's.
    std::fs::write(fx.leaf.join("graph.txt"), "graph\n").expect("write");
    fx.forge.git(&fx.leaf, &["add", "graph.txt"]);
    fx.forge.git(&fx.leaf, &["commit", "-q", "-m", "graph"]);
    let local = fx.forge.git(&fx.leaf, &["rev-parse", "HEAD"]);
    assert_eq!(
        fetcher
            .keep(ORG, &id, "badges", &local, "pr-9", Some(&fx.leaf))
            .await
            .expect("keep"),
        KeepOutcome::CopiedFromCheckout
    );
    // A lazy read fetching the blobs the blob-less pool lacks.
    let root_commit = fx.forge.git(
        &fx.upstream.bare,
        &["rev-list", "--max-parents=0", "refs/heads/main"],
    );
    let ids = fetcher
        .mirror_reader(ORG, &id)
        .expect("reader")
        .fetching_missing_objects(true)
        .patch_ids(&["diff-tree", "-p", "--root", &root_commit])
        .expect("patch id");
    assert_eq!(ids.len(), 1, "{ids:?}");
    assert!(
        !has_commit_graph(&fx.pool),
        "the fetcher wrote a commit-graph into the pool"
    );
    assert_eq!(pool_state(&fx.forge, &fx.pool), before);
}

/// `MirrorReader::patch_ids` never lets a diff run a program: not the
/// user's `diff.external`, not a textconv driver the user's attributes name,
/// and it refuses `--ext-diff` and `--textconv`, which would undo the
/// `--no-ext-diff --no-textconv` it passes first. Every porcelain command it
/// takes (`show`, `log -p`, `diff`) runs both by default
/// (<https://git-scm.com/docs/git-diff#Documentation/git-diff.txt---ext-diff>).
/// And the diff it reads is bounded.
#[tokio::test(flavor = "multi_thread")]
async fn patch_ids_run_no_diff_program_refuse_the_options_that_would_and_bound_the_diff() {
    let mut log = TestLog::new("patch_ids_run_no_external_diff_or_textconv");
    // A full pool, whose round fetches every object (amendment 35: a
    // blob-less pool's round is blob-less).
    let fx = Fixture::with_pool(PoolObjects::Full, |_| {});
    let marker = fx.root.join("diff-program-ran");
    let program = fx.root.join("diff-program.sh");
    common::script(
        &program,
        &format!(
            "#!/bin/sh\necho \"$@\" >> '{}'\ncat \"$1\" 2>/dev/null\nexit 0\n",
            marker.display()
        ),
    );
    let attributes = fx.root.join("attributes");
    std::fs::write(&attributes, "* diff=driven\n").expect("attributes");
    let mut global = std::fs::read_to_string(&fx.forge.global).expect("global config");
    global.push_str(&format!(
        "[diff]\n\texternal = {program}\n[diff \"driven\"]\n\ttextconv = {program}\n\
         [core]\n\tattributesFile = {attributes}\n",
        program = program.display(),
        attributes = attributes.display()
    ));
    std::fs::write(&fx.forge.global, global).expect("global config");
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    // A commit whose blob the full pool's round brings in, so no read below
    // needs a lazy fetch.
    let commit = fx.upstream.commit("driven-work");
    fx.upstream.push("main");
    let round = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    assert_eq!(round.record.state, RemoteState::Ok, "{round:?}");
    let parent = format!("{commit}^");
    let reader = fetcher.mirror_reader(ORG, &id).expect("reader");
    for args in [
        vec!["show", commit.as_str()],
        vec!["log", "-p", "-1", commit.as_str()],
        vec!["diff", parent.as_str(), commit.as_str()],
        vec!["show", "--text", commit.as_str()],
    ] {
        let ids = reader.patch_ids(&args).expect("patch id");
        log.record(format_args!("{args:?}: {ids:?}"));
        assert_eq!(ids.len(), 1, "{args:?}: {ids:?}");
    }
    assert!(
        !marker.exists(),
        "a diff program ran: {}",
        std::fs::read_to_string(&marker).unwrap_or_default()
    );
    for refused in ["--ext-diff", "--ext", "--textconv", "--textc"] {
        let error = reader.patch_ids(&["show", refused, &commit]).expect_err("refused");
        assert!(error.to_string().contains(refused), "{error:#}");
    }
    assert!(!marker.exists(), "a refused option ran nothing either");
    // A diff longer than the reader's limit is ended there and fails,
    // instead of being held in memory and piped into `patch-id` whole.
    let error = reader
        .clone()
        .with_patch_diff_limit(16)
        .patch_ids(&["show", &commit])
        .expect_err("past the limit");
    assert!(
        format!("{error:#}").contains("more than 16 bytes"),
        "{error:#}"
    );
}

/// The lines of the large file the changed-file tests commit upstream: large
/// enough that Git sends the changed version as a delta against the old one
/// rather than whole.
const LARGE_FILE_LINES: usize = 20_000;

/// The large file's content, with `changed` (when given) as line 10,000.
fn large_file(changed: Option<&str>) -> String {
    let mut text = String::new();
    for line in 1..=LARGE_FILE_LINES {
        match changed {
            Some(replacement) if line == 10_000 => text.push_str(replacement),
            _ => text.push_str(&format!(
                "line {line} of a file large enough to be sent as a delta"
            )),
        }
        text.push('\n');
    }
    text
}

/// Every file of `pool` but those under `objects/` and the fetcher's own
/// refs (`refs/agent-harbor/`, loose or in `packed-refs`): what a round may
/// not add, change or remove in a pool (rules 1, 2 and 5).
fn pool_files_outside_objects_and_ours(pool: &Path) -> BTreeMap<String, Vec<u8>> {
    files_under(pool)
        .into_iter()
        .filter(|(name, _)| {
            !name.starts_with("objects/") && !name.starts_with("refs/agent-harbor/")
        })
        .map(|(name, content)| {
            if name != "packed-refs" {
                return (name, content);
            }
            let kept: String = String::from_utf8_lossy(&content)
                .lines()
                .filter(|line| !line.contains(" refs/agent-harbor/"))
                .map(|line| format!("{line}\n"))
                .collect();
            (name, kept.into_bytes())
        })
        .collect()
}

/// Whether `pool` holds `object` itself (no lazy fetch).
fn holds_object(pool: &Path, object: &str) -> bool {
    Command::new(real_git())
        .arg("-C")
        .arg(pool)
        .args(["cat-file", "-e", object])
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .reliable_output()
        .expect("run git")
        .status
        .success()
}

/// What [`round_after_a_changed_file`] observed.
struct ChangedFileRound {
    /// The second round, after the upstream changed one line of the large
    /// file.
    round: Box<ah_local_db::RoundRecorded>,
    /// The model's tip of `main` after it.
    main: Option<String>,
    /// The upstream commit that changed the line.
    changed: String,
    /// Whether the pool holds the changed file's new blob after the round.
    holds_new_blob: bool,
}

/// The issue `issues/2026-11-22-a-pool-rounds-fetch-fails-on-a-delta-against-a-blob-a-blob-less-pool-lacks.org`:
/// a pool (filled as `objects` says) cloned when the upstream has a large
/// file; one round; then one line of the file changed upstream and a second
/// round. Asserts what holds whatever the pool's objects: across both
/// rounds, nothing in the pool but objects and the fetcher's refs changes,
/// its configuration byte for byte included.
async fn round_after_a_changed_file(objects: PoolObjects, name: &str) -> ChangedFileRound {
    let mut log = TestLog::new(name);
    let fx = Fixture::with_pool(objects, |upstream| {
        std::fs::write(upstream.work.join("large.txt"), large_file(None)).expect("write");
        common::git(&upstream.work, &["add", "large.txt"]);
        common::git(&upstream.work, &["commit", "-q", "-m", "large file"]);
        upstream.push("main");
    });
    let promisor_before = promisor_files(&fx.pool);
    log.record(format_args!(
        "{objects:?}: {} promisor packs",
        promisor_before.len()
    ));
    assert_eq!(
        !promisor_before.is_empty(),
        matches!(
            objects,
            PoolObjects::BlobLessWithoutFilterKey | PoolObjects::BlobLessWithFilterKey
        ),
        "the fixture's pool is what {objects:?} says"
    );
    // Taken before the first round, whose fetch is the pool's first by the
    // fetcher: a filter recorded then (a `--filter` on the command line in
    // a pool without the key) would otherwise be in the baseline.
    let config_before = std::fs::read(fx.pool.join("config")).expect("config");
    let files_before = pool_files_outside_objects_and_ours(&fx.pool);
    let state_before = pool_state(&fx.forge, &fx.pool);
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let first = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    assert_eq!(first.record.mirror_kind, MirrorKind::ReprobuildPool);

    std::fs::write(
        fx.upstream.work.join("large.txt"),
        large_file(Some("this one line changed")),
    )
    .expect("write");
    common::git(
        &fx.upstream.work,
        &["commit", "-q", "-a", "-m", "change one line"],
    );
    let changed = common::git(&fx.upstream.work, &["rev-parse", "HEAD"]);
    let new_blob = common::git(&fx.upstream.work, &["rev-parse", "HEAD:large.txt"]);
    fx.upstream.push("main");

    let round = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("second round: {round:?}"));
    let main = fetcher.branches(ORG, &id).await.expect("branches").get("main").cloned();
    let config_after = std::fs::read(fx.pool.join("config")).expect("config");
    assert!(
        config_after == config_before,
        "the pool's configuration is byte for byte as before the first round:\n\
         before:\n{}\nafter:\n{}",
        String::from_utf8_lossy(&config_before),
        String::from_utf8_lossy(&config_after)
    );
    assert_eq!(
        pool_files_outside_objects_and_ours(&fx.pool),
        files_before,
        "nothing but objects and the fetcher's refs changed in the pool"
    );
    assert_eq!(pool_state(&fx.forge, &fx.pool), state_before);
    if matches!(objects, PoolObjects::Full | PoolObjects::BlobLessUnmarked) {
        // No filtered fetch ran (Git writes a `*.promisor` file beside every
        // pack a filtered fetch of a promisor remote receives, the lazy
        // fetch of a missing delta base included): the pool's promisor
        // setup is as before.
        assert_eq!(
            promisor_files(&fx.pool),
            promisor_before,
            "a pool fetched unfiltered gained a promisor pack"
        );
    }
    ChangedFileRound {
        round,
        main,
        changed,
        holds_new_blob: holds_object(&fx.pool, &new_blob),
    }
}

/// Amendment 35 (rules 2, 5 and 7): in a blob-less pool configured as the
/// fleet's pools are, with `remote.origin.partialclonefilter=blob:none`, a
/// round after an upstream change to an existing file succeeds, fetches
/// blob-less, and writes nothing but objects and its refs.
#[tokio::test(flavor = "multi_thread")]
async fn a_round_in_a_blob_less_pool_with_its_filter_key_fetches_a_changed_file_blob_less() {
    let seen = round_after_a_changed_file(
        PoolObjects::BlobLessWithFilterKey,
        "a_round_in_a_blob_less_pool_with_its_filter_key",
    )
    .await;
    assert_eq!(seen.round.record.state, RemoteState::Ok, "{:?}", seen.round);
    assert_eq!(seen.main.as_deref(), Some(seen.changed.as_str()));
    assert!(!seen.holds_new_blob, "the round's fetch is blob-less");
}

/// Amendment 35, the issue's reproduction: a blob-less pool whose
/// `remote.origin.partialclonefilter` is gone (§3.1 sets none) but whose
/// promisor packs remain. The round declares the filter on its command line
/// instead of failing on "unresolved deltas left after unpacking", and
/// records it nowhere.
#[tokio::test(flavor = "multi_thread")]
async fn a_round_in_a_blob_less_pool_without_its_filter_key_fetches_a_changed_file_blob_less() {
    let seen = round_after_a_changed_file(
        PoolObjects::BlobLessWithoutFilterKey,
        "a_round_in_a_blob_less_pool_without_its_filter_key",
    )
    .await;
    assert_eq!(seen.round.record.state, RemoteState::Ok, "{:?}", seen.round);
    assert_eq!(seen.main.as_deref(), Some(seen.changed.as_str()));
    assert!(!seen.holds_new_blob, "the round's fetch is blob-less");
}

/// Amendment 35: a full pool (a promisor remote, but no promisor pack and no
/// filter) keeps the round's unfiltered fetch, which brings the changed
/// file's blob.
#[tokio::test(flavor = "multi_thread")]
async fn a_round_in_a_full_pool_fetches_a_changed_file_with_its_blob() {
    let seen = round_after_a_changed_file(
        PoolObjects::Full,
        "a_round_in_a_full_pool_fetches_a_changed_file_with_its_blob",
    )
    .await;
    assert_eq!(seen.round.record.state, RemoteState::Ok, "{:?}", seen.round);
    assert_eq!(seen.main.as_deref(), Some(seen.changed.as_str()));
    assert!(
        seen.holds_new_blob,
        "a full pool's fetch brings every object"
    );
}

/// The entries of `before` and `after` (two [`files_under`] listings) that
/// were added, removed or changed.
fn changed_files(
    before: &BTreeMap<String, Vec<u8>>,
    after: &BTreeMap<String, Vec<u8>>,
) -> Vec<String> {
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|name| before.get(*name) != after.get(*name))
        .cloned()
        .collect()
}

/// Rule 3's checks on the candidate entry itself (amended in stage 3): a
/// symbolic link at the slug is not followed, a repository whose Git
/// directory is the candidate but which is not bare (`core.bare=false`, as a
/// moved `.git` directory is) is not used, and neither is a directory that
/// holds a pool's `config` and `HEAD` and a `.git` file naming a bare pool
/// elsewhere (Git finds that pool, bare, but its Git directory is not the
/// candidate). Each would pass every other check: `remote.origin.url` has
/// the remote's canonical form and `extensions.partialClone` is `origin`.
/// Each remote gets a daemon-owned mirror, and nothing at the slug or behind
/// it changes.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_a_non_bare_repository_and_a_git_file_at_the_slug_are_not_used() {
    let mut log = TestLog::new("a_link_a_non_bare_repository_and_a_git_file_at_the_slug");
    let fx = Fixture::new();
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    // The control: the fixture's own pool passes the same checks.
    let widget = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let control = recorded(fetcher.run_round(ORG, &widget).await.expect("round"));
    assert_eq!(
        control.record.mirror_kind,
        MirrorKind::ReprobuildPool,
        "{control:?}"
    );

    const CASES: [&str; 3] = ["linked", "nonbare", "gitfile"];
    let mut _upstreams = Vec::new();
    for repo in CASES {
        let upstream = Remote::new(&fx.root, &format!("{repo}-upstream"));
        fx.forge.serve(repo, &upstream.bare);
        _upstreams.push(upstream);
    }
    let elsewhere = fx.root.join("elsewhere");
    let slug_dir = fx.clones.join("forge.test/acme");
    // A link at the slug to a pool elsewhere.
    let linked_target = make_pool(&fx.forge, &elsewhere, "linked", &Forge::url("linked"));
    std::os::unix::fs::symlink(&linked_target, slug_dir.join("linked.git")).expect("symlink");
    // A Git directory at the slug that is not bare.
    let nonbare = make_pool(&fx.forge, &fx.clones, "nonbare", &Forge::url("nonbare"));
    fx.forge.git(&nonbare, &["config", "core.bare", "false"]);
    // A directory with a pool's `config` and `HEAD` and a `.git` file.
    let gitfile_target = make_pool(&fx.forge, &elsewhere, "gitfile", &Forge::url("gitfile"));
    let gitfile = slug_dir.join("gitfile.git");
    std::fs::create_dir_all(&gitfile).expect("mkdir");
    for name in ["config", "HEAD"] {
        std::fs::copy(gitfile_target.join(name), gitfile.join(name)).expect("copy");
    }
    std::fs::write(
        gitfile.join(".git"),
        format!("gitdir: {}\n", gitfile_target.display()),
    )
    .expect(".git file");

    let watched = [&linked_target, &nonbare, &gitfile, &gitfile_target];
    let before: Vec<_> = watched.iter().map(|dir| files_under(dir)).collect();
    for repo in CASES {
        let checkout = fx.root.join(format!("ws-c/{repo}"));
        fx.forge.git(
            &fx.root,
            &[
                "clone",
                "-q",
                &Forge::url(repo),
                &checkout.display().to_string(),
            ],
        );
        let id = fetcher
            .register_checkout(ORG, &checkout, "origin", None, None)
            .await
            .expect("register")
            .remote_id;
        let round = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
        log.record(format_args!("{repo}: {round:?}"));
        assert_eq!(round.record.state, RemoteState::Ok, "{repo}: {round:?}");
        assert_eq!(
            round.record.mirror_kind,
            MirrorKind::Daemon,
            "{repo}: the candidate was used: {round:?}"
        );
        assert!(
            fx.daemon_mirror(&id).join("HEAD").is_file(),
            "{repo}: no daemon-owned mirror"
        );
    }
    for (dir, before) in watched.iter().zip(&before) {
        let changed = changed_files(before, &files_under(dir));
        assert!(changed.is_empty(), "{} changed: {changed:?}", dir.display());
    }
}

/// Rule 3: a pool the daemon's user does not own is not used, even when it
/// passes every other check. The pool's owner is read from the file system
/// (the test's user); the location judges it as another user would (the
/// module documentation's stand-in). The remote gets a daemon-owned mirror
/// and the pool is unchanged.
#[tokio::test(flavor = "multi_thread")]
async fn a_pool_another_user_owns_is_not_used() {
    use std::os::unix::fs::MetadataExt as _;
    let mut log = TestLog::new("a_pool_another_user_owns_is_not_used");
    let fx = Fixture::new();
    // SAFETY: `geteuid` has no preconditions and cannot fail.
    let euid = unsafe { libc::geteuid() };
    let owner = std::fs::symlink_metadata(&fx.pool).expect("pool").uid();
    assert_eq!(owner, euid, "the fixture's pool is the test user's");
    let before = files_under(&fx.pool);
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher_in(db, Duration::from_secs(30), &fx.root, |location| {
        location.judging_ownership_as(euid.wrapping_add(1))
    });
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let round = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("round: {round:?}"));
    assert_eq!(round.record.state, RemoteState::Ok, "{round:?}");
    assert_eq!(
        round.record.mirror_kind,
        MirrorKind::Daemon,
        "a pool another user owns was used: {round:?}"
    );
    assert!(fx.daemon_mirror(&id).join("HEAD").is_file());
    let changed = changed_files(&before, &files_under(&fx.pool));
    assert!(changed.is_empty(), "the pool changed: {changed:?}");
}

/// A second organization of the daemon.
const ORG_B: &str = "org-b";

/// Rules 2 and 8 (amendments 17 and 21): two organizations of one daemon and
/// another daemon's fetcher (its own state directory, so its own fetcher id)
/// all use one pool, which also holds another tool's refs under
/// `refs/agent-harbor/` and elsewhere. The three namespaces are distinct
/// (`refs/agent-harbor/rsf/<fetcher-id>/<org>`), and retention of one
/// organization's remote deletes exactly that organization's refs of this
/// fetcher: every other ref of the pool, the other organization's and the
/// other fetcher's included, is as before, and the other organization's
/// rounds go on.
#[tokio::test(flavor = "multi_thread")]
async fn retention_in_a_shared_pool_deletes_only_its_own_organizations_refs() {
    let mut log = TestLog::new("retention_in_a_shared_pool_deletes_only_its_own_refs");
    let fx = Fixture::new();
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let other_state = fx.root.join("other-daemon");
    std::fs::create_dir_all(&other_state).expect("other state");
    let other_db = database(&other_state).await;
    let foreign = fx.fetcher_in(
        other_db,
        Duration::from_secs(30),
        &other_state,
        |location| location,
    );
    let main = fx.upstream.tip("main");

    let mut namespaces = BTreeMap::new();
    let mut remote_id = String::new();
    for (name, who, org) in [
        ("ours, org-a", &fetcher, ORG),
        ("ours, org-b", &fetcher, ORG_B),
        ("foreign, org-a", &foreign, ORG),
    ] {
        let id = who
            .register_checkout(org, &fx.leaf, "origin", None, None)
            .await
            .expect("register")
            .remote_id;
        let round = recorded(who.run_round(org, &id).await.expect("round"));
        log.record(format_args!("{name}: {round:?}"));
        assert_eq!(round.record.state, RemoteState::Ok, "{name}: {round:?}");
        assert_eq!(
            round.record.mirror_kind,
            MirrorKind::ReprobuildPool,
            "{name}"
        );
        assert_eq!(
            who.keep(org, &id, "badges", &main, "pr-1", None).await.expect("keep"),
            KeepOutcome::Pinned,
            "{name}"
        );
        let mirror = who.mirror(org, &id).expect("mirror");
        assert_eq!(mirror.path, fx.pool, "{name}");
        namespaces.insert(name, mirror.namespace);
        remote_id = id;
    }
    log.record(format_args!("namespaces: {namespaces:?}"));
    let ours_a = namespaces["ours, org-a"].clone();
    let ours_b = namespaces["ours, org-b"].clone();
    let foreign_a = namespaces["foreign, org-a"].clone();
    assert_eq!(
        namespaces.values().collect::<BTreeSet<_>>().len(),
        3,
        "the namespaces are distinct: {namespaces:?}"
    );
    assert!(ours_a.ends_with(&format!("/{ORG}")), "{ours_a}");
    assert!(ours_b.ends_with(&format!("/{ORG_B}")), "{ours_b}");
    assert_eq!(
        ours_a.rsplit_once('/').map(|(fetcher, _)| fetcher),
        ours_b.rsplit_once('/').map(|(fetcher, _)| fetcher),
        "one fetcher id for both organizations"
    );
    for namespace in namespaces.values() {
        for reference in [
            format!("{namespace}/heads/main"),
            format!("{namespace}/keep/badges/{main}"),
        ] {
            assert_eq!(
                fx.forge.git(&fx.pool, &["rev-parse", &reference]),
                main,
                "{reference}"
            );
        }
    }
    // Another tool's refs, one of them under `refs/agent-harbor/`.
    for reference in ["refs/other-tool/pin", "refs/agent-harbor/notes/pin"] {
        fx.forge.git(&fx.pool, &["update-ref", reference, &main]);
    }

    let all_refs = || {
        fx.forge
            .git(
                &fx.pool,
                &["for-each-ref", "--format=%(objectname) %(refname)"],
            )
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let in_ours_a = |line: &String| {
        line.split_once(' ')
            .is_some_and(|(_, name)| name.starts_with(&format!("{ours_a}/")))
    };
    let others_before: Vec<String> = all_refs().into_iter().filter(|l| !in_ours_a(l)).collect();
    assert!(
        others_before.iter().any(|line| line.contains(&format!(" {ours_b}/")))
            && others_before.iter().any(|line| line.contains(&format!(" {foreign_a}/"))),
        "{others_before:#?}"
    );

    let retired = fetcher
        .retire_unused(ORG, &BTreeSet::new(), Duration::ZERO)
        .await
        .expect("retire");
    assert_eq!(retired, vec![remote_id.clone()]);
    let after = all_refs();
    log.record(format_args!("refs after retention: {after:#?}"));
    assert!(
        !after.iter().any(in_ours_a),
        "org-a's refs of this fetcher are gone: {after:#?}"
    );
    assert_eq!(
        after, others_before,
        "every other ref of the pool is as before"
    );
    assert!(fetcher.remote(ORG, &remote_id).await.expect("remote").is_none());
    assert!(fetcher.remote(ORG_B, &remote_id).await.expect("remote").is_some());
    assert!(foreign.remote(ORG, &remote_id).await.expect("remote").is_some());
    // org-b goes on in the same pool.
    fx.upstream.commit("after-retention");
    fx.upstream.push("main");
    let round = recorded(fetcher.run_round(ORG_B, &remote_id).await.expect("round"));
    assert_eq!(round.record.state, RemoteState::Ok, "{round:?}");
    assert_eq!(
        fetcher.branches(ORG_B, &remote_id).await.expect("branches").get("main"),
        Some(&fx.upstream.tip("main"))
    );
}

/// Rule 5: a round's fetch runs with `GIT_NO_LAZY_FETCH=1`, the guard for a
/// pool that lacks blobs with nothing in it saying so
/// ([`PoolObjects::BlobLessUnmarked`]), which `pool_is_blob_less` takes for
/// a full one. The upstream's change to an existing file is then answered
/// with a thin pack whose delta base the pool lacks. Without the variable
/// Git fetches that base lazily with `--filter=blob:none`, which records
/// `remote.origin.partialclonefilter` in the pool's configuration and adds a
/// promisor pack (reproduced by hand on Git 2.54.0); with it, the round fails
/// and the pool's configuration and promisor setup are unchanged
/// ([`round_after_a_changed_file`] asserts both).
#[tokio::test(flavor = "multi_thread")]
async fn a_round_in_a_pool_that_lacks_blobs_unmarked_fails_without_recording_a_filter() {
    let seen = round_after_a_changed_file(
        PoolObjects::BlobLessUnmarked,
        "a_round_in_a_pool_that_lacks_blobs_unmarked",
    )
    .await;
    assert_ne!(seen.round.record.state, RemoteState::Ok, "{:?}", seen.round);
    assert_ne!(seen.main.as_deref(), Some(seen.changed.as_str()));
    assert!(!seen.holds_new_blob);
}

/// Rule 5 (O_NOFOLLOW): a symbolic link at `<pool>.repro-lock` is not
/// Reprobuild's lock (Reprobuild creates a regular file) and is not
/// followed: the round that needs the lock fails, nothing is created at the
/// link's target, nothing is written in the pool, and the link stays.
#[tokio::test(flavor = "multi_thread")]
async fn a_link_at_the_pools_lock_file_is_not_followed() {
    let mut log = TestLog::new("a_link_at_the_pools_lock_file_is_not_followed");
    let fx = Fixture::new();
    let lock = ah_repository_fetcher::reprobuild::pool_lock_path(&fx.pool);
    let target = fx.root.join("lock-target");
    std::os::unix::fs::symlink(&target, &lock).expect("symlink");
    let refs_before = fx.forge.git(&fx.pool, &["for-each-ref"]);
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(2));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    // The first round must fetch (the namespace is empty), so it locks.
    let error = fetcher.run_round(ORG, &id).await.expect_err("the round fails");
    log.record(format_args!("round: {error:#}"));
    assert!(format!("{error:#}").contains("repro-lock"), "{error:#}");
    assert!(
        std::fs::symlink_metadata(&target).is_err(),
        "the link was followed"
    );
    assert!(
        std::fs::symlink_metadata(&lock).expect("lock").file_type().is_symlink(),
        "the link stays"
    );
    assert_eq!(fx.forge.git(&fx.pool, &["for-each-ref"]), refs_before);
}

// The keep copy (`specs/Repository-State-Fetcher.md` § "Reading and
// subscribing", the keep paragraph;
// `issues/2026-11-24-a-keeps-copy-into-a-blob-less-mirror-fails-on-a-delta-against-a-blob-it-lacks.org`).

/// The fixture's `prepare`: the upstream's `main` gains [`large_file`], so a
/// later one-line change to it is sent as a delta against the old blob,
/// which a blob-less mirror lacks.
fn add_large_file(upstream: &Remote) {
    std::fs::write(upstream.work.join("large.txt"), large_file(None)).expect("write");
    common::git(&upstream.work, &["add", "large.txt"]);
    common::git(&upstream.work, &["commit", "-q", "-m", "large file"]);
    upstream.push("main");
}

/// Commit, in `checkout` (through `git`), a change of one line of the large
/// file; answer the commit and the file's new blob.
fn change_one_line(
    git: impl Fn(&Path, &[&str]) -> String,
    checkout: &Path,
    line: &str,
) -> (String, String) {
    std::fs::write(checkout.join("large.txt"), large_file(Some(line))).expect("write");
    git(checkout, &["commit", "-q", "-a", "-m", line]);
    (
        git(checkout, &["rev-parse", "HEAD"]),
        git(checkout, &["rev-parse", "HEAD:large.txt"]),
    )
}

/// Make the upstream unreachable: its bare repository is renamed, so every
/// URL that leads to it (the forge URL through the test's `insteadOf`, and
/// its path) names nothing. No test contacts a real host.
fn cut_off_the_upstream(fx: &Fixture) {
    std::fs::rename(&fx.upstream.bare, fx.upstream.bare.with_extension("gone"))
        .expect("rename the upstream");
}

/// Whether `repo` holds `commit` and its whole closure, Git's own way of
/// telling: `rev-list --objects` over every object the commit reaches, with
/// no lazy fetch, where a blob-less mirror may lack only the objects its
/// promisor remote promised (`--missing=allow-promisor`,
/// <https://git-scm.com/docs/git-rev-list#Documentation/git-rev-list.txt---missingltmissing-actiongt>).
/// The commit itself is checked first: `rev-list` passes over a missing
/// commit named on its command line under that option (measured on Git
/// 2.54.0).
fn holds_closure(repo: &Path, commit: &str) -> bool {
    holds_object(repo, &format!("{commit}^{{commit}}"))
        && Command::new(real_git())
            .arg("-C")
            .arg(repo)
            .args([
                "rev-list",
                "--quiet",
                "--objects",
                "--missing=allow-promisor",
                commit,
            ])
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .reliable_output()
            .expect("run git")
            .status
            .success()
}

/// The files of `repo`'s `objects/pack` with `extension`.
fn pack_files_with(repo: &Path, extension: &str) -> BTreeSet<String> {
    std::fs::read_dir(repo.join("objects/pack"))
        .expect("packs")
        .flatten()
        .filter_map(|entry| entry.file_name().to_str().map(str::to_string))
        .filter(|name| name.ends_with(extension))
        .collect()
}

/// What a keep may change in a pool: objects and the fetcher's refs only
/// (rules 1, 2 and 7). Taken before a keep, compared after it.
struct PoolSnapshot {
    config: Vec<u8>,
    files: BTreeMap<String, Vec<u8>>,
    state: PoolState,
}

impl PoolSnapshot {
    fn take(fx: &Fixture) -> Self {
        Self {
            config: std::fs::read(fx.pool.join("config")).expect("config"),
            files: pool_files_outside_objects_and_ours(&fx.pool),
            state: pool_state(&fx.forge, &fx.pool),
        }
    }

    fn assert_unchanged(&self, fx: &Fixture) {
        let config = std::fs::read(fx.pool.join("config")).expect("config");
        assert!(
            config == self.config,
            "the pool's configuration is byte for byte as before:\nbefore:\n{}\nafter:\n{}",
            String::from_utf8_lossy(&self.config),
            String::from_utf8_lossy(&config)
        );
        assert_eq!(
            pool_files_outside_objects_and_ours(&fx.pool),
            self.files,
            "nothing but objects and the fetcher's refs changed in the pool"
        );
        assert_eq!(pool_state(&fx.forge, &fx.pool), self.state);
        assert!(
            pack_files_with(&fx.pool, ".keep").is_empty(),
            "no pack is locked against Reprobuild's repacking"
        );
    }
}

/// The keep copy, step 1 (decided 2026-11-29): the issue's reproduction. A
/// one-line change to a large file, committed in a full checkout, is kept
/// into a blob-less pool (configured as the fleet's are) and into a
/// blob-less daemon-owned mirror, with the upstream unreachable. The copy is
/// a pack that is not thin, so no delta is based on the old blob the mirrors
/// lack: it succeeds from the checkout alone, brings the new blob and the
/// commit's whole closure, and writes nothing to the pool but objects and
/// the fetcher's refs (no staging ref, no `.keep` file). Before the fix the
/// thin copy failed with "unresolved deltas left after unpacking".
#[tokio::test(flavor = "multi_thread")]
async fn keep_copies_a_commit_that_changes_a_file_into_a_blob_less_mirror_without_the_network() {
    let mut log = TestLog::new("keep_copies_a_commit_that_changes_a_file_into_a_blob_less_mirror");
    let fx = Fixture::with_pool(PoolObjects::BlobLessWithFilterKey, add_large_file);
    // A checkout naming the upstream by its path: a local-path remote gets a
    // daemon-owned mirror (rule 3), blob-less (`MirrorFilter::BlobNone`).
    let by_path = fx.upstream.clone_to(&fx.root.join("by-path/widget"));
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let pooled = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register the leaf")
        .remote_id;
    let owned = fetcher
        .register_checkout(ORG, &by_path, "origin", None, None)
        .await
        .expect("register the path checkout")
        .remote_id;
    let first = recorded(fetcher.run_round(ORG, &pooled).await.expect("round"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    assert_eq!(first.record.mirror_kind, MirrorKind::ReprobuildPool);
    let first = recorded(fetcher.run_round(ORG, &owned).await.expect("round"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    assert_eq!(first.record.mirror_kind, MirrorKind::Daemon);
    let pool = fetcher.mirror(ORG, &pooled).expect("pool");
    let daemon = fetcher.mirror(ORG, &owned).expect("daemon-owned mirror");
    assert_eq!(pool.path, fx.pool);
    assert_eq!(daemon.path, fx.daemon_mirror(&owned));
    let old_blob = common::git(&fx.upstream.work, &["rev-parse", "HEAD:large.txt"]);
    for mirror in [&pool.path, &daemon.path] {
        assert!(
            !holds_object(mirror, &old_blob),
            "{} is blob-less: it lacks the large file's blob",
            mirror.display()
        );
    }

    let (in_leaf, leaf_blob) = change_one_line(
        |dir, args| fx.forge.git(dir, args),
        &fx.leaf,
        "changed in the leaf",
    );
    let (in_path, path_blob) = change_one_line(common::git, &by_path, "changed by path");
    cut_off_the_upstream(&fx);
    let offline = recorded(fetcher.run_round(ORG, &pooled).await.expect("round"));
    log.record(format_args!("round without the upstream: {offline:?}"));
    assert_ne!(
        offline.record.state,
        RemoteState::Ok,
        "the upstream is unreachable"
    );

    let before = PoolSnapshot::take(&fx);
    let kept = fetcher.keep(ORG, &pooled, "badges", &in_leaf, "pr-1", Some(&fx.leaf)).await;
    log.record(format_args!("keep into the pool: {kept:?}"));
    assert_eq!(
        kept.expect("keep into the pool"),
        KeepOutcome::CopiedFromCheckout
    );
    let kept = fetcher.keep(ORG, &owned, "badges", &in_path, "pr-2", Some(&by_path)).await;
    log.record(format_args!("keep into the daemon-owned mirror: {kept:?}"));
    assert_eq!(
        kept.expect("keep into the daemon-owned mirror"),
        KeepOutcome::CopiedFromCheckout
    );

    for (mirror, commit, blob) in [
        (&pool, &in_leaf, &leaf_blob),
        (&daemon, &in_path, &path_blob),
    ] {
        let pin = format!("{}/keep/badges/{commit}", mirror.namespace);
        assert_eq!(fx.forge.git(&mirror.path, &["rev-parse", &pin]), **commit);
        assert!(
            holds_object(&mirror.path, blob),
            "{}: the new blob came from the checkout",
            mirror.path.display()
        );
        assert!(
            holds_closure(&mirror.path, commit),
            "{}: the kept commit's closure is complete",
            mirror.path.display()
        );
        assert!(
            !fx.forge
                .git(&mirror.path, &["for-each-ref", "--format=%(refname)"])
                .contains("/staging/"),
            "no staging ref is left"
        );
        assert!(pack_files_with(&mirror.path, ".keep").is_empty());
    }
    before.assert_unchanged(&fx);
}

/// The keep copy, step 2 (decided 2026-11-29): the checkout cannot supply
/// the commit's contents. It is a blob-less clone that fetched a pull
/// request's head (a ref no round fetches, as forges keep them under
/// `refs/pull/<n>/head`): it holds the commit and its trees, but not the
/// changed file's new blob, which its own promisor remote promised, and its
/// `upload-pack` runs without lazy fetch. The copy from it fails, and only
/// then does the keep fetch the commit from the pool's promisor `origin`,
/// blob-less, with `remote.origin.partialclonefilter=blob:none` declared on
/// that fetch's command line, as a round of a blob-less pool does. The pool
/// (one whose configuration sets no filter, §3.1) gains the commit and its
/// trees and not the blob, which stays promised; its configuration is byte
/// for byte as before (a filter recorded there would make every later
/// Reprobuild refresh blob-less), and the checkout gains nothing.
#[tokio::test(flavor = "multi_thread")]
async fn keep_fetches_only_what_the_checkout_cannot_supply() {
    let mut log = TestLog::new("keep_fetches_only_what_the_checkout_cannot_supply");
    let fx = Fixture::with_pool(PoolObjects::BlobLessWithoutFilterKey, add_large_file);
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let first = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    let pool = fetcher.mirror(ORG, &id).expect("pool");

    // The pull request's head, on the upstream only under refs/pull/1/head.
    common::git(&fx.upstream.work, &["checkout", "-q", "-b", "pr"]);
    let (head, new_blob) =
        change_one_line(common::git, &fx.upstream.work, "changed in a pull request");
    common::git(
        &fx.upstream.work,
        &[
            "push",
            "-q",
            &fx.upstream.bare.display().to_string(),
            "pr:refs/pull/1/head",
        ],
    );
    common::git(&fx.upstream.work, &["checkout", "-q", "main"]);
    let checkout = fx.root.join("blob-less/widget");
    std::fs::create_dir_all(checkout.parent().expect("parent")).expect("mkdir");
    fx.forge.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--no-checkout",
            "--filter=blob:none",
            &Forge::url("widget"),
            &checkout.display().to_string(),
        ],
    );
    fx.forge.git(
        &checkout,
        &["fetch", "-q", "origin", "+refs/pull/1/head:refs/heads/pr"],
    );
    assert!(holds_object(&checkout, &head));
    assert!(
        !holds_object(&checkout, &new_blob),
        "the checkout lacks the changed file's blob"
    );
    assert!(
        !holds_object(&pool.path, &head),
        "no round fetched the head"
    );

    let before = PoolSnapshot::take(&fx);
    let kept = fetcher.keep(ORG, &id, "badges", &head, "pr-1", Some(&checkout)).await;
    log.record(format_args!("keep: {kept:?}"));
    assert_eq!(kept.expect("keep"), KeepOutcome::CompletedFromUpstream);
    let pin = format!("{}/keep/badges/{head}", pool.namespace);
    assert_eq!(fx.forge.git(&fx.pool, &["rev-parse", &pin]), head);
    assert!(holds_closure(&fx.pool, &head), "the closure is complete");
    assert!(
        !holds_object(&fx.pool, &new_blob),
        "the upstream sent the commit and its trees, blob-less"
    );
    assert!(
        !holds_object(&checkout, &new_blob),
        "the keep only reads the checkout"
    );
    before.assert_unchanged(&fx);
}

/// The keep copy's partial-commit defect (decided 2026-11-29). A keep before
/// the fix copied with a thin pack; when it failed on the delta,
/// `unpack-objects` had already written the commit object, so the mirror
/// held the commit without its new blob, and the next keep of the commit
/// took it as held and pinned it. Reproduced here by running that copy
/// itself in the pool (it fails as the issue records). The commit is only
/// in the leaf. A keep naming no checkout then fails and pins nothing; a
/// keep naming the leaf copies the commit again and pins it with its whole
/// closure.
#[tokio::test(flavor = "multi_thread")]
async fn a_commit_a_failed_copy_left_loose_is_not_kept() {
    let mut log = TestLog::new("a_commit_a_failed_copy_left_loose_is_not_kept");
    let fx = Fixture::with_pool(PoolObjects::BlobLessWithFilterKey, add_large_file);
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let first = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    let pool = fetcher.mirror(ORG, &id).expect("pool");
    let (local, new_blob) = change_one_line(
        |dir, args| fx.forge.git(dir, args),
        &fx.leaf,
        "changed in the leaf",
    );

    // The copy a keep made before the fix.
    let failed = Command::new(real_git())
        .arg("-C")
        .arg(&fx.pool)
        .args([
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--no-auto-gc",
            "--refmap=",
            "--",
            &fx.leaf.display().to_string(),
            &format!("+refs/heads/main:{}/staging/badges/{local}", pool.namespace),
        ])
        .env("GIT_CONFIG_GLOBAL", &fx.forge.global)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .reliable_output()
        .expect("run git");
    log.record(format_args!(
        "the thin copy: {} {}",
        failed.status,
        String::from_utf8_lossy(&failed.stderr)
    ));
    assert!(!failed.status.success(), "the thin copy fails on the delta");
    assert!(
        holds_object(&fx.pool, &local),
        "the failed copy left the commit object"
    );
    assert!(!holds_object(&fx.pool, &new_blob));
    assert!(!holds_closure(&fx.pool, &local));

    let pin = format!("{}/keep/badges/{local}", pool.namespace);
    let without = fetcher.keep(ORG, &id, "badges", &local, "pr-1", None).await;
    log.record(format_args!("keep naming no checkout: {without:?}"));
    assert!(
        without.is_err(),
        "a commit whose closure is incomplete is not held: {without:?}"
    );
    assert!(
        !fx.forge.git(&fx.pool, &["for-each-ref", "--format=%(refname)"]).contains(&pin),
        "nothing is pinned"
    );

    let with = fetcher.keep(ORG, &id, "badges", &local, "pr-1", Some(&fx.leaf)).await;
    log.record(format_args!("keep naming the leaf: {with:?}"));
    assert_eq!(with.expect("keep"), KeepOutcome::CopiedFromCheckout);
    assert_eq!(fx.forge.git(&fx.pool, &["rev-parse", &pin]), local);
    assert!(holds_object(&fx.pool, &new_blob));
    assert!(holds_closure(&fx.pool, &local));
}

/// The keep copy, step 3 (decided 2026-11-29): the result is verified, not
/// assumed. A shallow checkout (a `--depth=1` fetch of a pull request's
/// head) gives a complete pack that holds the head without the commits
/// before it, and Git takes that pack without complaint (measured on Git
/// 2.54.0; nothing is written to the pool's `shallow` file). The keep finds
/// the closure incomplete and completes it from the upstream; with the
/// upstream unreachable, a second such head is not pinned.
#[tokio::test(flavor = "multi_thread")]
async fn a_copy_from_a_shallow_checkout_is_completed_from_the_upstream_or_not_kept() {
    let mut log = TestLog::new("a_copy_from_a_shallow_checkout_is_completed_from_the_upstream");
    let fx = Fixture::with_pool(PoolObjects::BlobLessWithFilterKey, |_| {});
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let first = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    assert_eq!(first.record.state, RemoteState::Ok, "{first:?}");
    let pool = fetcher.mirror(ORG, &id).expect("pool");

    // Two pull requests of two commits each, on the upstream only under
    // refs/pull/<n>/head.
    let bare = fx.upstream.bare.display().to_string();
    let mut heads = Vec::new();
    for (number, files) in [(1, ["pr1-a", "pr1-b"]), (2, ["pr2-a", "pr2-b"])] {
        common::git(
            &fx.upstream.work,
            &["checkout", "-q", "-b", &format!("pr{number}"), "main"],
        );
        let mut head = String::new();
        for file in files {
            head = fx.upstream.commit(file);
        }
        common::git(
            &fx.upstream.work,
            &[
                "push",
                "-q",
                &bare,
                &format!("pr{number}:refs/pull/{number}/head"),
            ],
        );
        heads.push(head);
    }
    common::git(&fx.upstream.work, &["checkout", "-q", "main"]);
    let shallow = fx.root.join("shallow/widget");
    std::fs::create_dir_all(shallow.parent().expect("parent")).expect("mkdir");
    fx.forge.git(
        &fx.root,
        &[
            "clone",
            "-q",
            "--depth=1",
            &Forge::url("widget"),
            &shallow.display().to_string(),
        ],
    );
    for number in [1, 2] {
        fx.forge.git(
            &shallow,
            &[
                "fetch",
                "-q",
                "--depth=1",
                "origin",
                &format!("+refs/pull/{number}/head:refs/heads/pr{number}"),
            ],
        );
    }

    let before = PoolSnapshot::take(&fx);
    let kept = fetcher.keep(ORG, &id, "badges", &heads[0], "pr-1", Some(&shallow)).await;
    log.record(format_args!("keep with the upstream: {kept:?}"));
    assert_eq!(kept.expect("keep"), KeepOutcome::CompletedFromUpstream);
    assert!(holds_closure(&fx.pool, &heads[0]));
    assert!(!fx.pool.join("shallow").exists(), "the pool stays complete");

    cut_off_the_upstream(&fx);
    let kept = fetcher.keep(ORG, &id, "badges", &heads[1], "pr-2", Some(&shallow)).await;
    log.record(format_args!("keep without the upstream: {kept:?}"));
    assert!(
        kept.is_err(),
        "an incomplete closure is not pinned: {kept:?}"
    );
    let refs = fx.forge.git(&fx.pool, &["for-each-ref", "--format=%(refname)"]);
    assert!(refs.contains(&format!("{}/keep/badges/{}", pool.namespace, heads[0])));
    assert!(!refs.contains(&heads[1]), "{refs}");
    assert!(!fx.pool.join("shallow").exists(), "the pool stays complete");
    before.assert_unchanged(&fx);
}

/// Retention leaves alone a remote the set keeps whose mirror is the pool
/// it was recorded at (§ "Reprobuild clone-cache mode", rule 8, "Leaving a
/// pool": only a remote that left the set, or whose fetcher stopped using
/// the pool, loses its refs): with a retention of zero, run twice in a row
/// with no round in between, nothing is answered as retired, and the
/// remote's refs in the pool (its branch and its kept commit) and its model
/// are as before.
#[tokio::test(flavor = "multi_thread")]
async fn retention_never_retires_a_kept_remote_in_its_pool_however_often_it_runs() {
    let mut log = TestLog::new("retention_never_retires_a_kept_remote_in_its_pool");
    let fx = Fixture::new();
    let db = database(&fx.root).await;
    let fetcher = fx.fetcher(Arc::clone(&db), Duration::from_secs(30));
    let main = fx.upstream.tip("main");
    let id = fetcher
        .register_checkout(ORG, &fx.leaf, "origin", None, None)
        .await
        .expect("register")
        .remote_id;
    let round = recorded(fetcher.run_round(ORG, &id).await.expect("round"));
    log.record(format_args!("round: {round:?}"));
    assert_eq!(round.record.state, RemoteState::Ok, "{round:?}");
    assert_eq!(round.record.mirror_kind, MirrorKind::ReprobuildPool);
    assert_eq!(
        fetcher.keep(ORG, &id, "badges", &main, "pr-1", None).await.expect("keep"),
        KeepOutcome::Pinned
    );
    let mirror = fetcher.mirror(ORG, &id).expect("mirror");
    assert_eq!(mirror.path, fx.pool);
    let ours = || {
        fx.forge.git(
            &fx.pool,
            &[
                "for-each-ref",
                "--format=%(objectname) %(refname)",
                &mirror.namespace,
            ],
        )
    };
    let before = ours();
    log.record(format_args!("our refs:\n{before}"));
    assert!(
        before.contains(&format!("{main} {}/heads/main", mirror.namespace))
            && before.contains(&format!("{main} {}/keep/badges/{main}", mirror.namespace)),
        "{before}"
    );

    let keep = BTreeSet::from([id.clone()]);
    for pass in ["first", "second"] {
        let retired = fetcher.retire_unused(ORG, &keep, Duration::ZERO).await.expect("retire");
        log.record(format_args!("{pass} retention: {retired:?}"));
        assert!(retired.is_empty(), "{pass}: {retired:?}");
        assert_eq!(ours(), before, "{pass}: the kept remote's refs");
    }
    assert!(fetcher.remote(ORG, &id).await.expect("remote").is_some());
}
