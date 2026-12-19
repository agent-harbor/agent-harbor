// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The CLD-M3 launcher and preflight against real processes, files and an
//! HTTP server (`specs/3rd-Party-Agents/Claude-Code-Web.md` § "Design:
//! preflight, launcher and depletion policy (CLD-M3)").
//!
//! # Mocks
//!
//! * **A fake `claude`** (a shell script written per test) stands in for
//!   Claude Code. A real `claude --cloud` creates a session in a real account
//!   and spends its usage; no account is cleared for that yet (the live
//!   launch is CLD-M3's operator-cleared check). The script refuses to run
//!   without a terminal on stdout, as the real one does, so the pty route is
//!   what is tested, and it prints the three lines of the verified surface.
//! * **The cloud-session API** is the fixture server of `tests/common` (a
//!   real HTTP server on 127.0.0.1). Session lists and rate-limit readings
//!   are the scrubbed real captures; the two GitHub answers are hand-made in
//!   the shapes read from the 2.1.322 binary (`fixtures/README.md`), since
//!   no live GitHub answer was captured.
//! * **The canary** is a [`PreflightEnv`] answer in the preflight tests: its
//!   real form launches a session (the launcher tests above cover that half),
//!   and the canary's own evaluation is unit-tested in `preflight.rs`.
//!   `canary_passes_on_push_and_the_launch_host_deletes_it` runs the host's
//!   half for real ([`run_canary`]: real `git ls-remote` and `git push
//!   --delete`) against a local bare repository standing in for GitHub. The
//!   cloud session is a closure that pushes with real git; the GitHub proxy
//!   that refuses a session's deletions is a `pre-receive` hook that refuses
//!   deletions of pushes marked as the session's (`AH_TEST_SESSION_PUSH`),
//!   since no cloud session or proxy can run in a test.
//! * The account's login is a real config dir in a temp dir, read through
//!   [`StaticLogins`] rather than the vault, which CLD-M1 provides.
//! * The scratch and shared-clone repositories are real git repositories in
//!   temp dirs (`file://` remotes), so `git clone`, `fetch` and `checkout`
//!   run for real.

mod common;

use ah_process_output::ReliableOutput as _;

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use ah_claude_cloud::api::EventsPage;
use ah_claude_cloud::launcher::{
    LAUNCH_BRANCH, LaunchError, clone_dir_for, launch_in_pty, lock_clone, prepare_clone,
    seed_onboarding, seed_trust,
};
use ah_claude_cloud::login::{
    AccountLogin, AccountLogins, LoginError, REQUIRED_SCOPES, StaticLogins,
};
use ah_claude_cloud::preflight::{
    CANARY, CanaryRemote, CanaryRun, CanarySession, GITHUB, HEADROOM, LOGIN, PreflightEnv,
    PreflightRequest, REPO_ACCESS, canary_branch, evaluate_canary, newest_rate_limit, run_canary,
    run_preflight,
};
use ah_claude_cloud::state::CloudState;
use ah_claude_cloud::token::TokenSource;
use ah_claude_cloud::usage::{SessionShare, reading_from_rate_limit_info};
use ah_claude_cloud::{CloudClient, CloudError};
use ah_domain_types::cloud_account::{CloudAccountUsageRecord, CloudCheckStatus};
use common::{FAR_FUTURE_MS, FixtureServer, Route, fixture};

// ---------------------------------------------------------------------------
// The launcher

/// Writes an executable fake `claude` into `dir` running `body` (POSIX sh).
fn fake_claude(dir: &Path, body: &str) -> PathBuf {
    let path = dir.join("claude");
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    path
}

/// The three lines, printed only on a terminal (the real CLI's refusal
/// otherwise), after logging what the launcher gave it.
const PRINTS_THE_THREE_LINES: &str = r#"
if [ ! -t 1 ]; then echo "Error: --cloud requires an interactive terminal." >&2; exit 1; fi
{
  echo "args=$*"
  echo "cwd=$(pwd)"
  echo "config=$CLAUDE_CONFIG_DIR"
  echo "token=${CLAUDE_CODE_OAUTH_TOKEN-unset}"
  echo "apikey=${ANTHROPIC_API_KEY-unset}"
} > "$CLAUDE_CONFIG_DIR/fake-claude.log"
printf '\033[2KCreated cloud session: Fix the flaky test\r\n'
printf 'View: https://claude.ai/code/session_01FakeLaunch?from=cli&m=0\r\n'
printf 'Resume with: claude --teleport session_01FakeLaunch\r\n'
exit 0
"#;

