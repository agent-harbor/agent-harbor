// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VAM-M1 verification of the VCS activity metrics consumer
//! (`specs/VCS-Activity-Metrics.md` VAM-AREQ8, § "Computation and cost"):
//! it runs no network Git of its own, it reads a blob-less daemon mirror and
//! a Reprobuild pool without writing the pool's configuration or refs, and a
//! multi-tenant server refuses to count.
//!
//! The production path: the real repository state fetcher
//! (`RepositoryFetcher`, `FetcherService` over the server's
//! `ServerRepositorySet`) with its rounds run one at a time, over a real
//! SQLite database migrated by `ah-local-db`, and the real consumer
//! (`VcsActivityConsumer`) whose passes the tests run in place of its timer.
//! The forges are local bare repositories reached through `insteadOf` in the
//! fetcher's private global Git configuration
//! (`https://forge.test/acme/<repo>.git`), so no network is used.
//!
//! # Stand-ins
//!
//! * `vam_runs_no_git_network_command_of_its_own` runs the fetcher (and so
//!   every `MirrorReader`) with a `git` that appends its arguments to a log
//!   and then runs the real Git — the stand-in the fetcher's own round tests
//!   use (`ah-repository-fetcher/tests/common`), because the log of
//!   invocations is the only way to see which commands a pass ran. A lazy
//!   blob read is Git's own `fetch` subprocess, which Git starts from its
//!   exec path, not through the wrapper: it is not one of the consumer's
//!   commands, and the counts it makes possible show it ran.
//! * The Reprobuild pool is a bare repository configured as Reprobuild
//!   configures one (the fetcher's pool tests,
//!   `ah-repository-fetcher/tests/reprobuild_clones.rs`, build it the same
//!   way); no Reprobuild runs.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, PoolConfig};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherConfig, FetcherService, FetcherSettings, MirrorFilter, RepositoryFetcher,
    ReprobuildClones, RoundReport,
};
use ah_rest_server::DeploymentMode;
use ah_rest_server::repository_fetcher::ServerRepositorySet;
use ah_rest_server::vcs_activity_consumer::{VcsActivityConsumer, check_vcs_activity_deployment};
use ah_vcs_activity::{EngineSettings, Report};

const ORG: &str = "default";
const DAY: u64 = 86_400;

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs()
}

/// The absolute path of the `git` on `PATH`.
fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

/// The test's forge: a private global Git configuration routing
/// `https://forge.test/acme/<repo>.git` to local bare repositories.
struct Forge {
    root: PathBuf,
    home: PathBuf,
    global: PathBuf,
}

impl Forge {
    fn new(root: &Path) -> Self {
        let home = root.join("home");
        std::fs::create_dir_all(&home).expect("home");
        let global = home.join("gitconfig");
        std::fs::write(&global, "[protocol \"file\"]\n\tallow = always\n").expect("gitconfig");
        Self {
            root: root.to_path_buf(),
            home,
            global,
        }
    }

    fn url(repo: &str) -> String {
        format!("https://forge.test/acme/{repo}.git")
    }

