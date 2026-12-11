// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The plain Git adapter's Git operations against real repositories
//! (`specs/Workspace-Repositories.md` § "Plain Git adapter", "Tracked
//! branches"):
//!
//! - which arguments the `git` module refuses before Git runs, and which
//!   strings are full object IDs;
//! - what `git::fetch_pin` resolves (refs and full commit IDs, also from a
//!   remote that serves only the commits it advertises) and what it refuses;
//! - which branches `default_track` follows;
//! - `resolve` with a configured membership path, and `materialize`, whose
//!   destination must already exist.
//!
//! Each test pins a documented behaviour that a `cargo mutants` pass over the
//! crate left unpinned; the commit that added a test names the mutants it
//! kills.
//!
//! # Mocks
//!
//! None. The repositories are real, built by the system `git` in a scratch
//! directory, and the adapter's own `git` commands run against them as
//! against any local remote.

mod support;

use ah_git_materializer::git::{
    clone_at, fetch_pin, is_full_object_id, remote_has_branch, remote_head_branch,
};
use ah_git_materializer::membership::DEFAULT_MEMBERSHIP_PATH;
use ah_git_materializer::{GitMaterializer, NAME, SnapshotData, cache_repo, default_track};
use ah_process_output::ReliableOutput as _;
use ah_project_materializer::adapter::ProjectMaterializerAdapter;
use ah_project_materializer::protocol::{
    DependencyLink, EVIDENCE_GIT_HEAD, ErrorCode, MaterializeParams, MaterializedRepository,
    PlanParams, ResolutionSnapshot, ResolveParams, SourceSpec,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use support::TestLog;

/// The directory of these tests' logs.
const SUITE: &str = "plain-git-operations";

/// Variables that would point the fixture's `git` at another repository (a
/// test run from a Git hook inherits them).
const REDIRECTING_VARIABLES: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
];