/// Claude Code 2.1.322's first run on a config dir that has not completed
/// onboarding (captured on m1-mini on 2026-12-10,
/// `~/ah/cloud-ops/captures/2026-12-10-claude-first-run-screen.txt`): the
/// banner, "Let's get started." and the theme picker, which then waits for
/// input. With onboarding done it prints the three lines.
const FIRST_RUN_UNLESS_ONBOARDED: &str = r#"
if [ ! -t 1 ]; then echo "Error: --cloud requires an interactive terminal." >&2; exit 1; fi
if ! grep -q '"hasCompletedOnboarding": *true' "$CLAUDE_CONFIG_DIR/.claude.json" 2>/dev/null; then
  printf 'Welcome to Claude Code v2.1.322\r\n\r\nLet'"'"'s get started.\r\n'
  printf 'Choose the text style that looks best with your terminal\r\n'
  sleep 600
fi
printf 'Created cloud session: Fix the flaky test\r\n'
printf 'View: https://claude.ai/code/session_01FakeLaunch?from=cli&m=0\r\n'
printf 'Resume with: claude --teleport session_01FakeLaunch\r\n'
exit 0
"#;

/// CLD-M6 (live, 2026-12-10): a fresh `CLAUDE_CONFIG_DIR` stopped `claude
/// --cloud` at its first-run screens under the pty until the 180 s launch
/// timeout. The launcher seeds the onboarding (`hasCompletedOnboarding`, a
/// theme) before each run, and a first-run screen that still shows ends the
/// run at once as `onboarding_required`, never a timeout.
#[test]
fn a_fresh_config_dir_is_onboarded_and_a_first_run_screen_is_named() {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), FIRST_RUN_UNLESS_ONBOARDED);
    let config = tmp.path().join("fresh-account");
    std::fs::create_dir_all(&config).unwrap();
    let clone = tmp.path().join("clone");
    std::fs::create_dir_all(&clone).unwrap();

    // Not seeded: the first-run screen is named well before the timeout.
    let started = std::time::Instant::now();
    let error = launch_in_pty(&claude, "task", &clone, &config, Duration::from_secs(60))
        .expect_err("the first-run screen stops the launch");
    assert_eq!(error.code(), "onboarding_required", "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "named, not timed out"
    );

    // Seeded (keeping what the file holds): the launch goes through.
    std::fs::write(
        config.join(".claude.json"),
        r#"{"projects":{"x":{}},"theme":"light"}"#,
    )
    .unwrap();
    seed_onboarding(&config).unwrap();
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(config.join(".claude.json")).unwrap())
            .unwrap();
    assert_eq!(state["hasCompletedOnboarding"], true);
    assert_eq!(state["theme"], "light", "an existing theme is kept");
    assert!(state["projects"]["x"].is_object());
    let session = launch_in_pty(&claude, "task", &clone, &config, Duration::from_secs(60))
        .expect("an onboarded dir launches");
    assert_eq!(session.session_id, "session_01FakeLaunch");
}

#[test]
fn launcher_reads_the_three_lines_from_a_fake_claude_under_a_pty() {
    let tmp = tempfile::tempdir().unwrap();
    let claude = fake_claude(tmp.path(), PRINTS_THE_THREE_LINES);
    let config = tmp.path().join("acct");
    std::fs::create_dir_all(&config).unwrap();
    let clone = tmp.path().join("clone");
    std::fs::create_dir_all(&clone).unwrap();
    // SAFETY-free: the child's environment is built by the launcher; the
    // test process's own variables are what must not leak into it.
    let session = launch_in_pty(
        &claude,
        "do the task",
        &clone,
        &config,
        Duration::from_secs(20),
    )
    .expect("the fake claude prints the three lines");
    assert_eq!(session.session_id, "session_01FakeLaunch");
    assert_eq!(session.title, "Fix the flaky test");
    assert_eq!(
        session.url,
        "https://claude.ai/code/session_01FakeLaunch?from=cli&m=0"
    );
    let log = std::fs::read_to_string(config.join("fake-claude.log")).unwrap();
    assert!(log.contains("args=--cloud do the task"), "{log}");
    assert!(log.contains(&format!("cwd={}", clone.display())), "{log}");
    assert!(
        log.contains(&format!("config={}", config.display())),
        "{log}"
    );
    assert!(
        log.contains("token=unset") && log.contains("apikey=unset"),
        "{log}"
    );
}