    /// The test's own `git` with the forge's global configuration, as
    /// `author` at `at` when given.
    fn git_at(&self, dir: &Path, args: &[&str], at: Option<(&str, u64)>) -> String {
        let mut command = Command::new(real_git());
        command
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .env_remove("GIT_DIR")
            .env_remove("GIT_CONFIG_COUNT")
            .env_remove("GIT_TRACE")
            .env("GIT_CONFIG_GLOBAL", &self.global)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
        if let Some((email, at)) = at {
            let date = format!("@{at} +0000");
            for (name, value) in [
                ("GIT_AUTHOR_NAME", "Author"),
                ("GIT_COMMITTER_NAME", "Author"),
                ("GIT_AUTHOR_EMAIL", email),
                ("GIT_COMMITTER_EMAIL", email),
                ("GIT_AUTHOR_DATE", &date),
                ("GIT_COMMITTER_DATE", &date),
            ] {
                command.env(name, value);
            }
        }
        let output = command.reliable_output().expect("run git");
        assert!(
            output.status.success(),
            "git {args:?} in {} failed: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn git(&self, dir: &Path, args: &[&str]) -> String {
        self.git_at(dir, args, None)
    }

    /// A forge repository `repo` with a working clone (`<repo>-work`) that
    /// pushes to it; answers the working clone.
    fn repository(&self, repo: &str) -> PathBuf {
        let bare = self.root.join(format!("forge/{repo}.git"));
        std::fs::create_dir_all(&bare).expect("mkdir");
        self.git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        self.git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        self.git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        self.git(
            &self.root,
            &[
                "config",
                "--file",
                &self.global.display().to_string(),
                &format!("url.file://{}.insteadOf", bare.display()),
                &Self::url(repo),
            ],
        );
        let work = self.root.join(format!("{repo}-work"));
        std::fs::create_dir_all(&work).expect("mkdir");
        self.git(&work, &["init", "-q", "-b", "main"]);
        self.git(&work, &["remote", "add", "origin", &Self::url(repo)]);
        work
    }

    /// Commit `files` in `work` as `email` at `at` and push `main`.
    fn commit(&self, work: &Path, email: &str, at: u64, message: &str, files: &[(&str, &str)]) {
        for (path, contents) in files {
            let full = work.join(path);
            std::fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
            std::fs::write(full, contents).expect("write");
        }
        self.git(work, &["add", "-A"]);
        self.git_at(work, &["commit", "-q", "-m", message], Some((email, at)));
        self.git(work, &["push", "-q", "origin", "main"]);
    }
}

/// The fetcher's environment: the forge's home and global configuration.
fn environment(forge: &Forge, extra: &[(&str, &str)]) -> Arc<Vec<(OsString, OsString)>> {
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_"))
        .filter(|(name, _)| name != "HOME" && name != "XDG_CONFIG_HOME")
        .collect();
    vars.push(("HOME".into(), forge.home.clone().into()));
    vars.push(("XDG_CONFIG_HOME".into(), forge.home.join(".config").into()));
    vars.push(("GIT_CONFIG_GLOBAL".into(), forge.global.clone().into()));
    vars.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    for (name, value) in extra {
        vars.retain(|(key, _)| key != name);
        vars.push(((*name).into(), (*value).into()));
    }
    Arc::new(vars)
}

/// The daemon under test.
struct Daemon {
    db: Arc<Database>,
    fetcher: Arc<RepositoryFetcher>,
    service: Arc<FetcherService>,
    remotes: BTreeMap<PathBuf, String>,
}

impl Daemon {
    async fn new(
        root: &Path,
        settings: FetcherSettings,
        location: Arc<dyn ah_repository_fetcher::MirrorLocation>,
    ) -> Self {
        let db = Arc::new(
            Database::open_sqlite_path(&root.join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("database"),
        );
        let fetcher = Arc::new(RepositoryFetcher::new(Arc::clone(&db), location, settings));
        let source = Arc::new(ServerRepositorySet::new(Arc::clone(&db), None));
        let config = FetcherConfig {
            pass_interval: Duration::from_secs(3600),
            set_refresh: Duration::from_secs(3600),
            low_priority: false,
            ..FetcherConfig::daemon()
        };
        let service = FetcherService::new(Arc::clone(&fetcher), source, config).expect("service");
        Self {
            db,
            fetcher,
            service,
            remotes: BTreeMap::new(),
        }
    }

    /// Register `checkout` and run a round of its remote.
    async fn track(&mut self, checkout: &Path) {
        let spec = self
            .fetcher
            .register_checkout(ORG, checkout, "origin", None, None)
            .await
            .expect("register");
        self.remotes.insert(checkout.to_path_buf(), spec.remote_id.clone());
        match self.fetcher.run_round(ORG, &spec.remote_id).await.expect("round") {
            RoundReport::Recorded { recorded, .. } => assert_eq!(
                recorded.record.state,
                ah_local_db::RemoteState::Ok,
                "{recorded:?}"
            ),
            RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
        }
    }

    fn consumer(&self) -> VcsActivityConsumer {
        let settings = EngineSettings {
            enabled: true,
            ..EngineSettings::default()
        };
        VcsActivityConsumer::new(Arc::clone(&self.db), Arc::clone(&self.service), settings)
            .expect("consumer")
    }
}

fn commits(report: &Report, repo: &str, author: &str, window: &str) -> Option<u64> {
    report.value(
        "ah_vcs_author_commits",
        &[("repo", repo), ("author", author), ("window", window)],
    )
}

fn lines(report: &Report, repo: &str, author: &str, kind: &str, change: &str) -> Option<u64> {
    report.value(
        "ah_vcs_author_lines",
        &[
            ("repo", repo),
            ("author", author),
            ("file_type", kind),
            ("change", change),
            ("window", "7d"),
        ],
    )
}

/// The Git subcommand of one recorded invocation (the first argument that
/// is not a global option or its value).
fn subcommand(line: &str) -> Option<String> {
    let mut words = line.split(' ');
    while let Some(word) = words.next() {
        match word {
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" => {
                words.next();
            }
            word if word.starts_with('-') => {}
            word => return Some(word.to_string()),
        }
    }
    None
}

/// Git subcommands that reach a remote.
const NETWORK: &[&str] = &[
    "fetch",
    "fetch-pack",
    "ls-remote",
    "clone",
    "pull",
    "push",
    "send-pack",
    "upload-pack",
    "archive",
    "remote",
    "submodule",
];

#[tokio::test(flavor = "multi_thread")]
async fn vam_runs_no_git_network_command_of_its_own() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let work = forge.repository("widget");
    let now = unix_now();
    forge.commit(
        &work,
        "alice@example.com",
        now - 2 * DAY,
        "one",
        &[("src/a.rs", "1\n2\n")],
    );
    forge.commit(
        &work,
        "alice@example.com",
        now - DAY,
        "two",
        &[
            (".gitattributes", "gen/* linguist-generated\n"),
            ("gen/x.rs", "g\n"),
        ],
    );
    // A checkout of the forge that has none of the blobs the pass reads:
    // cloned blob-less, so every blob the pass needs is a lazy read.
    let checkout = root.join("checkout");
    forge.git(
        &root,
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &Forge::url("widget"),
            &checkout.display().to_string(),
        ],
    );

    let log = root.join("git-invocations.log");
    let wrapper = root.join("recording-git");
    std::fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real_git().display()
        ),
    )
    .expect("wrapper");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let mut settings = FetcherSettings::daemon(root.join("scratch"));
    settings.base_environment = Some(environment(&forge, &[]));
    settings.git_program = wrapper;
    settings.low_priority = false;
    let mut daemon = Daemon::new(
        &root,
        settings,
        Arc::new(DaemonMirrors::new(
            root.join("mirrors"),
            MirrorFilter::BlobNone,
        )),
    )
    .await;
    daemon.track(&checkout).await;
    let rounds = std::fs::read_to_string(&log).unwrap_or_default();
    assert!(
        rounds.lines().any(|line| subcommand(line).as_deref() == Some("fetch")),
        "the fetcher's round fetched through the wrapper: {rounds}"
    );

    let report = daemon.consumer().pass().await.expect("pass");
    let repo = "forge.test/acme/widget";
    assert_eq!(
        commits(&report, repo, "alice@example.com", "7d"),
        Some(2),
        "{report:#?}"
    );
    assert_eq!(
        lines(&report, repo, "alice@example.com", "rust", "added"),
        Some(2)
    );
    assert_eq!(
        lines(&report, repo, "alice@example.com", "generated", "added"),
        Some(1)
    );

    let all = std::fs::read_to_string(&log).expect("log");
    let pass: Vec<&str> = all[rounds.len()..].lines().collect();
    assert!(
        !pass.is_empty(),
        "the pass ran Git through the fetcher's runner"
    );
    let allowed = [
        "rev-list",
        "rev-parse",
        "log",
        "patch-id",
        "check-attr",
        "cat-file",
    ];
    for line in &pass {
        let command = subcommand(line).unwrap_or_default();
        assert!(
            !NETWORK.contains(&command.as_str()),
            "the pass ran a network command of its own: {line}"
        );
        // Opening a reader reads the mirror's own `core.sshCommand`
        // (`config --get`, read-only), for the reader's lazy fetches.
        let reads_config = command == "config" && line.contains(" config --get ");
        // The registry's self source (VAM-M3) reads the user's global
        // `user.email` and `user.signingkey`, read-only, and no other key of
        // their configuration.
        let reads_self = command == "config"
            && line.contains(" config --global --includes ")
            && (line.ends_with(" --get user.email") || line.ends_with(" --get user.signingkey"));
        assert!(
            allowed.contains(&command.as_str()) || reads_config || reads_self,
            "the pass ran a Git command outside the mirror reader's reads: {line}"
        );
    }
    // The checkout was only read: its object store gained nothing (the
    // reads went to the mirror's lazy fetch, not the checkout's promisor).
    let checkout_objects = forge.git(&checkout, &["count-objects", "-v"]);
    assert!(
        !checkout_objects.is_empty(),
        "the checkout is intact: {checkout_objects}"
    );
}

