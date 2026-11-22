// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared fixtures of the repository fetcher's integration tests: real Git
//! repositories (local bare remotes and checkouts cloned from them), a real
//! SQLite database migrated by `ah-local-db`, and a fetcher whose
//! environment is the test's own isolated one (a private global Git
//! configuration and home), so no test reads the developer's configuration
//! and none mutates the process environment.
#![allow(dead_code)]

use std::ffi::OsString;
use std::fmt::Arguments;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;

use ah_local_db::{Database, PoolConfig};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{DaemonMirrors, FetcherSettings, MirrorFilter, RepositoryFetcher};

/// A per-test log file (`target/test-logs/repository-fetcher/<name>-*.log`)
/// that stays quiet unless its test fails, then names itself and its size.
pub struct TestLog {
    file: std::fs::File,
    path: PathBuf,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let directory =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/test-logs/repository-fetcher");
        std::fs::create_dir_all(&directory).expect("create the test log directory");
        let named = tempfile::Builder::new()
            .prefix(&format!("{name}-"))
            .suffix(".log")
            .tempfile_in(&directory)
            .expect("create the test log");
        let (file, path) = named.keep().expect("keep the test log");
        Self { file, path }
    }

    pub fn record(&mut self, args: Arguments<'_>) {
        self.file.write_fmt(args).expect("write the test log");
        self.file.write_all(b"\n").expect("write the test log");
        self.file.flush().expect("flush the test log");
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = self.file.flush();
        if std::thread::panicking() {
            let size = self.file.metadata().map(|m| m.len()).unwrap_or(0);
            let mut stderr = std::io::stderr().lock();
            let _ = writeln!(stderr, "test log: {} ({size} bytes)", self.path.display());
        }
    }
}

/// The organization most tests use.
pub const ORG: &str = "org-a";

/// Run the test's own `git` in `dir`, isolated from every configuration.
pub fn git(dir: &Path, args: &[&str]) -> String {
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
            "-c",
            "protocol.file.allow=always",
        ])
        .args(args)
        .env_remove("GIT_CONFIG_COUNT")
        .env_remove("GIT_DIR")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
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

/// The absolute path of the `git` on `PATH`.
pub fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").expect("PATH"))
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH")
}

/// Write an executable script.
pub fn script(path: &Path, body: &str) {
    ah_test_process_tree::write_executable(path, body).expect("write a script");
}

/// A remote: a bare repository with one commit on `main`, and a working
/// clone of it the test pushes from.
pub struct Remote {
    pub bare: PathBuf,
    pub work: PathBuf,
}

impl Remote {
    pub fn new(root: &Path, name: &str) -> Self {
        let bare = root.join(format!("{name}.git"));
        let work = root.join(format!("{name}-work"));
        git(
            root,
            &[
                "init",
                "-q",
                "--bare",
                "-b",
                "main",
                &bare.display().to_string(),
            ],
        );
        // Let a blob-less mirror's filter be honoured by the local transport.
        git(&bare, &["config", "uploadpack.allowFilter", "true"]);
        git(
            root,
            &["init", "-q", "-b", "main", &work.display().to_string()],
        );
        let remote = Self { bare, work };
        remote.commit("first");
        remote.push("main");
        remote
    }

    /// Commit a new file on the work clone's current branch.
    pub fn commit(&self, file: &str) -> String {
        std::fs::write(self.work.join(file), format!("{file}\n")).expect("write");
        git(&self.work, &["add", "-A"]);
        git(&self.work, &["commit", "-q", "-m", file]);
        git(&self.work, &["rev-parse", "HEAD"])
    }

    /// Push `branch` (force).
    pub fn push(&self, branch: &str) {
        git(
            &self.work,
            &[
                "push",
                "-q",
                "--force",
                &self.bare.display().to_string(),
                &format!("{branch}:{branch}"),
            ],
        );
    }

    /// Delete `branch` on the remote.
    pub fn delete(&self, branch: &str) {
        git(
            &self.work,
            &[
                "push",
                "-q",
                &self.bare.display().to_string(),
                &format!(":{branch}"),
            ],
        );
    }

    /// Clone into `path` (by path) and answer it.
    pub fn clone_to(&self, path: &Path) -> PathBuf {
        let parent = path.parent().expect("parent");
        std::fs::create_dir_all(parent).expect("mkdir");
        git(
            parent,
            &[
                "clone",
                "-q",
                &self.bare.display().to_string(),
                &path.display().to_string(),
            ],
        );
        path.to_path_buf()
    }

    /// The remote's tip of `branch`.
    pub fn tip(&self, branch: &str) -> String {
        git(&self.bare, &["rev-parse", &format!("refs/heads/{branch}")])
    }
}

/// The isolated environment a test fetcher runs in: the process's, with a
/// private home and global configuration, no system configuration, and the
/// given overrides (`None` removes a variable).
pub fn base_environment(
    home: &Path,
    overrides: &[(&str, Option<&str>)],
) -> Arc<Vec<(OsString, OsString)>> {
    std::fs::create_dir_all(home).expect("home");
    let global = home.join("gitconfig");
    if !global.exists() {
        std::fs::write(&global, "").expect("global config");
    }
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            !name.starts_with("GIT_") && name != "SSH_AUTH_SOCK" && name != "SSH_ASKPASS"
        })
        .collect();
    let mut set = |name: &str, value: Option<OsString>| {
        environment.retain(|(key, _)| key != name);
        if let Some(value) = value {
            environment.push((name.into(), value));
        }
    };
    set("HOME", Some(home.into()));
    set("XDG_CONFIG_HOME", Some(home.join(".config").into()));
    set("GIT_CONFIG_GLOBAL", Some(global.into()));
    set("GIT_CONFIG_NOSYSTEM", Some("1".into()));
    for (name, value) in overrides {
        set(name, value.map(OsString::from));
    }
    Arc::new(environment)
}