#[test]
fn launcher_refuses_a_run_without_the_lines_the_trust_question_and_a_hang() {
    let tmp = tempfile::tempdir().unwrap();
    let config = tmp.path().join("acct");
    std::fs::create_dir_all(&config).unwrap();
    let cwd = tmp.path();

    let failing = fake_claude(
        cwd,
        r#"echo "Error: Unable to get organization UUID"; exit 1"#,
    );
    match launch_in_pty(&failing, "t", cwd, &config, Duration::from_secs(20)) {
        Err(LaunchError::Failed { exit, last_line }) => {
            assert_eq!(exit, 1);
            assert_eq!(last_line, "Error: Unable to get organization UUID");
        }
        other => panic!("{other:?}"),
    }

    let trust = fake_claude(
        cwd,
        r#"echo "Do you trust the files in this folder?"; sleep 30"#,
    );
    let started = std::time::Instant::now();
    assert!(matches!(
        launch_in_pty(&trust, "t", cwd, &config, Duration::from_secs(20)),
        Err(LaunchError::UntrustedDirectory(_))
    ));
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the trust question ends the run at once"
    );

    // A hang is killed at the deadline, with its own child process.
    let pid_file = tmp.path().join("child.pid");
    let hang = fake_claude(
        cwd,
        &format!("sleep 60 & echo $! > {}; wait", pid_file.display()),
    );
    let started = std::time::Instant::now();
    assert_eq!(
        launch_in_pty(&hang, "t", cwd, &config, Duration::from_secs(2)).unwrap_err(),
        LaunchError::Timeout(2)
    );
    assert!(started.elapsed() < Duration::from_secs(10));
    let child: i32 = std::fs::read_to_string(&pid_file).unwrap().trim().parse().unwrap();
    std::thread::sleep(Duration::from_millis(300));
    // SAFETY: signal 0 only checks that the process exists.
    let alive = unsafe { libc::kill(child, 0) } == 0;
    assert!(!alive, "the timed-out run's process group is killed");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@example.com")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@example.com")
        .reliable_output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A bare repository with `main` (two commits) and a `topic` branch.
fn upstream(tmp: &Path) -> (PathBuf, String, String) {
    let work = tmp.join("work");
    std::fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q", "-b", "main"]);
    std::fs::write(work.join("a"), "1").unwrap();
    git(&work, &["add", "a"]);
    git(&work, &["commit", "-q", "-m", "one"]);
    git(&work, &["checkout", "-q", "-b", "topic"]);
    std::fs::write(work.join("b"), "2").unwrap();
    git(&work, &["add", "b"]);
    git(&work, &["commit", "-q", "-m", "topic"]);
    let topic = git(&work, &["rev-parse", "HEAD"]);
    git(&work, &["checkout", "-q", "main"]);
    std::fs::write(work.join("a"), "3").unwrap();
    git(&work, &["commit", "-q", "-am", "two"]);
    let main = git(&work, &["rev-parse", "HEAD"]);
    let bare = tmp.join("upstream.git");
    git(
        tmp,
        &[
            "clone",
            "-q",
            "--bare",
            work.to_str().unwrap(),
            bare.to_str().unwrap(),
        ],
    );
    (bare, main, topic)
}

#[test]
fn one_shared_clone_per_repository_follows_the_remote() {
    let tmp = tempfile::tempdir().unwrap();
    let (bare, main, topic) = upstream(tmp.path());
    let url = format!("file://{}", bare.display());
    let clones = tmp.path().join("clones");
    let dir = clone_dir_for(&clones, &url).unwrap();
    assert!(dir.starts_with(clones.join("local")));
    let _lock = lock_clone(&dir).unwrap();
    assert_eq!(
        prepare_clone(&dir, &url, None).unwrap(),
        main,
        "the default branch's tip"
    );
    assert_eq!(
        git(&dir, &["rev-parse", "--abbrev-ref", "HEAD"]),
        LAUNCH_BRANCH
    );
    assert_eq!(
        prepare_clone(&dir, &url, Some("topic")).unwrap(),
        topic,
        "a remote branch"
    );
    assert_eq!(
        prepare_clone(&dir, &url, Some(&main[..10])).unwrap(),
        main,
        "a commit"
    );
    assert!(matches!(
        prepare_clone(&dir, &url, Some("--upload-pack=x")),
        Err(LaunchError::Git(_))
    ));
    assert!(matches!(
        prepare_clone(&dir, &url, Some("nope")),
        Err(LaunchError::Git(_))
    ));
    // The trust entry goes into the account's own .claude.json.
    let config = tmp.path().join("acct");
    seed_trust(&config, &dir).unwrap();
    let text = std::fs::read_to_string(config.join(".claude.json")).unwrap();
    assert!(text.contains("hasTrustDialogAccepted"));
}

