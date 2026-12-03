// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the VCS activity metrics tests: real Git repositories
//! (local bare remotes standing for forges, and working clones the tests
//! commit in), a real SQLite database migrated by `ah-local-db`, the real
//! repository state fetcher with daemon-owned **blob-less** mirrors (the
//! daemon's default), whose rounds the tests run one at a time, and the real
//! counting engine, whose passes the tests run with a chosen `now`.
//!
//! Each working clone's `origin` has a forge URL
//! (`https://github.com/<owner>/<name>`), which gives the remote its
//! canonical form in the fetcher, and its own `url.<bare>.insteadOf` setting
//! points that URL at the bare repository, for the test's pushes and the
//! fetcher's rounds. No network is used. Authored dates are written with
//! `GIT_AUTHOR_DATE` (and `GIT_COMMITTER_DATE`), so the test clock is the
//! only substitution: no fake Git.
//!
//! The fetcher's Git runs with a private home and global configuration, so
//! it reads none of the developer's. The bare repositories allow filters and
//! any object in a want (`uploadpack.allowFilter`,
//! `uploadpack.allowAnySHA1InWant`), which a blob-less mirror's lazy blob
//! reads need from a local remote; a forge allows both.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, PoolConfig};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{DaemonMirrors, FetcherSettings, MirrorFilter, RepositoryFetcher};
use ah_vcs_activity::{Engine, EngineSettings, Report};

/// The organization of every test.
pub const ORG: &str = "default";

/// Seconds in a day.
pub const DAY: u64 = 86_400;

/// Seconds since the Unix epoch, now.
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs()
}

/// Run the test's own `git` in `dir`, isolated from every configuration,
/// with `env` added.
pub fn git_with(dir: &Path, args: &[&str], env: &[(&str, String)]) -> String {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
            "-c",
            "advice.detachedHead=false",
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_CONFIG_COUNT")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0");
    for (name, value) in env {
        command.env(name, value);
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

/// [`git_with`] with no extra environment.
pub fn git(dir: &Path, args: &[&str]) -> String {
    git_with(dir, args, &[])
}

/// Who commits, and when.
#[derive(Debug, Clone)]
pub struct Author {
    pub name: &'static str,
    pub email: &'static str,
}

pub const ALICE: Author = Author {
    name: "Alice",
    email: "alice@example.com",
};
pub const BOB: Author = Author {
    name: "Bob",
    email: "bob@example.com",
};
pub const SEED: Author = Author {
    name: "Seed",
    email: "seed@example.com",
};

/// The environment that makes `author` commit at `at` (Unix seconds).
pub fn dated(author: &Author, at: u64) -> Vec<(&'static str, String)> {
    let date = format!("@{at} +0000");
    vec![
        ("GIT_AUTHOR_NAME", author.name.to_string()),
        ("GIT_AUTHOR_EMAIL", author.email.to_string()),
        ("GIT_AUTHOR_DATE", date.clone()),
        ("GIT_COMMITTER_NAME", author.name.to_string()),
        ("GIT_COMMITTER_EMAIL", author.email.to_string()),
        ("GIT_COMMITTER_DATE", date),
    ]
}

/// A forge repository: a bare repository and a working clone of it whose
/// `origin` has the forge URL, rewritten to the bare repository.
pub struct Forge {
    pub url: String,
    pub bare: PathBuf,
    pub work: PathBuf,
}

impl Forge {
    /// Write `files` (path, contents; `None` deletes) and commit them as
    /// `author` at `at` with `message`; answers the commit.
    pub fn commit(
        &self,
        author: &Author,
        at: u64,
        message: &str,
        files: &[(&str, Option<&[u8]>)],
    ) -> String {
        for (path, contents) in files {
            let full = self.work.join(path);
            match contents {
                Some(bytes) => {
                    if let Some(parent) = full.parent() {
                        std::fs::create_dir_all(parent).expect("mkdir");
                    }
                    std::fs::write(&full, bytes).expect("write");
                }
                None => {
                    let _ = std::fs::remove_file(&full);
                }
            }
        }
        git(&self.work, &["add", "-A"]);
        git_with(
            &self.work,
            &["commit", "-q", "--allow-empty", "-m", message],
            &dated(author, at),
        );
        self.head()
    }

    /// [`Self::commit`], then give the commit the signature header
    /// `signature` (an armored OpenPGP or SSH signature, which nothing here
    /// verifies): the commit object is rewritten with a `gpgsig` header, as
    /// `git commit -S` writes one
    /// (<https://git-scm.com/docs/signature-format#_commit_signatures>), and
    /// the branch moved to it. No signing program runs.
    pub fn commit_signed(
        &self,
        author: &Author,
        at: u64,
        message: &str,
        files: &[(&str, Option<&[u8]>)],
        signature: &str,
    ) -> String {
        self.commit(author, at, message, files);
        let raw = git(&self.work, &["cat-file", "commit", "HEAD"]);
        let (headers, body) = raw.split_once("\n\n").expect("a commit object");
        let header = format!("gpgsig {}", signature.trim().replace('\n', "\n "));
        let object = format!("{headers}\n{header}\n\n{body}\n");
        let path = self.work.join(".git/signed-commit");
        std::fs::write(&path, object).expect("write the commit object");
        let signed = git(
            &self.work,
            &[
                "hash-object",
                "-t",
                "commit",
                "-w",
                &path.display().to_string(),
            ],
        );
        git(&self.work, &["update-ref", "HEAD", &signed]);
        signed
    }

    /// The working clone's `HEAD`.
    pub fn head(&self) -> String {
        git(&self.work, &["rev-parse", "HEAD"])
    }

    /// Run `git` in the working clone.
    pub fn git(&self, args: &[&str]) -> String {
        git(&self.work, args)
    }

    /// Run `git` in the working clone as `author` at `at`.
    pub fn git_as(&self, author: &Author, at: u64, args: &[&str]) -> String {
        git_with(&self.work, args, &dated(author, at))
    }

    /// Force-push `branch` to the forge.
    pub fn push(&self, branch: &str) {
        git(
            &self.work,
            &[
                "push",
                "-q",
                "--force",
                "origin",
                &format!("{branch}:{branch}"),
            ],
        );
    }
}

/// The daemon: its database, fetcher and engine over a temporary directory.
pub struct World {
    _dir: tempfile::TempDir,
    pub root: PathBuf,
    pub db: Arc<Database>,
    pub fetcher: Arc<RepositoryFetcher>,
    /// Remote ids by forge URL.
    pub remotes: BTreeMap<String, String>,
}

/// The isolated environment the fetcher runs in.
fn environment(home: &Path) -> Arc<Vec<(OsString, OsString)>> {
    std::fs::create_dir_all(home).expect("home");
    let global = home.join("gitconfig");
    std::fs::write(&global, "[protocol \"file\"]\n\tallow = always\n").expect("gitconfig");
    let mut vars: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| !name.to_string_lossy().starts_with("GIT_"))
        .filter(|(name, _)| name != "HOME" && name != "XDG_CONFIG_HOME")
        .collect();
    vars.push(("HOME".into(), home.into()));
    vars.push(("XDG_CONFIG_HOME".into(), home.join(".config").into()));
    vars.push(("GIT_CONFIG_GLOBAL".into(), global.into()));
    vars.push(("GIT_CONFIG_NOSYSTEM".into(), "1".into()));
    Arc::new(vars)
}