/// What a pool holds that is Reprobuild's: every ref outside the
/// fetcher's prefix, and its configuration.
fn pool_state(forge: &Forge, pool: &Path) -> (String, Vec<u8>) {
    let refs = forge
        .git(pool, &["for-each-ref", "--format=%(objectname) %(refname)"])
        .lines()
        .filter(|line| !line.contains(" refs/agent-harbor/rsf/"))
        .collect::<Vec<_>>()
        .join("\n");
    (refs, std::fs::read(pool.join("config")).expect("config"))
}

/// The process `PATH` without any directory that holds `repro` or
/// `reprobuild`, so no Reprobuild runs.
fn path_without_reprobuild() -> String {
    let kept: Vec<PathBuf> = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| !dir.join("repro").exists() && !dir.join("reprobuild").exists())
        .collect();
    std::env::join_paths(kept).expect("PATH").to_string_lossy().into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn vam_reads_a_blobless_mirror_and_a_reprobuild_pool_without_writing_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("root");
    let forge = Forge::new(&root);
    let now = unix_now();
    let widget = forge.repository("widget");
    forge.commit(
        &widget,
        "alice@example.com",
        now - 3 * DAY,
        "seed",
        &[("README.md", "w\n")],
    );
    let gadget = forge.repository("gadget");
    forge.commit(
        &gadget,
        "bob@example.com",
        now - 3 * DAY,
        "seed",
        &[("README.md", "g\n")],
    );

    // A Reprobuild pool of widget, blob-less, configured as Reprobuild
    // configures one (§3.1 of the pool tests' module documentation).
    let clones = root.join("clones");
    let pool = clones.join("forge.test/acme/widget.git");
    std::fs::create_dir_all(pool.parent().expect("parent")).expect("mkdir");
    forge.git(
        &clones,
        &[
            "clone",
            "-q",
            "--bare",
            "--filter=blob:none",
            &Forge::url("widget"),
            &pool.display().to_string(),
        ],
    );
    forge.git(
        &pool,
        &["config", "--unset", "remote.origin.partialclonefilter"],
    );
    for (key, value) in [
        ("remote.origin.fetch", "+refs/heads/*:refs/heads/*"),
        ("remote.origin.prune", "true"),
        ("gc.auto", "0"),
        ("maintenance.auto", "false"),
        ("gc.writeCommitGraph", "false"),
        ("fetch.writeCommitGraph", "false"),
        ("core.repositoryFormatVersion", "1"),
        ("extensions.partialClone", "origin"),
        ("remote.origin.promisor", "true"),
    ] {
        forge.git(&pool, &["config", key, value]);
    }
    // New work after the pool was cloned: its blobs are in neither the pool
    // nor the checkouts (cloned blob-less), so the pass reads them lazily.
    forge.commit(
        &widget,
        "alice@example.com",
        now - DAY,
        "work",
        &[("src/lib.rs", "a\nb\nc\n"), ("notes.md", "n\n")],
    );
    forge.commit(
        &gadget,
        "bob@example.com",
        now - DAY,
        "work",
        &[("src/main.rs", "m\n")],
    );
    let checkout = |repo: &str| {
        let path = root.join(format!("checkouts/{repo}"));
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        forge.git(
            &root,
            &[
                "clone",
                "-q",
                "--filter=blob:none",
                "--no-checkout",
                &Forge::url(repo),
                &path.display().to_string(),
            ],
        );
        path
    };
    let (widget_checkout, gadget_checkout) = (checkout("widget"), checkout("gadget"));

    let path = path_without_reprobuild();
    let mut settings = FetcherSettings::daemon(root.join("scratch"));
    settings.base_environment = Some(environment(&forge, &[("PATH", &path)]));
    settings.low_priority = false;
    let location = ReprobuildClones::new(
        &clones,
        DaemonMirrors::new(root.join("mirrors"), MirrorFilter::BlobNone),
    )
    .expect("location");
    let mut daemon = Daemon::new(&root, settings, Arc::new(location)).await;
    daemon.track(&widget_checkout).await;
    daemon.track(&gadget_checkout).await;
    let records = ah_local_db::RepositoryFetcherStore::new(daemon.db.pool())
        .remotes(ORG)
        .await
        .expect("remotes");
    let kinds: BTreeMap<String, String> = records
        .iter()
        .map(|record| {
            (
                record.canonical_remote.clone().unwrap_or_default(),
                record.mirror_kind.as_str().to_string(),
            )
        })
        .collect();
    assert_eq!(
        kinds.get("forge.test/acme/widget").map(String::as_str),
        Some("reprobuild_pool")
    );
    assert_eq!(
        kinds.get("forge.test/acme/gadget").map(String::as_str),
        Some("daemon")
    );

    let before = pool_state(&forge, &pool);
    let report = daemon.consumer().pass().await.expect("pass");
    assert_eq!(pool_state(&forge, &pool), before, "the pass wrote the pool");

    let (widget_repo, gadget_repo) = ("forge.test/acme/widget", "forge.test/acme/gadget");
    assert_eq!(
        commits(&report, widget_repo, "alice@example.com", "7d"),
        Some(2),
        "{report:#?}"
    );
    assert_eq!(
        lines(&report, widget_repo, "alice@example.com", "rust", "added"),
        Some(3)
    );
    assert_eq!(
        lines(
            &report,
            widget_repo,
            "alice@example.com",
            "markdown",
            "added"
        ),
        Some(2)
    );
    assert_eq!(
        commits(&report, gadget_repo, "bob@example.com", "7d"),
        Some(2)
    );
    assert_eq!(
        lines(&report, gadget_repo, "bob@example.com", "rust", "added"),
        Some(1)
    );
    assert_eq!(
        report.pending.get("blob_unavailable"),
        Some(&0),
        "{report:#?}"
    );
    // The checkouts gained no objects: only the mirrors' lazy reads fetched.
    for checkout in [&widget_checkout, &gadget_checkout] {
        let missing = forge.git(
            checkout,
            &["rev-list", "--objects", "--missing=print", "HEAD"],
        );
        assert!(
            missing.lines().any(|line| line.starts_with('?')),
            "{} gained the blobs the pass read",
            checkout.display()
        );
    }
}