// ---------------------------------------------------------------------------
// The preflight

const ORG: &str = "org-11111111-2222";
const NOW: i64 = 1_795_000_000_000;

/// A config dir with the fixture token, the full scopes and an organization.
fn account_dir(tmp: &Path) -> AccountLogin {
    let (_keep, credentials) = common::config_dir_with_credentials(FAR_FUTURE_MS);
    let dir = tmp.join("acct-a");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::copy(&credentials, dir.join(".credentials.json")).unwrap();
    std::fs::write(
        dir.join(".claude.json"),
        serde_json::json!({"oauthAccount": {"organizationUuid": ORG}}).to_string(),
    )
    .unwrap();
    ah_claude_cloud::login::read_login("acct-a", &dir).unwrap()
}

struct TestEnv {
    logins: StaticLogins,
    base: url::Url,
    now_ms: i64,
    canary: Result<CanaryRun, String>,
    canary_calls: AtomicUsize,
    reading: Mutex<Option<CloudAccountUsageRecord>>,
}

impl PreflightEnv for TestEnv {
    fn now_ms(&self) -> i64 {
        self.now_ms
    }
    fn login(&self, account: &str) -> Result<AccountLogin, LoginError> {
        self.logins.login(account)
    }
    fn client(&self, login: &AccountLogin) -> Result<CloudClient, CloudError> {
        CloudClient::new(
            self.base.clone(),
            &TokenSource::CredentialsFile(login.config_dir.join(".credentials.json")),
        )
    }
    async fn canary(&self, _login: &AccountLogin) -> Result<CanaryRun, String> {
        self.canary_calls.fetch_add(1, Ordering::SeqCst);
        self.canary.clone()
    }
    async fn reading(&self, _account: &str) -> Option<CloudAccountUsageRecord> {
        self.reading.lock().unwrap().clone()
    }
}

fn good_canary() -> Result<CanaryRun, String> {
    Ok(CanaryRun {
        session_id: Some("session_01Canary".into()),
        state: Some(CloudState::Finished),
        branch_recorded: true,
        push_seen: true,
        branch_listed: true,
        host_delete: Some(Ok(())),
        branch_still_listed: false,
    })
}

/// The newest reading of the real capture `real_events_s1_desc_page1.json`
/// (seq 658: five_hour 0.19, seven_day 0.32), and when it was observed.
fn real_reading() -> (CloudAccountUsageRecord, i64) {
    let page: EventsPage =
        serde_json::from_str(&fixture("real_events_s1_desc_page1.json")).unwrap();
    let (info, observed) = newest_rate_limit(&page.data).expect("the capture has a reading");
    let observed = observed.expect("the event has a created_at");
    let reading = reading_from_rate_limit_info(info, "acct-a", "host-1", observed, "session:s1")
        .expect("unifiedWindows");
    (reading, observed)
}

fn request(repos: &[&str], batch: u32) -> PreflightRequest {
    PreflightRequest {
        account: "acct-a".into(),
        host: "host-1".into(),
        repos: repos.iter().map(|r| (*r).to_owned()).collect(),
        batch_size: batch,
        floor: 0.05,
        share: SessionShare {
            value: 0.003,
            source: "configured".into(),
        },
    }
}

fn routes(github: Route, repo: Route) -> Vec<Route> {
    vec![
        Route::get("/v1/code/sessions", 200, fixture("real_list_page3.json")),
        github,
        repo,
    ]
}

fn github_route(file: &str) -> Route {
    Route::get(
        &format!("/api/oauth/organizations/{ORG}/sync/github/auth"),
        200,
        fixture(file),
    )
}

fn repo_route(status: u16, file: &str) -> Route {
    Route::get(
        &format!("/api/oauth/organizations/{ORG}/code/repos/example-org/demo-repo"),
        status,
        fixture(file),
    )
}