impl World {
    pub async fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonical root");
        let db = Arc::new(
            Database::open_sqlite_path(&root.join("daemon.sqlite"), &PoolConfig::default())
                .await
                .expect("open the database"),
        );
        let mut settings = FetcherSettings::daemon(root.join("scratch"));
        settings.base_environment = Some(environment(&root.join("home")));
        settings.probe_timeout = Duration::from_secs(30);
        settings.fetch_timeout = Duration::from_secs(60);
        settings.low_priority = false;
        let fetcher = Arc::new(RepositoryFetcher::new(
            Arc::clone(&db),
            Arc::new(DaemonMirrors::new(
                root.join("mirrors"),
                MirrorFilter::BlobNone,
            )),
            settings,
        ));
        Self {
            _dir: dir,
            root,
            db,
            fetcher,
            remotes: BTreeMap::new(),
        }
    }

    /// A forge repository `owner/name` with one seed commit (`seed.txt`, by
    /// [`SEED`] at `seed_at`) on `main`.
    pub fn forge(&self, owner: &str, name: &str, seed_at: u64) -> Forge {
        let forge = self.empty_forge(owner, name);
        forge.commit(&SEED, seed_at, "seed", &[("seed.txt", Some(b"seed\n"))]);
        forge.push("main");
        forge
    }

    /// A forge repository with no commit, its working clone on `main`.
    pub fn empty_forge(&self, owner: &str, name: &str) -> Forge {
        self.empty_forge_on("github.com", owner, name)
    }

    /// [`Self::forge`] on the forge `host` (`gitlab.com`): the clone's
    /// `origin` is `https://<host>/<owner>/<name>`.
    pub fn forge_on(&self, host: &str, owner: &str, name: &str, seed_at: u64) -> Forge {
        let forge = self.empty_forge_on(host, owner, name);
        forge.commit(&SEED, seed_at, "seed", &[("seed.txt", Some(b"seed\n"))]);
        forge.push("main");
        forge
    }

    /// [`Self::empty_forge`] on the forge `host`.
    pub fn empty_forge_on(&self, host: &str, owner: &str, name: &str) -> Forge {
        let url = format!("https://{host}/{owner}/{name}");
        let bare = self.root.join(format!("forges/{host}/{owner}/{name}.git"));
        std::fs::create_dir_all(&bare).expect("mkdir");
        git(&bare, &["init", "-q", "--bare", "-b", "main"]);
        git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        let work = self.root.join(format!("work/{host}/{owner}/{name}"));
        std::fs::create_dir_all(&work).expect("mkdir");
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["remote", "add", "origin", &url]);
        let key = format!("url.{}.insteadOf", bare.display());
        git(&work, &["config", "--add", &key, &url]);
        Forge { url, bare, work }
    }

    /// A fork of `upstream` as `owner/name`: a bare repository cloned from
    /// the upstream's, and a working clone with `origin` the fork and
    /// `upstream` the upstream.
    pub fn fork(&self, upstream: &Forge, owner: &str, name: &str) -> Forge {
        let url = format!("https://github.com/{owner}/{name}");
        let bare = self.root.join(format!("forges/{owner}/{name}.git"));
        std::fs::create_dir_all(bare.parent().expect("parent")).expect("mkdir");
        git(
            &self.root,
            &[
                "clone",
                "-q",
                "--bare",
                &upstream.bare.display().to_string(),
                &bare.display().to_string(),
            ],
        );
        git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        git(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);
        let work = self.root.join(format!("work/{owner}/{name}"));
        std::fs::create_dir_all(work.parent().expect("parent")).expect("mkdir");
        git(
            &self.root,
            &[
                "clone",
                "-q",
                &bare.display().to_string(),
                &work.display().to_string(),
            ],
        );
        git(&work, &["remote", "set-url", "origin", &url]);
        let key = format!("url.{}.insteadOf", bare.display());
        git(&work, &["config", "--add", &key, &url]);
        git(&work, &["remote", "add", "upstream", &upstream.url]);
        let key = format!("url.{}.insteadOf", upstream.bare.display());
        git(&work, &["config", "--add", &key, &upstream.url]);
        Forge { url, bare, work }
    }

    /// Register `forge`'s working clone with the fetcher (the checkout this
    /// machine knows) and run a round of its remote.
    pub async fn track(&mut self, forge: &Forge) -> String {
        let spec = self
            .fetcher
            .register_checkout(ORG, &forge.work, "origin", None, None)
            .await
            .expect("register the checkout");
        self.remotes.insert(forge.url.clone(), spec.remote_id.clone());
        self.round(forge).await;
        spec.remote_id
    }

    /// Run a round of `forge`'s remote.
    pub async fn round(&self, forge: &Forge) {
        let remote = &self.remotes[&forge.url];
        match self.fetcher.run_round(ORG, remote).await.expect("round") {
            ah_repository_fetcher::RoundReport::Recorded { recorded, .. } => assert!(
                recorded.record.state == ah_local_db::RemoteState::Ok,
                "round of {} failed: {recorded:?}",
                forge.url
            ),
            ah_repository_fetcher::RoundReport::Deferred(reason) => panic!("deferred: {reason}"),
        }
    }

    /// The global Git configuration the fetcher's Git reads (the daemon
    /// user's own, in production).
    pub fn global_config(&self) -> PathBuf {
        self.root.join("home/gitconfig")
    }

    /// Append `text` to [`Self::global_config`].
    pub fn add_global_config(&self, text: &str) {
        use std::io::Write as _;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(self.global_config())
            .expect("open the global configuration");
        file.write_all(text.as_bytes()).expect("append");
    }

    /// An engine with counting on (and `adjust` applied to its settings).
    pub fn engine(&self, adjust: impl FnOnce(&mut EngineSettings)) -> Engine {
        let mut settings = EngineSettings {
            enabled: true,
            ..EngineSettings::default()
        };
        adjust(&mut settings);
        Engine::new(Arc::clone(&self.db), Arc::clone(&self.fetcher), settings).expect("engine")
    }
}