/// A scratch directory of Git repositories, built by the system `git` under
/// an isolated configuration (no system or global file, a fixed identity, no
/// signing), so the developer's own settings cannot change what is built.
struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    fn new() -> Self {
        assert!(ah_repo::test_helpers::git_available(), "git is required");
        let dir = tempfile::TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("scratch");
        std::fs::write(dir.path().join("gitconfig"), "").expect("git configuration");
        Self { dir }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    /// `git -C dir args…` under the isolated configuration.
    fn run(&self, dir: &Path, args: &[&str]) -> std::process::Output {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(["-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.path("gitconfig"))
            .stdin(Stdio::null());
        for variable in REDIRECTING_VARIABLES {
            command.env_remove(variable);
        }
        command.reliable_output().expect("run git")
    }

    /// `git -C dir args…`, which must succeed; its trimmed stdout.
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = self.run(dir, args);
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// A new repository `name` with a working tree (a remote, as far as the
    /// adapter knows), whose `main` has one commit per entry of `commits`,
    /// each writing the given files. Returns its path and the commits, oldest
    /// first.
    fn repository(&self, name: &str, commits: &[&[(&str, &str)]]) -> (PathBuf, Vec<String>) {
        let dir = self.path(name);
        std::fs::create_dir_all(&dir).expect("repository directory");
        self.git(&dir, &["init", "--quiet"]);
        let mut ids = Vec::new();
        for (index, files) in commits.iter().enumerate() {
            for (path, content) in *files {
                let file = dir.join(path);
                std::fs::create_dir_all(file.parent().expect("parent")).expect("directory");
                std::fs::write(&file, content).expect("file");
            }
            self.git(&dir, &["add", "--all"]);
            self.git(
                &dir,
                &["commit", "--quiet", "-m", &format!("commit {index}")],
            );
            ids.push(self.git(&dir, &["rev-parse", "HEAD"]));
        }
        (dir, ids)
    }
}

/// A full object ID is exactly 40 (SHA-1) or 64 (SHA-256) lowercase
/// hexadecimal digits. An abbreviation, an uppercase or non-hexadecimal
/// digit, or any other length is not one: it names a ref to Git, not an
/// object.
/// @tag materializer
/// @tag plain-git
#[test]
fn full_object_ids_are_exactly_40_or_64_lowercase_hex_digits() {
    let mut log = TestLog::new(
        SUITE,
        "full_object_ids_are_exactly_40_or_64_lowercase_hex_digits",
    );
    let sha1 = "0123456789abcdef0123456789abcdef01234567";
    let sha256 = "0123456789abcdef".repeat(4);
    for id in [sha1, sha256.as_str()] {
        log.line(format!("{id}: {}", is_full_object_id(id)));
        assert!(is_full_object_id(id), "{id:?}");
    }
    for id in [
        String::new(),
        "abc1234".to_string(),
        "main".to_string(),
        sha1[..39].to_string(),
        format!("{sha1}0"),
        sha256[..63].to_string(),
        format!("{sha256}0"),
        sha1.to_uppercase(),
        format!("{}g", &sha1[..39]),
        format!("{}-", &sha1[..39]),
    ] {
        log.line(format!("{id:?}: {}", is_full_object_id(&id)));
        assert!(!is_full_object_id(&id), "{id:?} taken for a full object ID");
    }
}

/// A URL or revision that starts with `-` would be read by Git as an option.
/// `fetch_pin`, `clone_at` and the remote queries refuse it before Git runs:
/// the cache repository and the clone target are not even created. The same
/// calls with the remote's own URL and a branch succeed.
/// @tag materializer
/// @tag plain-git
#[test]
fn option_like_urls_and_revisions_are_refused_before_git_runs() {
    let mut log = TestLog::new(
        SUITE,
        "option_like_urls_and_revisions_are_refused_before_git_runs",
    );
    let scratch = Scratch::new();
    let (remote, commits) = scratch.repository("remote", &[&[("README", "one\n")]]);
    let url = remote.display().to_string();
    let cache_dir = scratch.path("cache");
    let cache = cache_dir.join("sources/remote.git");
    let refused = "may not start with '-'";

    for (url, revision) in [
        (url.as_str(), "-oops"),
        (url.as_str(), "--upload-pack=false"),
        ("-oops", "main"),
        ("--upload-pack=false", "main"),
    ] {
        let fetched = fetch_pin(&cache, url, revision);
        log.line(format!("fetch_pin({url:?}, {revision:?}): {fetched:?}"));
        let Err(error) = fetched else {
            panic!("fetch_pin({url:?}, {revision:?}) was not refused");
        };
        assert!(error.contains(refused), "{error}");
        assert!(
            !cache_dir.exists(),
            "a refused fetch of {url:?} at {revision:?} created the cache"
        );
    }
    let clones = scratch.path("clones");
    let target = clones.join("remote");
    let cloned = clone_at("-oops", &commits[0], &target);
    log.line(format!("clone_at(\"-oops\"): {cloned:?}"));
    assert!(cloned.is_err_and(|error| error.contains(refused)));
    assert!(
        !clones.exists(),
        "a refused clone created its target's parent"
    );
    let head = remote_head_branch(scratch.dir.path(), "-oops");
    assert!(head.is_err_and(|error| error.contains(refused)));
    let has = remote_has_branch(scratch.dir.path(), "-oops", "main");
    assert!(has.is_err_and(|error| error.contains(refused)));

    // The negative control: the remote's own URL.
    assert_eq!(fetch_pin(&cache, &url, "main"), Ok(commits[0].clone()));
    assert!(
        cache.join("HEAD").is_file(),
        "the fetch created the cache repository"
    );
    clone_at(&url, &commits[0], &target).expect("clone");
    assert_eq!(scratch.git(&target, &["rev-parse", "HEAD"]), commits[0]);
    assert_eq!(
        remote_head_branch(scratch.dir.path(), &url),
        Ok(Some("main".to_string()))
    );
    assert_eq!(
        remote_has_branch(scratch.dir.path(), &url, "main"),
        Ok(true)
    );
}

/// `fetch_pin` pins a branch, a tag, `HEAD` or a full commit ID of the remote
/// to the commit it names, keeps that commit reachable under
/// `refs/ah/pins/<commit>` and leaves no temporary ref behind. An
/// abbreviated commit ID is not a revision it resolves, even when the cache
/// already holds the commit, and neither is a full ID the remote lacks.
/// @tag materializer
/// @tag plain-git
#[test]
fn fetch_pin_resolves_refs_and_full_commit_ids() {
    let mut log = TestLog::new(SUITE, "fetch_pin_resolves_refs_and_full_commit_ids");
    let scratch = Scratch::new();
    let (remote, commits) =
        scratch.repository("remote", &[&[("file", "one\n")], &[("file", "two\n")]]);
    scratch.git(
        &remote,
        &["tag", "--annotate", "-m", "first", "v1", &commits[0]],
    );
    let url = remote.display().to_string();
    let cache = scratch.path("cache/remote.git");

    for (revision, expected) in [
        ("main", &commits[1]),
        ("refs/heads/main", &commits[1]),
        ("HEAD", &commits[1]),
        ("v1", &commits[0]),
        (commits[0].as_str(), &commits[0]),
        (commits[1].as_str(), &commits[1]),
    ] {
        let pinned = fetch_pin(&cache, &url, revision);
        log.line(format!("{revision}: {pinned:?}"));
        assert_eq!(pinned.as_ref(), Ok(expected), "{revision}");
        let pin = format!("refs/ah/pins/{expected}");
        assert_eq!(
            &scratch.git(&cache, &["rev-parse", "--verify", &pin]),
            expected
        );
    }
    assert_eq!(
        scratch.git(&cache, &["for-each-ref", "refs/ah/fetch/"]),
        "",
        "a temporary ref was left behind"
    );

    let abbreviated = &commits[0][..12];
    let fetched = fetch_pin(&cache, &url, abbreviated);
    log.line(format!("{abbreviated}: {fetched:?}"));
    assert!(
        fetched.is_err(),
        "the abbreviation {abbreviated} was resolved"
    );

    let unknown = "0123456789abcdef0123456789abcdef01234567";
    let fetched = fetch_pin(&cache, &url, unknown);
    log.line(format!("{unknown}: {fetched:?}"));
    assert!(fetched.is_err_and(|error| error.contains(unknown)));
}

/// Marks the child run of
/// [`an_unadvertised_commit_is_found_through_the_remotes_branches`].
const PROTOCOL_V0_CHILD: &str = "AH_GIT_MATERIALIZER_TEST_PROTOCOL_V0_CHILD";

/// A remote that serves only the commits it advertises refuses a fetch of a
/// commit below a branch tip by its ID; `fetch_pin` then fetches the
/// remote's branches and tags and finds the commit there.
///
/// Git's protocol version 2, its default, serves any commit by ID, so the
/// test runs itself again in a child process whose Git speaks version 0
/// (`GIT_CONFIG_COUNT`, <https://git-scm.com/docs/git-config#ENVIRONMENT>),
/// with the remote's `uploadpack.allow*SHA1InWant` off
/// (<https://git-scm.com/docs/git-config#Documentation/git-config.txt-uploadpackallowReachableSHA1InWant>).
/// The variables reach the child only: this process's environment is shared
/// with the other tests.
/// @tag materializer
/// @tag plain-git
#[test]
fn an_unadvertised_commit_is_found_through_the_remotes_branches() {
    let name = "an_unadvertised_commit_is_found_through_the_remotes_branches";
    let mut log = TestLog::new(SUITE, name);
    if std::env::var_os(PROTOCOL_V0_CHILD).is_none() {
        let output = Command::new(std::env::current_exe().expect("this test binary"))
            .args(["--exact", name, "--nocapture", "--test-threads=1"])
            .env(PROTOCOL_V0_CHILD, "1")
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "protocol.version")
            .env("GIT_CONFIG_VALUE_0", "0")
            .stdin(Stdio::null())
            .reliable_output()
            .expect("run the child");
        let stdout = String::from_utf8_lossy(&output.stdout);
        log.line(format!(
            "child: {}\n--- stdout\n{stdout}\n--- stderr\n{}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(output.status.success(), "the protocol version 0 run failed");
        assert!(
            stdout.contains("1 passed"),
            "vacuity: the child ran the test"
        );
        return;
    }

    let scratch = Scratch::new();
    let (remote, commits) =
        scratch.repository("remote", &[&[("file", "one\n")], &[("file", "two\n")]]);
    for setting in [
        "uploadpack.allowTipSHA1InWant",
        "uploadpack.allowReachableSHA1InWant",
        "uploadpack.allowAnySHA1InWant",
    ] {
        scratch.git(&remote, &["config", setting, "false"]);
    }
    let url = remote.display().to_string();
    // Vacuity: this remote refuses the commit below its tip by ID.
    let probe = scratch.path("probe.git");
    scratch.git(
        scratch.dir.path(),
        &["init", "--quiet", "--bare", &probe.display().to_string()],
    );
    let refspec = format!("+{}:refs/probe", commits[0]);
    let direct = scratch.run(&probe, &["fetch", "--quiet", "--", &url, &refspec]);
    log.line(format!(
        "direct fetch: {}: {}",
        direct.status,
        String::from_utf8_lossy(&direct.stderr).trim()
    ));
    assert!(
        !direct.status.success(),
        "vacuity: the remote served an unadvertised commit"
    );

    let cache = scratch.path("cache/remote.git");
    let pinned = fetch_pin(&cache, &url, &commits[0]);
    log.line(format!("fetch_pin: {pinned:?}"));
    assert_eq!(pinned, Ok(commits[0].clone()));
    let pin = format!("refs/ah/pins/{}", commits[0]);
    assert_eq!(
        scratch.git(&cache, &["rev-parse", "--verify", &pin]),
        commits[0]
    );
}

/// Without a declared `track`, a repository follows its `ref` when the
/// remote has it as a branch (also when written `refs/heads/<ref>`), the
/// branch the remote's `HEAD` names when `ref` is `HEAD`, and nothing for a
/// tag, a commit, or a branch the remote lacks. A full commit ID is a commit
/// even when the remote also has a branch of that name, and a detached
/// remote `HEAD` names no branch.
/// @tag materializer
/// @tag plain-git
#[test]
fn default_track_follows_only_branches_the_remote_has() {
    let mut log = TestLog::new(SUITE, "default_track_follows_only_branches_the_remote_has");
    let scratch = Scratch::new();
    let (remote, commits) =
        scratch.repository("remote", &[&[("file", "one\n")], &[("file", "two\n")]]);
    scratch.git(&remote, &["branch", "develop", &commits[0]]);
    scratch.git(&remote, &["tag", "v1", &commits[0]]);
    // A branch named like the first commit's full ID.
    let commit_named = format!("refs/heads/{}", commits[0]);
    scratch.git(&remote, &["update-ref", &commit_named, &commits[1]]);
    let url = remote.display().to_string();
    let bare = scratch.path("cache.git");
    scratch.git(
        scratch.dir.path(),
        &["init", "--quiet", "--bare", &bare.display().to_string()],
    );
    assert_eq!(
        remote_has_branch(&bare, &url, &commits[0]),
        Ok(true),
        "vacuity: the remote has a branch named like the commit"
    );

    for (git_ref, expected) in [
        ("main", vec!["main"]),
        ("develop", vec!["develop"]),
        ("refs/heads/develop", vec!["develop"]),
        ("HEAD", vec!["main"]),
        ("v1", vec![]),
        ("refs/tags/v1", vec![]),
        ("missing", vec![]),
        (commits[1].as_str(), vec![]),
        (commits[0].as_str(), vec![]),
    ] {
        let tracked = default_track(&bare, &url, git_ref);
        log.line(format!("{git_ref}: {tracked:?}"));
        assert_eq!(tracked.expect("default track"), expected, "ref {git_ref}");
    }

    scratch.git(&remote, &["checkout", "--quiet", "--detach", &commits[0]]);
    let tracked = default_track(&bare, &url, "HEAD");
    log.line(format!("HEAD, detached: {tracked:?}"));
    assert_eq!(tracked, Ok(Vec::<String>::new()));
}

/// A workspace whose source repository holds the membership file at
/// `membership_path`: `app` (project `web`, at `apps/app`) depends on `lib`
/// (at `libs/lib`, ref `main`).
struct Workspace {
    scratch: Scratch,
    source: PathBuf,
    source_commit: String,
    app: (PathBuf, String),
    lib: (PathBuf, String),
}

fn workspace(membership_path: &str) -> Workspace {
    let scratch = Scratch::new();
    let (app, app_commits) = scratch.repository(
        "remotes/app",
        &[&[
            ("src/main.txt", "app\n"),
            ("src/bin/tool.txt", "tool\n"),
            ("docs/index.md", "docs\n"),
        ]],
    );
    let (lib, lib_commits) = scratch.repository("remotes/lib", &[&[("include/lib.h", "lib\n")]]);
    let membership = format!(
        "[repositories.app]\npath = 'apps/app'\nurl = '{}'\ndepends-on = ['lib']\n\n\
         [repositories.lib]\npath = 'libs/lib'\nurl = '{}'\nref = 'main'\n\n\
         [projects.web]\nrepositories = ['app']\n",
        app.display(),
        lib.display()
    );
    let (source, source_commits) =
        scratch.repository("source", &[&[(membership_path, membership.as_str())]]);
    Workspace {
        scratch,
        source,
        source_commit: source_commits[0].clone(),
        app: (app, app_commits[0].clone()),
        lib: (lib, lib_commits[0].clone()),
    }
}

impl Workspace {
    fn resolve_params(&self, cache_dir: &str) -> ResolveParams {
        ResolveParams {
            source: SourceSpec {
                repository: self.source.display().to_string(),
                revision: "HEAD".to_string(),
            },
            cache_dir: cache_dir.to_string(),
        }
    }

    fn resolve(&self, config: &serde_json::Value) -> ResolutionSnapshot {
        let cache = self.scratch.path("cache").display().to_string();
        GitMaterializer
            .resolve(config, self.resolve_params(&cache))
            .expect("resolve")
            .snapshot
    }
}

/// `resolve` reads the membership file at the configured `membership-path`
/// (`.agents/projects.toml` when none is configured), pins every repository,
/// records its directories sorted, and fetches into bare repositories of
/// the cache named by `cache_repo`; a relative cache is refused.
/// @tag materializer
/// @tag plain-git
#[test]
fn resolve_reads_the_configured_membership_path() {
    let mut log = TestLog::new(SUITE, "resolve_reads_the_configured_membership_path");
    let ws = workspace("config/members.toml");
    let config = json!({ "membership-path": "config/members.toml" });
    let snapshot = ws.resolve(&config);
    log.line(format!("{snapshot:?}"));
    assert_eq!(snapshot.materializer, NAME);
    assert_eq!(snapshot.source.commit, ws.source_commit);
    let data: SnapshotData = serde_json::from_value(snapshot.data.clone()).expect("data");
    assert_eq!(data.membership_path, "config/members.toml");
    assert_eq!(
        data.pins,
        BTreeMap::from([
            ("app".to_string(), ws.app.1.clone()),
            ("lib".to_string(), ws.lib.1.clone()),
        ])
    );
    assert_eq!(data.directories["app"], ["docs", "src", "src/bin"]);
    assert_eq!(data.directories["lib"], ["include"]);
    let cache = ws.scratch.path("cache");
    for (kind, url) in [
        ("sources", &ws.source),
        ("repositories", &ws.app.0),
        ("repositories", &ws.lib.0),
    ] {
        let bare = cache_repo(&cache, kind, &url.display().to_string());
        assert!(
            bare.join("HEAD").is_file(),
            "no cache repository at {}",
            bare.display()
        );
    }

    // Without the configuration, the default path, which this source lacks.
    let default =
        GitMaterializer.resolve(&json!({}), ws.resolve_params(&cache.display().to_string()));
    log.line(format!("default membership path: {default:?}"));
    let Err(error) = default else {
        panic!("the default membership path was found");
    };
    assert_eq!(error.code, ErrorCode::InvalidMembership, "{error:?}");
    assert!(error.message.contains(DEFAULT_MEMBERSHIP_PATH), "{error:?}");

    let relative = GitMaterializer.resolve(&config, ws.resolve_params("cache"));
    assert!(
        relative.is_err_and(|error| error.code == ErrorCode::InvalidRequest),
        "a relative cache directory was accepted"
    );
}

/// `materialize` creates the plan's repositories in a destination that must
/// already exist and be absolute: a missing destination, a file or a
/// relative path is refused and nothing is created. In an existing one,
/// each repository is a self-contained clone (no alternates) checked out,
/// detached, at its pinned commit, reported with `git-head` evidence and the
/// plan's dependency links; a repository already there is refused.
/// @tag materializer
/// @tag plain-git
#[test]
fn materialize_needs_an_existing_absolute_destination() {
    let mut log = TestLog::new(SUITE, "materialize_needs_an_existing_absolute_destination");
    let ws = workspace(DEFAULT_MEMBERSHIP_PATH);
    let snapshot = ws.resolve(&json!({}));
    let plan = GitMaterializer
        .plan(
            &json!({}),
            PlanParams {
                snapshot,
                projects: vec!["web".to_string()],
                repositories: None,
                paths: None,
            },
        )
        .expect("plan");
    let materialize = |destination: String| {
        GitMaterializer.materialize(
            &json!({}),
            MaterializeParams {
                plan: plan.clone(),
                destination,
                invocation_key: "key".to_string(),
            },
        )
    };

    let missing = ws.scratch.path("missing");
    let file = ws.scratch.path("file");
    std::fs::write(&file, "not a directory").expect("file");
    for destination in [
        missing.join("destination").display().to_string(),
        file.display().to_string(),
        "relative/destination".to_string(),
    ] {
        let refused = materialize(destination.clone());
        log.line(format!("{destination}: {refused:?}"));
        let Err(error) = refused else {
            panic!("materialized into {destination}");
        };
        assert_eq!(error.code, ErrorCode::MaterializeFailed, "{error:?}");
        assert!(
            error.message.contains("must be an existing absolute directory"),
            "{error:?}"
        );
    }
    assert!(
        !missing.exists(),
        "a refused materialize created its destination"
    );
    assert!(file.is_file(), "a refused materialize replaced a file");

    // The negative control: an existing, empty, absolute destination.
    let destination = ws.scratch.path("destination");
    std::fs::create_dir(&destination).expect("destination");
    let result = materialize(destination.display().to_string()).expect("materialize");
    log.line(format!("{result:?}"));
    let expected = [
        ("app", "apps/app", &ws.app.1),
        ("lib", "libs/lib", &ws.lib.1),
    ];
    assert_eq!(
        result.repositories,
        expected.map(|(id, path, commit)| MaterializedRepository {
            id: id.to_string(),
            path: path.to_string(),
            commit: commit.clone(),
        })
    );
    for ((id, path, commit), evidence) in expected.iter().zip(&result.evidence) {
        let clone = destination.join(path);
        assert_eq!(
            &ws.scratch.git(&clone, &["rev-parse", "HEAD"]),
            *commit,
            "{id}"
        );
        assert_eq!(
            ws.scratch.git(&clone, &["rev-parse", "--abbrev-ref", "HEAD"]),
            "HEAD",
            "{id} is checked out detached"
        );
        assert!(
            !clone.join(".git/objects/info/alternates").exists(),
            "{id} borrows objects through alternates"
        );
        assert_eq!(evidence.repository, *id);
        assert_eq!(evidence.kind, EVIDENCE_GIT_HEAD);
        assert_eq!(&evidence.head, *commit);
        let tree = ws.scratch.git(&clone, &["rev-parse", &format!("{commit}^{{tree}}")]);
        assert_eq!(evidence.tree, tree, "{id}");
    }
    assert_eq!(result.evidence.len(), expected.len());
    assert_eq!(
        result.dependency_links,
        [DependencyLink {
            from: "app".to_string(),
            to: "lib".to_string(),
        }]
    );

    let again = materialize(destination.display().to_string());
    log.line(format!("again: {again:?}"));
    assert!(
        again.is_err_and(|error| error.code == ErrorCode::MaterializeFailed
            && error.message.contains("already exists")),
        "a repository already in the destination was overwritten"
    );
}