fn statuses(
    record: &ah_domain_types::cloud_account::CloudPreflightRecord,
) -> Vec<(String, CloudCheckStatus)> {
    record.checks.iter().map(|c| (c.name.clone(), c.status)).collect()
}

/// CLD-M3's `preflight_catches_missing_github_connection`: an account whose
/// claude.ai login has no GitHub connection fails the `github` check by
/// name, the later checks are skipped, and no canary is launched.
#[tokio::test]
async fn preflight_catches_missing_github_connection() {
    let tmp = tempfile::tempdir().unwrap();
    let login = account_dir(tmp.path());
    let server = FixtureServer::start(routes(
        github_route("github_auth_not_connected.json"),
        repo_route(200, "repo_access_installed.json"),
    ))
    .await;
    let env = TestEnv {
        logins: StaticLogins::new().with(login),
        base: server.base.clone(),
        now_ms: NOW,
        canary: good_canary(),
        canary_calls: AtomicUsize::new(0),
        reading: Mutex::new(None),
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 1),
    )
    .await;
    assert!(!record.passed);
    assert_eq!(record.failed_check, GITHUB);
    assert_eq!(
        statuses(&record),
        vec![
            (LOGIN.into(), CloudCheckStatus::Passed),
            (GITHUB.into(), CloudCheckStatus::Failed),
            (REPO_ACCESS.into(), CloudCheckStatus::Skipped),
            (CANARY.into(), CloudCheckStatus::Skipped),
            (HEADROOM.into(), CloudCheckStatus::Skipped),
        ]
    );
    assert!(
        record.checks[1].detail.contains("no GitHub connection"),
        "{:?}",
        record.checks[1]
    );
    assert_eq!(
        env.canary_calls.load(Ordering::SeqCst),
        0,
        "no canary after a failed check"
    );
    record.validate().expect("the record is storable");
    // The GitHub call carries the organization header and the bearer token.
    let call = server
        .requests()
        .into_iter()
        .find(|r| r.path.ends_with("/sync/github/auth"))
        .expect("the github check called the API");
    assert_eq!(call.header("x-organization-uuid"), Some(ORG));
    assert_eq!(
        call.header("authorization"),
        Some(format!("Bearer {}", common::TOKEN).as_str())
    );
    // No token in the record.
    assert!(!serde_json::to_string(&record).unwrap().contains(common::TOKEN));
}

#[tokio::test]
async fn preflight_passes_with_a_fresh_real_reading_and_names_repo_access_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let login = account_dir(tmp.path());
    let (reading, observed) = real_reading();

    let server = FixtureServer::start(routes(
        github_route("github_auth_connected.json"),
        repo_route(200, "repo_access_installed.json"),
    ))
    .await;
    let env = TestEnv {
        logins: StaticLogins::new().with(login.clone()),
        base: server.base.clone(),
        now_ms: observed + 60_000,
        canary: good_canary(),
        canary_calls: AtomicUsize::new(0),
        reading: Mutex::new(Some(reading.clone())),
    };
    let record = run_preflight(
        &env,
        &request(&["git@github.com:Example-Org/demo-repo.git"], 10),
    )
    .await;
    assert!(record.passed, "{:#?}", record.checks);
    assert_eq!(
        record.repos,
        vec!["github.com/example-org/demo-repo".to_owned()]
    );
    assert!(record.checks.iter().all(|c| c.status == CloudCheckStatus::Passed));
    let headroom = record.checks.iter().find(|c| c.name == HEADROOM).unwrap();
    assert!(
        headroom.detail.contains("seven_day 32.0%"),
        "{}",
        headroom.detail
    );
    assert_eq!(env.canary_calls.load(Ordering::SeqCst), 1);

    // A stale reading (16 minutes old) is never assumed.
    let env = TestEnv {
        now_ms: observed + 16 * 60_000,
        canary_calls: AtomicUsize::new(0),
        ..env
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 10),
    )
    .await;
    assert_eq!(record.failed_check, HEADROOM);

    // The app check answering "GitHub not connected" fails repo-access.
    let server = FixtureServer::start(routes(
        github_route("github_auth_connected.json"),
        repo_route(401, "repo_access_401_github_not_connected.json"),
    ))
    .await;
    let env = TestEnv {
        base: server.base.clone(),
        canary_calls: AtomicUsize::new(0),
        ..env
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 1),
    )
    .await;
    assert_eq!(record.failed_check, REPO_ACCESS);
    assert!(
        record.checks[2].detail.contains("no GitHub connection"),
        "{:?}",
        record.checks[2]
    );
    assert_eq!(env.canary_calls.load(Ordering::SeqCst), 0);

    // An undetermined install state fails closed.
    let server = FixtureServer::start(routes(
        github_route("github_auth_connected.json"),
        repo_route(200, "repo_access_undetermined.json"),
    ))
    .await;
    let env = TestEnv {
        base: server.base.clone(),
        ..env
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 1),
    )
    .await;
    assert_eq!(record.failed_check, REPO_ACCESS);
    assert!(record.checks[2].detail.contains("undetermined"));

    // A canary that cannot push fails `canary`, naming the attach approval.
    let server = FixtureServer::start(routes(
        github_route("github_auth_connected.json"),
        repo_route(200, "repo_access_installed.json"),
    ))
    .await;
    let env = TestEnv {
        base: server.base.clone(),
        canary: Ok(CanaryRun {
            state: Some(CloudState::WaitingGithub),
            branch_recorded: false,
            push_seen: false,
            branch_listed: false,
            host_delete: None,
            ..good_canary().unwrap()
        }),
        ..env
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 1),
    )
    .await;
    assert_eq!(record.failed_check, CANARY);
    assert!(record.checks[3].detail.contains("repository-attach"));
}