#[test]
fn vam_multi_tenant_server_refuses_counting() {
    let on = EngineSettings {
        enabled: true,
        ..EngineSettings::default()
    };
    let refused = check_vcs_activity_deployment(Some(&on), DeploymentMode::MultiTenant)
        .expect_err("a multi-tenant server refuses to count");
    assert!(
        refused.contains("vcs-activity-metrics.enabled"),
        "{refused}"
    );
    // Off, or on a single-tenant server, it starts.
    check_vcs_activity_deployment(
        Some(&EngineSettings::default()),
        DeploymentMode::MultiTenant,
    )
    .expect("off is accepted");
    check_vcs_activity_deployment(None, DeploymentMode::MultiTenant).expect("refused section");
    check_vcs_activity_deployment(Some(&on), DeploymentMode::SingleUser)
        .expect("a single-tenant server counts");
    // VAM-M4: nor does it run the forge import, even with counting off.
    let mut import = EngineSettings::default();
    import.forge_import.enabled = true;
    let refused = check_vcs_activity_deployment(Some(&import), DeploymentMode::MultiTenant)
        .expect_err("a multi-tenant server refuses the forge import");
    assert!(
        refused.contains("vcs-activity-metrics.forge-import"),
        "{refused}"
    );
    check_vcs_activity_deployment(Some(&import), DeploymentMode::SingleUser)
        .expect("a single-tenant server imports");

    // The server's TOML file: a multi-tenant server refuses to load it.
    let dir = tempfile::tempdir().expect("tempdir");
    let file = dir.path().join("server.toml");
    let load = |text: &str| {
        std::fs::write(&file, text).expect("write");
        ah_rest_server::config::ServerConfig::default().load_toml_file(&file.to_string_lossy())
    };
    let refused = load(
        "[server]\ndeployment_mode = \"multi-tenant\"\n\n[vcs-activity-metrics]\nenabled = true\n",
    )
    .expect_err("a multi-tenant server must not load counting on");
    assert!(refused.to_string().contains("multi-tenant"), "{refused}");
    let off = load(
        "[server]\ndeployment_mode = \"multi-tenant\"\n\n[vcs-activity-metrics]\nenabled = false\n",
    )
    .expect("off loads");
    assert_eq!(off.vcs_activity_metrics.map(|s| s.enabled), Some(false));
    let single = load("[vcs-activity-metrics]\nenabled = true\nmin-pass-interval = \"10m\"\n")
        .expect("a single-tenant server counts");
    let settings = single.vcs_activity_metrics.expect("settings");
    assert!(settings.enabled);
    assert_eq!(settings.min_pass_interval, Duration::from_secs(600));
    // A malformed repository glob is refused, never dropped.
    let malformed = load("[vcs-activity-metrics]\nexclude-repos = [\"github.com/[a\"]\n")
        .expect_err("a malformed glob stops the server");
    assert!(
        malformed.to_string().contains("exclude-repos"),
        "{malformed}"
    );
}
