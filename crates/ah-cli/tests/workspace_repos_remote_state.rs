// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! RSF-M1 stage 4: `ah workspace repos` shows each repository's remote state
//! from the repository state fetcher's model
//! (`specs/Repository-State-Fetcher.md` § "Reading and subscribing",
//! "Surfaces"; `specs/Workspaces.md` § "`ah workspace repos`";
//! `ah_workspace_repos_shows_remote_state`).
//!
//! A workspace of two checkouts: one cloned from a local bare remote, one
//! whose remote is a closed loopback port and whose URL carries a password.
//! After the fetcher's rounds, `ah workspace repos --format json` reports the
//! first remote `ok` with its default branch, default tip and
//! `confirmed_at`, the second `unreachable` with Git's reason, and the
//! password appears nowhere in either output; with
//! `repository-fetcher.enabled = false` in the user's configuration the model
//! is shown as not being refreshed.
//!
//! # Stand-ins
//!
//! One: the daemon. Its fetcher's rounds run in this test process, through
//! the real `ah_repository_fetcher::RepositoryFetcher` with daemon-owned
//! mirrors, into a real `daemon.sqlite` the `ah` binary is pointed at
//! (`AH_DAEMON_DB_PATH`). A whole daemon would add its scheduler's timing
//! (rounds every few minutes, jitter) and nothing `ah workspace repos` reads:
//! the command reads only the database, read-only, which is exactly what the
//! daemon's fetcher writes. Everything else is real: Git repositories, the
//! `ah` binary, and its configuration loaded from a private home. Git in both
//! processes runs with no global or system configuration.

use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use ah_local_db::{Database, PoolConfig};
use ah_process_output::ReliableOutput;
use ah_repository_fetcher::{
    DaemonMirrors, FetcherSettings, MirrorFilter, RepositoryFetcher, RoundReport,
};

const ORG: &str = "org-a";
const PASSWORD: &str = "s3cret-token-value";

/// The test's own `git`, isolated from every configuration.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Repos Test",
            "-c",
            "user.email=repos@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_CONFIG_COUNT")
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

/// A loopback port nothing listens on: bound, then closed.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("address").port();
    drop(listener);
    port
}

/// The environment both the fetcher and `ah` run with: the process's, with
/// a private home, no Git configuration, and the daemon database.
fn environment(home: &Path, database: &Path) -> Vec<(OsString, OsString)> {
    let mut environment: Vec<(OsString, OsString)> = std::env::vars_os()
        .filter(|(name, _)| {
            let name = name.to_string_lossy();
            !name.starts_with("GIT_")
                && !name.starts_with("AH_")
                && name != "SSH_AUTH_SOCK"
                && name != "XDG_CONFIG_HOME"
        })
        .collect();
    for (name, value) in [
        ("HOME", home.as_os_str().to_owned()),
        ("XDG_CONFIG_HOME", home.join(".config").into_os_string()),
        ("XDG_STATE_HOME", home.join(".local/state").into_os_string()),
        ("AH_HOME", home.join("ah-home").into_os_string()),
        ("AH_DAEMON_DB_PATH", database.as_os_str().to_owned()),
        ("GIT_CONFIG_GLOBAL", OsString::from("/dev/null")),
        ("GIT_CONFIG_NOSYSTEM", OsString::from("1")),
        ("GIT_TERMINAL_PROMPT", OsString::from("0")),
    ] {
        environment.push((OsString::from(name), value));
    }
    environment
}