#[tokio::test]
async fn preflight_refuses_a_setup_token_login_before_any_request() {
    let tmp = tempfile::tempdir().unwrap();
    let mut login = account_dir(tmp.path());
    login.scopes = vec!["user:inference".into()];
    assert_ne!(login.scopes, REQUIRED_SCOPES.map(String::from).to_vec());
    let server = FixtureServer::start(vec![]).await;
    let env = TestEnv {
        logins: StaticLogins::new().with(login),
        base: server.base.clone(),
        now_ms: NOW,
        canary: good_canary(),
        canary_calls: AtomicUsize::new(0),
        reading: Mutex::new(None),
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 1),
    )
    .await;
    assert_eq!(record.failed_check, LOGIN);
    assert!(record.checks[0].detail.contains("setup-token"));
    assert!(
        server.requests().is_empty(),
        "nothing is sent with a login that cannot work"
    );

    // An account without login material fails `login` too.
    let env = TestEnv {
        logins: StaticLogins::new(),
        ..env
    };
    let record = run_preflight(
        &env,
        &request(&["https://github.com/example-org/demo-repo"], 1),
    )
    .await;
    assert_eq!(record.failed_check, LOGIN);
}

#[test]
fn a_real_rate_limit_event_is_a_reading() {
    let (reading, observed) = real_reading();
    assert_eq!(observed, 1_795_168_999_580, "2026-11-20T10:03:19.580Z");
    let five = reading.five_hour.unwrap();
    let seven = reading.seven_day.unwrap();
    assert_eq!(
        (five.utilization, five.resets_at_ms),
        (0.19, Some(1_795_177_200_000))
    );
    assert_eq!(
        (seven.utilization, seven.resets_at_ms),
        (0.32, Some(1_795_744_800_000))
    );
    assert_eq!(seven.status, "allowed");
}

// ---------------------------------------------------------------------------
// The canary's host half