/// The `repo` label of `forge`.
pub fn repo(forge: &Forge) -> String {
    forge.url.trim_start_matches("https://").to_string()
}

/// `ah_vcs_author_commits` of `(repo, author, window)`.
pub fn commits(report: &Report, repo: &str, author: &str, window: &str) -> Option<u64> {
    report.value(
        "ah_vcs_author_commits",
        &[("repo", repo), ("author", author), ("window", window)],
    )
}

/// `ah_vcs_author_lines` of `(repo, author, file_type, change, window)`.
pub fn lines(
    report: &Report,
    repo: &str,
    author: &str,
    file_type: &str,
    change: &str,
    window: &str,
) -> Option<u64> {
    report.value(
        "ah_vcs_author_lines",
        &[
            ("repo", repo),
            ("author", author),
            ("file_type", file_type),
            ("change", change),
            ("window", window),
        ],
    )
}

/// Every `ah_vcs_author_lines` series of `(repo, author)` in `window`, as
/// `(file_type, change) → value`.
pub fn lines_of(
    report: &Report,
    repo: &str,
    author: &str,
    window: &str,
) -> BTreeMap<(String, String), u64> {
    report
        .series
        .iter()
        .filter(|series| series.name == "ah_vcs_author_lines")
        .filter(|series| {
            series.labels.get("repo").map(String::as_str) == Some(repo)
                && series.labels.get("author").map(String::as_str) == Some(author)
                && series.labels.get("window").map(String::as_str) == Some(window)
        })
        .map(|series| {
            (
                (
                    series.labels["file_type"].clone(),
                    series.labels["change"].clone(),
                ),
                series.value,
            )
        })
        .collect()
}