/// Run `ah workspace repos <workspace> [--format json]` in `environment`.
fn workspace_repos(
    environment: &[(OsString, OsString)],
    workspace: &Path,
    json: bool,
) -> (bool, String, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command.env_clear().envs(environment.iter().cloned());
    command.args(["workspace", "repos"]).arg(workspace);
    if json {
        command.args(["--format", "json"]);
    }
    let output = command.reliable_output().expect("run ah");
    (
        output.status.success(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The `fetcher` object of `remote` of the repository at `path` in `report`.
fn fetcher_state<'a>(
    report: &'a serde_json::Value,
    path: &str,
    remote: &str,
) -> &'a serde_json::Value {
    let repo = report
        .as_array()
        .expect("an array of repositories")
        .iter()
        .find(|repo| repo["path"] == path)
        .unwrap_or_else(|| panic!("no repository {path} in {report:#}"));
    let remote = repo["remotes"]
        .as_array()
        .expect("remotes")
        .iter()
        .find(|entry| entry["name"] == remote)
        .unwrap_or_else(|| panic!("no remote {remote} of {path} in {report:#}"));
    &remote["fetcher"]
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ah_workspace_repos_shows_remote_state() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().canonicalize().expect("canonical temporary directory");
    let home = root.join("home");
    std::fs::create_dir_all(home.join(".config")).expect("home");
    let database_path = root.join("daemon.sqlite");

    // A local bare remote with a commit on `main`, and the workspace.
    let bare = root.join("remote.git");
    git(
        &root,
        &[
            "init",
            "-q",
            "--bare",
            "-b",
            "main",
            &bare.display().to_string(),
        ],
    );
    let seed = root.join("seed");
    git(
        &root,
        &["init", "-q", "-b", "main", &seed.display().to_string()],
    );
    std::fs::write(seed.join("README"), "first\n").expect("write");
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-q", "-m", "first"]);
    git(
        &seed,
        &["push", "-q", &bare.display().to_string(), "main:main"],
    );
    let tip = git(&bare, &["rev-parse", "refs/heads/main"]);

    let workspace = root.join("ws");
    std::fs::create_dir_all(&workspace).expect("workspace");
    std::fs::write(workspace.join(".ah-workspace"), "").expect("marker");
    let app = workspace.join("app");
    git(
        &root,
        &[
            "clone",
            "-q",
            &bare.display().to_string(),
            &app.display().to_string(),
        ],
    );
    let dead = workspace.join("dead");
    git(
        &root,
        &["init", "-q", "-b", "main", &dead.display().to_string()],
    );
    let dead_url = format!(
        "http://owner:{PASSWORD}@127.0.0.1:{}/dead.git",
        closed_port()
    );
    git(&dead, &["remote", "add", "origin", &dead_url]);

    let environment = environment(&home, &database_path);

    // No daemon database yet: the command still lists the repositories, with
    // no model, and does not create the database (it opens it read-only and
    // never migrates it; the daemon owns it).
    let (ok, stdout, stderr) = workspace_repos(&environment, &workspace, true);
    assert!(
        ok,
        "ah workspace repos without a daemon database failed: {stderr}"
    );
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("JSON");
    assert_eq!(
        *fetcher_state(&report, "app", "origin"),
        serde_json::Value::Null
    );
    assert!(
        !database_path.exists(),
        "ah workspace repos created the daemon database"
    );

    // The daemon's fetcher (the stand-in, file header): one round of each.
    let db = Arc::new(
        Database::open_sqlite_path(&database_path, &PoolConfig::default())
            .await
            .expect("open the daemon database"),
    );
    let mut settings = FetcherSettings::daemon(root.join("fetcher/.scratch"));
    settings.base_environment = Some(Arc::new(environment.clone()));
    settings.probe_timeout = Duration::from_secs(30);
    settings.fetch_timeout = Duration::from_secs(60);
    settings.low_priority = false;
    let fetcher = RepositoryFetcher::new(
        Arc::clone(&db),
        Arc::new(DaemonMirrors::new(
            root.join("fetcher"),
            MirrorFilter::BlobNone,
        )),
        settings,
    );
    for checkout in [&app, &dead] {
        let spec = fetcher
            .register_checkout(ORG, checkout, "origin", Some(&workspace), None)
            .await
            .expect("register the checkout's remote");
        let report = fetcher.run_round(ORG, &spec.key.remote_id()).await.expect("a round runs");
        assert!(matches!(report, RoundReport::Recorded { .. }), "{report:?}");
    }
    drop(fetcher);
    drop(db);

    // JSON: the model of each remote.
    let (ok, stdout, stderr) = workspace_repos(&environment, &workspace, true);
    assert!(ok, "ah workspace repos failed: {stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("JSON");
    let app_state = fetcher_state(&report, "app", "origin");
    assert_eq!(app_state["state"], "ok", "{report:#}");
    assert_eq!(app_state["default_branch"], "main");
    assert_eq!(app_state["default_tip"], tip.as_str());
    assert!(app_state["confirmed_at"].is_string(), "{app_state:#}");
    assert!(app_state["next_due_at"].is_string(), "{app_state:#}");
    assert_eq!(app_state["error"], serde_json::Value::Null);
    assert_eq!(app_state["refreshing"], true);
    let dead_state = fetcher_state(&report, "dead", "origin");
    assert_eq!(dead_state["state"], "unreachable", "{report:#}");
    assert!(
        dead_state["error"].as_str().is_some_and(|error| !error.is_empty()),
        "Git's reason is reported: {dead_state:#}"
    );
    assert_eq!(dead_state["confirmed_at"], serde_json::Value::Null);
    assert_eq!(dead_state["default_branch"], serde_json::Value::Null);

    // Text: the same state, below each repository.
    let (ok, text, stderr) = workspace_repos(&environment, &workspace, false);
    assert!(ok, "ah workspace repos failed: {stderr}");
    assert!(
        text.contains(&format!("  origin: ok; default main at {}", &tip[..12])),
        "{text}"
    );
    assert!(text.contains("  origin: unreachable ("), "{text}");

    // Nothing secret in either form.
    for output in [&stdout, &text, &stderr] {
        assert!(
            !output.contains(PASSWORD),
            "the password was printed:\n{output}"
        );
    }

    // With background fetching off in the user's configuration, the model
    // keeps its last state and is marked as not being refreshed.
    // `AH_HOME` is set (above), so the user file is `$AH_HOME/config.toml`
    // (`specs/Configuration.md` § "Choosing the user configuration
    // location"), not the per-platform default.
    let user_config = home.join("ah-home/config.toml");
    std::fs::create_dir_all(user_config.parent().expect("parent")).expect("config dir");
    std::fs::write(&user_config, "[repository-fetcher]\nenabled = false\n").expect("config");
    let (ok, stdout, stderr) = workspace_repos(&environment, &workspace, true);
    assert!(ok, "ah workspace repos failed: {stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("JSON");
    let app_state = fetcher_state(&report, "app", "origin");
    assert_eq!(app_state["state"], "ok");
    assert_eq!(app_state["refreshing"], false, "{app_state:#}");
    let (_, text, _) = workspace_repos(&environment, &workspace, false);
    assert!(text.contains("not being refreshed"), "{text}");

    // A user file that does not load at all (here a duration written as a
    // number, which the schema refuses) is dropped whole by the loader, the
    // user's `exclude` with it, so the daemon's fetcher is off rather than
    // running on defaults.
    std::fs::write(
        &user_config,
        "[repository-fetcher]\nexclude = [\"**\"]\ninterval = 300\n",
    )
    .expect("config");
    let (ok, stdout, stderr) = workspace_repos(&environment, &workspace, true);
    assert!(ok, "ah workspace repos failed: {stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("JSON");
    assert_eq!(
        fetcher_state(&report, "app", "origin")["refreshing"],
        false,
        "{report:#}"
    );
    std::fs::write(&user_config, "[repository-fetcher]\nenabled = false\n").expect("config");

    // A remote the fetcher has no model of reports none.
    let fresh = workspace.join("fresh");
    git(
        &root,
        &["init", "-q", "-b", "main", &fresh.display().to_string()],
    );
    git(
        &fresh,
        &[
            "remote",
            "add",
            "origin",
            &root.join("elsewhere.git").display().to_string(),
        ],
    );
    let (ok, stdout, stderr) = workspace_repos(&environment, &workspace, true);
    assert!(ok, "{stderr}");
    let report: serde_json::Value = serde_json::from_str(&stdout).expect("JSON");
    assert_eq!(
        *fetcher_state(&report, "fresh", "origin"),
        serde_json::Value::Null
    );
}