/// A `pre-receive` hook refusing deletions: of every push when `all`, else
/// only of pushes marked `AH_TEST_SESSION_PUSH=1` (the cloud session's,
/// through its GitHub proxy).
#[cfg(unix)]
fn refuse_deletions(bare: &Path, all: bool) {
    let guard = if all {
        String::new()
    } else {
        "[ \"$AH_TEST_SESSION_PUSH\" = 1 ] || exit 0\n".to_owned()
    };
    let hook = bare.join("hooks/pre-receive");
    std::fs::write(
        &hook,
        format!(
            "#!/bin/sh\n{guard}while read old new ref; do\n  case \"$new\" in 0000000000000000000000000000000000000000)\n    echo \"deleting $ref is refused\" >&2; exit 1;;\n  esac\ndone\n"
        ),
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// The fake cloud session: a clone of `bare` that pushes the default
/// branch's tip as `branch` (when `push`), then tries to delete it as the
/// canary prompt once asked, and is refused by the proxy.
#[cfg(unix)]
fn fake_session(tmp: &Path, bare: &Path, branch: &str, push: bool) -> CanarySession {
    let work = tmp.join(format!("session-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&work);
    git(
        tmp,
        &[
            "clone",
            "-q",
            bare.to_str().unwrap(),
            work.to_str().unwrap(),
        ],
    );
    let session_git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(&work)
            .args(args)
            .env("AH_TEST_SESSION_PUSH", "1")
            .reliable_output()
            .unwrap()
    };
    if push {
        let pushed = session_git(&["push", "-q", "origin", &format!("main:refs/heads/{branch}")]);
        assert!(
            pushed.status.success(),
            "{}",
            String::from_utf8_lossy(&pushed.stderr)
        );
        let deleted = session_git(&["push", "-q", "origin", "--delete", branch]);
        assert!(
            !deleted.status.success(),
            "the proxy refuses a session's deletion"
        );
    }
    CanarySession {
        session_id: Some("session_01Canary".into()),
        state: Some(CloudState::Finished),
        branch_recorded: push,
        push_seen: push,
    }
}

/// CLD-M6: cloud sessions can push but cannot delete branches (their GitHub
/// proxy refuses deletions and tags; measured in the November 2026 manual
/// run). The canary passes when the session pushed `claude/canary-<account>`
/// and the launch host, with its own git credentials, deleted it. A delete
/// the host cannot make fails the check and names the branch. A leftover
/// branch from an earlier run is deleted before the session starts, so it
/// can never stand in for a push the session did not make.
#[cfg(unix)]
#[tokio::test]
async fn canary_passes_on_push_and_the_launch_host_deletes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let (bare, _main, _topic) = upstream(tmp.path());
    refuse_deletions(&bare, false);
    let branch = canary_branch("acct-a");
    let remote = CanaryRemote::new(bare.to_str().unwrap()).unwrap();

    let run = run_canary(&remote, &branch, || async {
        Ok(fake_session(tmp.path(), &bare, &branch, true))
    })
    .await
    .unwrap();
    assert!(run.branch_listed, "{run:?}");
    assert_eq!(run.host_delete, Some(Ok(())));
    assert!(!run.branch_still_listed);
    let detail = evaluate_canary("acct-a", Ok(&run)).unwrap();
    assert!(detail.contains("the launch host deleted it"), "{detail}");
    assert!(!remote.listed(&branch).unwrap(), "the branch is gone");

    // A leftover branch (an earlier run whose delete failed) is deleted
    // first: a session that does not push then fails the check.
    git(
        tmp.path(),
        &[
            "--git-dir",
            bare.to_str().unwrap(),
            "update-ref",
            &format!("refs/heads/{branch}"),
            "refs/heads/main",
        ],
    );
    assert!(remote.listed(&branch).unwrap());
    let run = run_canary(&remote, &branch, || async {
        Ok(fake_session(tmp.path(), &bare, &branch, false))
    })
    .await
    .unwrap();
    assert!(!run.branch_listed, "{run:?}");
    assert!(evaluate_canary("acct-a", Ok(&run)).unwrap_err().contains("did not push"));

    // A remote that refuses the host's deletion too: the check fails and
    // names the branch, which stays listed.
    let protected_dir = tempfile::tempdir().unwrap();
    let (protected, _, _) = upstream(protected_dir.path());
    refuse_deletions(&protected, true);
    let remote = CanaryRemote::new(protected.to_str().unwrap()).unwrap();
    let run = run_canary(&remote, &branch, || async {
        Ok(fake_session(
            protected_dir.path(),
            &protected,
            &branch,
            true,
        ))
    })
    .await
    .unwrap();
    assert!(matches!(run.host_delete, Some(Err(_))), "{run:?}");
    assert!(run.branch_still_listed);
    let failed = evaluate_canary("acct-a", Ok(&run)).unwrap_err();
    assert!(
        failed.contains("could not delete") && failed.contains(&branch),
        "{failed}"
    );
    assert!(
        failed.contains("remote rejected"),
        "git's reason is kept: {failed}"
    );

    // A leftover the host cannot delete stops the canary before a session.
    let launched = std::sync::atomic::AtomicBool::new(false);
    let error = run_canary(&remote, &branch, || async {
        launched.store(true, Ordering::SeqCst);
        Ok(fake_session(
            protected_dir.path(),
            &protected,
            &branch,
            true,
        ))
    })
    .await
    .unwrap_err();
    assert!(error.contains("leftover"), "{error}");
    assert!(
        !launched.load(Ordering::SeqCst),
        "no session after a failed leftover delete"
    );
}