/// A migrated SQLite database in `dir`.
pub async fn database(dir: &Path) -> Arc<Database> {
    Arc::new(
        Database::open_sqlite_path(&dir.join("daemon.sqlite"), &PoolConfig::default())
            .await
            .expect("open the database"),
    )
}

/// A fetcher with daemon-owned blob-less mirrors under `<dir>/mirrors`.
pub fn fetcher(
    db: Arc<Database>,
    dir: &Path,
    environment: Arc<Vec<(OsString, OsString)>>,
    git_program: Option<&Path>,
) -> RepositoryFetcher {
    let mut settings = FetcherSettings::daemon(dir.join("scratch"));
    settings.base_environment = Some(environment);
    settings.probe_timeout = std::time::Duration::from_secs(30);
    settings.fetch_timeout = std::time::Duration::from_secs(60);
    if let Some(program) = git_program {
        settings.git_program = program.to_path_buf();
    }
    RepositoryFetcher::new(
        db,
        Arc::new(DaemonMirrors::new(
            dir.join("mirrors"),
            MirrorFilter::BlobNone,
        )),
        settings,
    )
}

/// A `git` that appends its arguments, one invocation per line, to `log`,
/// then runs the real Git: the one stand-in of the round tests, which count
/// the network commands a round runs.
pub fn recording_git(dir: &Path, log: &Path) -> PathBuf {
    let wrapper = dir.join("recording-git");
    script(
        &wrapper,
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            real_git().display()
        ),
    );
    wrapper
}

/// The invocations a [`recording_git`] logged whose arguments contain the
/// whole-word subcommand `word` (and `also`, when given).
pub fn count_invocations(log: &Path, word: &str, also: Option<&str>) -> usize {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter(|line| {
            let words: Vec<&str> = line.split(' ').collect();
            words.contains(&word) && also.is_none_or(|also| words.contains(&also))
        })
        .count()
}

/// A fetcher whose rounds run as `config` says, with daemon-owned mirrors
/// under `<dir>/mirrors` maintained every `maintenance` (a day in production;
/// tests that check what maintenance drops make it every round).
pub fn configured_fetcher(
    db: Arc<Database>,
    dir: &Path,
    environment: Arc<Vec<(OsString, OsString)>>,
    git_program: Option<&Path>,
    config: &ah_repository_fetcher::FetcherConfig,
    maintenance: std::time::Duration,
) -> Arc<RepositoryFetcher> {
    let mut settings = config.round_settings(dir.join("scratch"));
    settings.base_environment = Some(environment);
    if let Some(program) = git_program {
        settings.git_program = program.to_path_buf();
    }
    Arc::new(RepositoryFetcher::new(
        db,
        Arc::new(
            DaemonMirrors::new(dir.join("mirrors"), config.filter)
                .with_maintenance_interval(maintenance),
        ),
        settings,
    ))
}

/// The stand-in for the server's set source (`ServerRepositorySet` in
/// `ah-rest-server`, which reads the catalog, tasks and sessions, applies the
/// workspace detection rules and plans enrolled workspaces' closures): it
/// answers the inputs the test sets, and expands a path to itself. What the
/// fetcher does with the inputs — the remotes that matter, excludes, tiers,
/// interests — is what these tests cover; the server's own sources are
/// covered by its tests.
#[derive(Default)]
pub struct FixedSource {
    pub inputs: std::sync::Mutex<ah_repository_fetcher::SetInputs>,
}

#[async_trait::async_trait]
impl ah_repository_fetcher::RepositorySetSource for FixedSource {
    async fn inputs(&self) -> anyhow::Result<ah_repository_fetcher::SetInputs> {
        Ok(self.inputs.lock().expect("inputs").clone())
    }

    async fn expand(
        &self,
        org_id: &str,
        path: &Path,
    ) -> anyhow::Result<Vec<ah_repository_fetcher::CheckoutCandidate>> {
        Ok(vec![checkout_candidate(org_id, path, Some(unix_now()))])
    }
}

/// A checkout candidate of `org_id` at `path`, last used at `last_used`.
pub fn checkout_candidate(
    org_id: &str,
    path: &Path,
    last_used: Option<i64>,
) -> ah_repository_fetcher::CheckoutCandidate {
    ah_repository_fetcher::CheckoutCandidate {
        org_id: org_id.to_string(),
        path: path.to_path_buf(),
        workspace_root: path.parent().map(Path::to_path_buf),
        workspace_id: None,
        last_used_unix: last_used,
    }
}

/// Seconds since the Unix epoch, now.
pub fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_secs() as i64
}

/// Poll `probe` every 50 ms until it answers `Some`, at most `limit`.
pub async fn wait_for<T, F, Fut>(limit: std::time::Duration, mut probe: F) -> Option<T>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<T>>,
{
    let deadline = std::time::Instant::now() + limit;
    loop {
        if let Some(value) = probe().await {
            return Some(value);
        }
        if std::time::Instant::now() >= deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

/// Seconds since the epoch of a timestamp the database wrote.
pub fn epoch_seconds(timestamp: &str) -> f64 {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .expect("an RFC 3339 timestamp")
        .timestamp_millis() as f64
        / 1000.0
}
