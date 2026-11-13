// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP8 (Forge write client) verification, from
//! `milestones/2026-10-06-Enabled-Practices.milestones.org`.
//!
//! The production [`GitHubForgeWriteClient`] is exercised over HTTP against
//! two backends:
//!
//! - **The fake forge** ([`FakeForge`]), always. It is a GitHub-REST-speaking
//!   HTTP server whose branches and merge commits are real Git objects in a
//!   real bare repository; the tests push to it and fetch from it with the
//!   `git` CLI and check every SHA the client reports against Git itself.
//!
//!   *Why a fake is justified:* the behaviours under test — a response lost
//!   after a write was applied, the resolving lookup failing too, two creators
//!   racing for one branch name — cannot be produced on demand against a real
//!   forge, and CI must not depend on GitHub credentials or availability. The
//!   fake mocks only forge-side bookkeeping with no Git representation (pull
//!   request records, statuses, reviews, branch requirements); refs, merges and
//!   the wire protocol are real, so the client under test is the production
//!   code unchanged. See `ah_bot_manager::forge_write::fake` for its fidelity
//!   limits.
//!
//! - **A real sandbox repository on GitHub**, opt-in. The contract, race and
//!   lookup-by-state tests run the very same scenario against it when these
//!   environment variables are set (the fault-injection test is fake-only by
//!   nature):
//!
//!   | Variable | Meaning |
//!   |----------|---------|
//!   | `AH_FORGE_LIVE_REPO` | `owner/name` of a disposable sandbox repository. Setting it enables the live leg. |
//!   | `AH_FORGE_LIVE_TOKEN` | Token for it with contents, pull-requests and commit-statuses write access (a fine-grained PAT or an installation token). Required when the repo is set. |
//!   | `AH_FORGE_LIVE_REVIEWER_TOKEN` | Optional second identity; when set, the contract approves the pull request with it and checks the approval count. |
//!   | `AH_FORGE_LIVE_API_URL` | Optional API base URL (default `https://api.github.com`; set it for GHES). |
//!   | `AH_FORGE_LIVE_GIT_URL` | Optional clone URL (default `https://github.com/<owner>/<name>.git`). |
//!
//!   Example: `AH_FORGE_LIVE_REPO=metacraft-labs/ah-forge-sandbox
//!   AH_FORGE_LIVE_TOKEN=... just test-rust-single forge_client_`. The live leg
//!   works under a unique `ah-forge-contract/<test>-<pid>-<nanos>/` branch
//!   namespace forked from the sandbox's default branch, and deletes those
//!   branches at the end (merged and closed pull requests remain in the
//!   sandbox's history). Without `AH_FORGE_LIVE_REPO` the live leg is skipped
//!   and the log says so; with it set but no token the test fails rather than
//!   silently skipping; likewise any other `AH_FORGE_LIVE_*` variable set
//!   without `AH_FORGE_LIVE_REPO` fails the test.
//!
//! Each test writes its full trace (steps, the fake's request log, git
//! output) to its own log file and prints only that file's path and size on
//! failure.

use ah_process_output::ReliableOutput;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use ah_bot_manager::conversational_channel::OrgInstall;
use ah_bot_manager::forge_write::fake::{FakeForge, FakeWrite};
use ah_bot_manager::forge_write::{
    CheckState, CreateBranchOutcome, CreatePullRequestOutcome, DeleteBranchOutcome, ForgeError,
    ForgeRepo, ForgeWriteClient, MergeOutcome, NewPullRequest, PullRequestState,
};
use ah_bot_manager::{
    GitHubForgeWriteClient, GitHubLimiterRegistry, GitHubPauseState, InstallationTokenCache,
    RealGitHubApiClient,
};
use serde_json::{Value, json};
use tempfile::TempDir;

/// The committed test-only GitHub App key (see
/// `crates/ah-rest-server/tests/fixtures/README.md`).
const TEST_APP_PEM: &str =
    include_str!("../../ah-rest-server/tests/fixtures/github_app_test_key.pem");

/// Token the client acts with against the fake (any bearer is accepted and
/// names the acting user).
const FAKE_CLIENT_TOKEN: &str = "ah-forge-client";

/// A second identity, so approvals are not self-approvals.
const FAKE_REVIEWER_TOKEN: &str = "reviewer-alice";

// ---------------------------------------------------------------------------
// Per-test log
// ---------------------------------------------------------------------------

/// A per-test log file. On a panic, its path and size are printed so the
/// failure can be inspected without flooding the console.
#[derive(Clone)]
struct TestLog {
    path: PathBuf,
    file: Arc<Mutex<std::fs::File>>,
}

impl TestLog {
    fn new(test: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-test-logs").join("forge_write_client");
        std::fs::create_dir_all(&dir).expect("create log dir");
        let path = dir.join(format!("{test}-{}-{}.log", std::process::id(), nanos()));
        let file = std::fs::File::create(&path).expect("create log file");
        Self {
            path,
            file: Arc::new(Mutex::new(file)),
        }
    }

    fn line(&self, msg: impl AsRef<str>) {
        let mut f = self.file.lock().unwrap();
        let _ = writeln!(f, "{}", msg.as_ref());
    }
}

/// Prints the log location when the test panics.
struct LogOnPanic(TestLog);

impl Drop for LogOnPanic {
    // Test-failure output pointing at the log (allowed for tests by
    // specs/Logging-Guidelines.md); no tracing subscriber is installed.
    #[allow(clippy::disallowed_methods)]
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.0.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.0.path.display());
        }
    }
}

fn nanos() -> u128 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
}

// ---------------------------------------------------------------------------
// Sandbox: a forge backend plus a local Git work repository pushing to it
// ---------------------------------------------------------------------------

/// One backend the scenarios run against.
struct Sandbox {
    label: &'static str,
    client: GitHubForgeWriteClient,
    repo: ForgeRepo,
    /// Local work repository whose `origin` is the forge's repository.
    work: PathBuf,
    /// Extra environment for `git` (live auth header; empty for the fake).
    git_env: Vec<(String, String)>,
    /// Unique branch namespace of this run.
    prefix: String,
    /// The commit every scenario forks from.
    root_sha: String,
    /// REST access for the test's own actions (statuses, closing, approving).
    http: reqwest::Client,
    api_url: String,
    token: String,
    reviewer_token: Option<String>,
    /// Present for the fake leg.
    fake: Option<FakeForge>,
    log: TestLog,
    _dirs: Vec<TempDir>,
}

impl Sandbox {
    fn branch(&self, name: &str) -> String {
        format!("{}/{name}", self.prefix)
    }

    fn is_live(&self) -> bool {
        self.fake.is_none()
    }

    /// Run git in the work repository; panics with stderr on failure.
    fn git(&self, args: &[&str]) -> String {
        run_git(&self.work, args, &self.git_env, &self.log)
    }

    /// Create a commit on top of `parent` (detached) and return its SHA.
    fn commit(&self, parent: &str, label: &str) -> String {
        self.git(&["checkout", "-q", "--detach", parent]);
        let rel = format!("forge-contract/{label}-{}.txt", nanos());
        let file = self.work.join(&rel);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, format!("{label}\n")).unwrap();
        self.git(&["add", &rel]);
        self.git(&["commit", "-q", "-m", &format!("forge contract: {label}")]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Merge `other` into `onto` (detached) and return the merge commit.
    fn merge_commit(&self, onto: &str, other: &str) -> String {
        self.git(&["checkout", "-q", "--detach", onto]);
        self.git(&["merge", "-q", "--no-ff", "--no-edit", other]);
        self.git(&["rev-parse", "HEAD"])
    }

    /// Push `sha` to `branch` (fast-forward only).
    fn push(&self, sha: &str, branch: &str) {
        self.git(&[
            "push",
            "-q",
            "origin",
            &format!("{sha}:refs/heads/{branch}"),
        ]);
    }

    /// Fetch `branch` from the forge and return its tip as Git sees it.
    fn remote_tip(&self, branch: &str) -> Option<String> {
        let out = Command::new("git")
            .args(["ls-remote", "origin", &format!("refs/heads/{branch}")])
            .current_dir(&self.work)
            .envs(self.git_env.iter().map(|(k, v)| (k, v)))
            .reliable_output()
            .expect("git ls-remote");
        assert!(out.status.success(), "ls-remote failed");
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .next()
            .map(str::to_string)
    }

    /// Parents of `sha` after fetching `branch`.
    fn parents_of(&self, branch: &str, sha: &str) -> Vec<String> {
        self.git(&[
            "fetch",
            "-q",
            "origin",
            &format!("+refs/heads/{branch}:refs/forge-test/{branch}"),
        ]);
        let line = self.git(&["rev-list", "--parents", "-n", "1", sha]);
        line.split_whitespace().skip(1).map(str::to_string).collect()
    }

    async fn rest(&self, method: reqwest::Method, path: &str, token: &str, body: Value) -> Value {
        let url = format!(
            "{}/repos/{}/{}{path}",
            self.api_url, self.repo.owner, self.repo.name
        );
        let resp = self
            .http
            .request(method.clone(), &url)
            .bearer_auth(token)
            .header("User-Agent", "ah-forge-contract-tests")
            .header("Accept", "application/vnd.github+json")
            .json(&body)
            .send()
            .await
            .unwrap_or_else(|e| panic!("{method} {url}: {e}"));
        let status = resp.status();
        let value: Value = resp.json().await.unwrap_or(Value::Null);
        self.log.line(format!(
            "[{}] test REST {method} {path} -> {status}",
            self.label
        ));
        assert!(
            status.is_success(),
            "{method} {path} failed: {status} {value}"
        );
        value
    }

    /// Report a commit status, as CI would.
    async fn post_status(&self, sha: &str, context: &str, state: &str) {
        self.rest(
            reqwest::Method::POST,
            &format!("/statuses/{sha}"),
            &self.token,
            json!({ "state": state, "context": context, "description": "forge contract" }),
        )
        .await;
    }

    /// Close a pull request without merging.
    async fn close_pr(&self, number: u64) {
        self.rest(
            reqwest::Method::PATCH,
            &format!("/pulls/{number}"),
            &self.token,
            json!({ "state": "closed" }),
        )
        .await;
    }

    /// Approve with the reviewer identity; false when there is none.
    async fn approve(&self, number: u64) -> bool {
        let Some(reviewer) = self.reviewer_token.clone() else {
            return false;
        };
        self.rest(
            reqwest::Method::POST,
            &format!("/pulls/{number}/reviews"),
            &reviewer,
            json!({ "event": "APPROVE", "body": "forge contract approval" }),
        )
        .await;
        true
    }

    /// Wait until the forge reports `sha` as the head of pull request
    /// `number`. GitHub updates a pull request's head asynchronously after a
    /// push; the fake does so synchronously, so there the first read matches.
    async fn wait_for_head(&self, number: u64, sha: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        loop {
            let pr = self.client.get_pull_request(&self.repo, number).await.unwrap().unwrap();
            if pr.head_sha == sha {
                return;
            }
            assert!(
                self.is_live() && std::time::Instant::now() < deadline,
                "[{}] PR #{number} head is {}, expected {sha}",
                self.label,
                pr.head_sha
            );
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    }

    /// Delete every branch of this run's namespace (live cleanup).
    async fn cleanup(&self) {
        if let Ok(branches) = self
            .client
            .list_branches_with_prefix(&self.repo, &format!("{}/", self.prefix))
            .await
        {
            for b in branches {
                let r = self.client.delete_branch(&self.repo, &b.name).await;
                self.log.line(format!("[{}] cleanup {}: {r:?}", self.label, b.name));
            }
        }
    }

    fn dump_fake_log(&self) {
        if let Some(fake) = &self.fake {
            for line in fake.request_log() {
                self.log.line(format!("[fake] {line}"));
            }
        }
    }
}

fn run_git(dir: &Path, args: &[&str], env: &[(String, String)], log: &TestLog) -> String {
    let out = Command::new("git")
        .args([
            "-c",
            "gc.auto=0",
            "-c",
            "maintenance.auto=false",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .envs(env.iter().map(|(k, v)| (k, v)))
        .reliable_output()
        .expect("spawn git");
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    log.line(format!(
        "git {} -> {} {stdout} {stderr}",
        args.join(" "),
        out.status
    ));
    assert!(out.status.success(), "git {args:?} failed: {stderr}");
    stdout
}

fn token_install(token: &str) -> OrgInstall {
    let mut extra = std::collections::HashMap::new();
    extra.insert("access_token".to_string(), json!(token));
    OrgInstall {
        id: "forge-test".to_string(),
        channel_type: "github".to_string(),
        bot_handle: "agent-harbor".to_string(),
        org_id: "org-forge-test".to_string(),
        extra,
    }
}

fn unique_prefix(test: &str) -> String {
    format!(
        "ah-forge-contract/{test}-{}-{}",
        std::process::id(),
        nanos()
    )
}

/// A sandbox over a fresh bare repository served by the fake forge.
async fn fake_sandbox(test: &str, log: &TestLog) -> Sandbox {
    let repo = ah_repo::test_helpers::create_git_repo_with_remote(None)
        .await
        .expect("create local and bare repositories");
    let no_env: Vec<(String, String)> = Vec::new();
    run_git(
        &repo.local_path,
        &["push", "-q", "origin", "main"],
        &no_env,
        log,
    );
    let root_sha = run_git(&repo.local_path, &["rev-parse", "HEAD"], &no_env, log);
    let fake = FakeForge::start("ah-test", "sandbox", &repo.remote_path)
        .await
        .expect("start fake forge");
    let api = RealGitHubApiClient::new().with_base_url(fake.base_url());
    let client = GitHubForgeWriteClient::new(api, token_install(FAKE_CLIENT_TOKEN));
    log.line(format!(
        "[fake] serving {} at {}",
        fake.repo(),
        fake.base_url()
    ));
    Sandbox {
        label: "fake",
        client,
        repo: fake.repo(),
        work: repo.local_path.clone(),
        git_env: no_env,
        prefix: unique_prefix(test),
        root_sha,
        http: reqwest::Client::new(),
        api_url: fake.base_url(),
        token: FAKE_CLIENT_TOKEN.to_string(),
        reviewer_token: Some(FAKE_REVIEWER_TOKEN.to_string()),
        fake: Some(fake),
        log: log.clone(),
        _dirs: vec![repo.local_repo, repo.remote_repo],
    }
}

/// Live-leg configuration, or `None` when the opt-in variable is unset.
///
/// Partial configuration fails loudly: any other `AH_FORGE_LIVE_*` variable
/// set without `AH_FORGE_LIVE_REPO` is a misconfigured opt-in, not an opt-out,
/// so the test panics rather than passing on the fake leg alone.
fn live_config() -> Option<(ForgeRepo, String, Option<String>, String, String)> {
    let Some(repo) = std::env::var("AH_FORGE_LIVE_REPO").ok().filter(|v| !v.is_empty()) else {
        let stray: Vec<&str> = [
            "AH_FORGE_LIVE_TOKEN",
            "AH_FORGE_LIVE_REVIEWER_TOKEN",
            "AH_FORGE_LIVE_API_URL",
            "AH_FORGE_LIVE_GIT_URL",
        ]
        .into_iter()
        .filter(|k| std::env::var(k).is_ok_and(|v| !v.is_empty()))
        .collect();
        assert!(
            stray.is_empty(),
            "{stray:?} set without AH_FORGE_LIVE_REPO: the live leg is partially configured"
        );
        return None;
    };
    let (owner, name) = repo.split_once('/').expect("AH_FORGE_LIVE_REPO must be <owner>/<name>");
    let token = std::env::var("AH_FORGE_LIVE_TOKEN")
        .ok()
        .filter(|v| !v.is_empty())
        .expect("AH_FORGE_LIVE_REPO is set, so AH_FORGE_LIVE_TOKEN is required");
    let reviewer = std::env::var("AH_FORGE_LIVE_REVIEWER_TOKEN").ok().filter(|v| !v.is_empty());
    let api_url = std::env::var("AH_FORGE_LIVE_API_URL")
        .unwrap_or_else(|_| "https://api.github.com".to_string());
    let git_url = std::env::var("AH_FORGE_LIVE_GIT_URL")
        .unwrap_or_else(|_| format!("https://github.com/{owner}/{name}.git"));
    Some((
        ForgeRepo::new(owner, name),
        token,
        reviewer,
        api_url,
        git_url,
    ))
}

/// A sandbox over the opt-in real repository, or `None` when not enabled.
async fn live_sandbox(test: &str, log: &TestLog) -> Option<Sandbox> {
    let Some((repo, token, reviewer, api_url, git_url)) = live_config() else {
        log.line("[live] AH_FORGE_LIVE_REPO is unset: live leg skipped");
        return None;
    };
    use base64::Engine as _;
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("x-access-token:{token}"));
    // Pass the credential through GIT_CONFIG_* so it never appears in argv or
    // in the logged command lines (https://git-scm.com/docs/git-config#ENVIRONMENT).
    let git_env = vec![
        ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
        (
            "GIT_CONFIG_KEY_0".to_string(),
            "http.extraHeader".to_string(),
        ),
        (
            "GIT_CONFIG_VALUE_0".to_string(),
            format!("Authorization: Basic {basic}"),
        ),
    ];
    let http = reqwest::Client::new();
    let meta: Value = http
        .get(format!("{api_url}/repos/{}/{}", repo.owner, repo.name))
        .bearer_auth(&token)
        .header("User-Agent", "ah-forge-contract-tests")
        .send()
        .await
        .expect("read sandbox repository")
        .json()
        .await
        .expect("sandbox repository JSON");
    let default_branch = meta
        .get("default_branch")
        .and_then(Value::as_str)
        .expect("default_branch")
        .to_string();
    let dir = TempDir::new().unwrap();
    let work = dir.path().to_path_buf();
    run_git(&work, &["init", "-q"], &git_env, log);
    run_git(
        &work,
        &[
            "config",
            "user.email",
            "forge-contract@agent-harbor.invalid",
        ],
        &git_env,
        log,
    );
    run_git(
        &work,
        &["config", "user.name", "AH forge contract"],
        &git_env,
        log,
    );
    run_git(&work, &["remote", "add", "origin", &git_url], &git_env, log);
    run_git(
        &work,
        &["fetch", "-q", "origin", &default_branch],
        &git_env,
        log,
    );
    let root_sha = run_git(&work, &["rev-parse", "FETCH_HEAD"], &git_env, log);
    let api = RealGitHubApiClient::new().with_base_url(api_url.clone());
    let client = GitHubForgeWriteClient::new(api, token_install(&token));
    log.line(format!(
        "[live] sandbox {repo} from {default_branch} at {root_sha}"
    ));
    Some(Sandbox {
        label: "live",
        client,
        repo,
        work,
        git_env,
        prefix: unique_prefix(test),
        root_sha,
        http,
        api_url,
        token,
        reviewer_token: reviewer,
        fake: None,
        log: log.clone(),
        _dirs: vec![dir],
    })
}

/// Run `scenario` against the fake and, when enabled, the live sandbox.
macro_rules! fake_and_live {
    ($test:expr, $log:expr, $scenario:ident) => {{
        let fake = fake_sandbox($test, &$log).await;
        $scenario(&fake).await;
        fake.dump_fake_log();
        if let Some(live) = live_sandbox($test, &$log).await {
            $scenario(&live).await;
            live.cleanup().await;
        }
    }};
}

// ---------------------------------------------------------------------------
// forge_client_contract_fake_and_live
// ---------------------------------------------------------------------------

/// The contract every [`ForgeWriteClient`] backend must satisfy: create
/// (branch and pull request, with their already-exists outcomes), checks and
/// approvals, merge (refusing a stale or behind head, then a real merge
/// commit), lookup, and lookup-based resolution of each write.
async fn contract_scenario(sb: &Sandbox) {
    let repo = &sb.repo;
    let c = &sb.client;
    let log = &sb.log;
    let base = sb.branch("base");
    let feature = sb.branch("feature");
    sb.push(&sb.root_sha, &base);

    // -- create branch if absent ------------------------------------------
    let c1 = sb.commit(&sb.root_sha, "feature-1");
    sb.push(&c1, &sb.branch("seed-1"));
    let created = c.create_branch_if_absent(repo, &feature, &c1).await.unwrap();
    log.line(format!("[{}] create feature: {created:?}", sb.label));
    assert_eq!(created, CreateBranchOutcome::Created { sha: c1.clone() });
    assert_eq!(
        sb.remote_tip(&feature).as_deref(),
        Some(c1.as_str()),
        "branch is a real ref"
    );
    let again = c.create_branch_if_absent(repo, &feature, &sb.root_sha).await.unwrap();
    assert_eq!(
        again,
        CreateBranchOutcome::AlreadyExists { sha: c1.clone() }
    );
    assert_eq!(
        c.resolve_create_branch(repo, &feature, &c1).await.unwrap(),
        CreateBranchOutcome::Created { sha: c1.clone() },
        "lookup after an ambiguous create finds it applied"
    );
    let listed = c.list_branches_with_prefix(repo, &format!("{}/", sb.prefix)).await.unwrap();
    let names: Vec<&str> = listed.iter().map(|b| b.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            base.as_str(),
            feature.as_str(),
            sb.branch("seed-1").as_str()
        ]
    );
    assert_eq!(listed[1].sha, c1);

    // -- create pull request ----------------------------------------------
    let new_pr = NewPullRequest {
        head_branch: feature.clone(),
        base_branch: base.clone(),
        title: "forge contract".to_string(),
        body: format!("cut {c1}"),
    };
    let opened = c.create_pull_request(repo, &new_pr).await.unwrap();
    let CreatePullRequestOutcome::Created(pr) = opened else {
        panic!("expected Created, got {opened:?}")
    };
    assert_eq!(pr.state, PullRequestState::Open);
    assert_eq!(
        (pr.head_branch.as_str(), pr.base_branch.as_str()),
        (feature.as_str(), base.as_str())
    );
    assert_eq!(pr.head_sha, c1);
    assert_eq!(pr.merge_commit_sha, None, "an open PR has no merge commit");
    assert_eq!(pr.body, format!("cut {c1}"));
    let reopened = c.create_pull_request(repo, &new_pr).await.unwrap();
    assert_eq!(
        reopened,
        CreatePullRequestOutcome::AlreadyOpen(pr.clone()),
        "reuses the open PR"
    );
    assert_eq!(
        c.resolve_create_pull_request(repo, &new_pr)
            .await
            .unwrap()
            .pull_request()
            .number,
        pr.number
    );
    let found = c.find_pull_requests(repo, &feature, &base).await.unwrap();
    assert_eq!(found, vec![pr.clone()]);

    // -- checks and approvals ---------------------------------------------
    if let Some(fake) = &sb.fake {
        fake.set_required_checks(&base, &["ah-contract/ci"]);
        fake.set_ruleset_required_checks(&base, &["ah-contract/lint"]);
        fake.set_required_approvals(&base, 1);
    }
    let status = c.pull_request_status(repo, pr.number).await.unwrap();
    log.line(format!("[{}] initial status: {status:?}", sb.label));
    assert_eq!(status.pull_request.head_sha, c1);
    assert_eq!(status.behind_by, Some(0));
    assert_eq!(status.approvals, 0);
    if sb.fake.is_some() {
        assert_eq!(status.required_approvals, 1);
        let missing: Vec<(&str, CheckState, bool)> = status
            .checks
            .iter()
            .map(|ch| (ch.name.as_str(), ch.state, ch.required))
            .collect();
        assert_eq!(
            missing,
            vec![
                ("ah-contract/ci", CheckState::Missing, true),
                ("ah-contract/lint", CheckState::Missing, true),
            ]
        );
        assert!(!status.required_checks_passed());
        assert!(!status.approvals_satisfied());
    }
    sb.post_status(&c1, "ah-contract/ci", "pending").await;
    let status = c.pull_request_status(repo, pr.number).await.unwrap();
    let ci = status
        .checks
        .iter()
        .find(|ch| ch.name == "ah-contract/ci")
        .expect("ci reported");
    assert_eq!(ci.state, CheckState::Pending);
    assert_eq!(ci.required, sb.fake.is_some());
    sb.post_status(&c1, "ah-contract/ci", "success").await;
    sb.post_status(&c1, "ah-contract/lint", "failure").await;
    let status = c.pull_request_status(repo, pr.number).await.unwrap();
    let state_of = |name: &str| status.checks.iter().find(|ch| ch.name == name).map(|ch| ch.state);
    assert_eq!(state_of("ah-contract/ci"), Some(CheckState::Success));
    assert_eq!(state_of("ah-contract/lint"), Some(CheckState::Failure));
    if sb.fake.is_some() {
        assert!(
            !status.required_checks_passed(),
            "a failing required check blocks"
        );
    }
    if sb.approve(pr.number).await {
        let status = c.pull_request_status(repo, pr.number).await.unwrap();
        assert_eq!(status.approvals, 1);
        assert!(status.approvals_satisfied());
    }

    // -- merge refuses a head that is behind the base ---------------------
    let base_moved = sb.commit(&sb.root_sha, "base-moved");
    sb.push(&base_moved, &base);
    let status = c.pull_request_status(repo, pr.number).await.unwrap();
    assert_eq!(status.behind_by, Some(1));
    assert!(!status.up_to_date());
    let merges_before = sb.fake.as_ref().map(|f| f.write_requests(FakeWrite::Merge));
    assert_eq!(
        c.merge_pull_request(repo, pr.number, &c1).await.unwrap(),
        MergeOutcome::NotUpToDate { behind_by: 1 }
    );
    assert_eq!(
        sb.fake.as_ref().map(|f| f.write_requests(FakeWrite::Merge)),
        merges_before,
        "no merge request is sent for a branch that is not up to date"
    );

    // -- bring the head up to date; a stale expected head is refused ------
    let c2 = sb.merge_commit(&c1, &base_moved);
    sb.push(&c2, &feature);
    sb.wait_for_head(pr.number, &c2).await;
    assert_eq!(
        c.merge_pull_request(repo, pr.number, &c1).await.unwrap(),
        MergeOutcome::HeadMoved {
            actual_head_sha: c2.clone()
        }
    );
    let status = c.pull_request_status(repo, pr.number).await.unwrap();
    assert!(status.up_to_date());
    if sb.fake.is_some() {
        // Statuses are per commit: the new head has none yet.
        assert!(!status.required_checks_passed());
        assert_eq!(
            c.merge_pull_request(repo, pr.number, &c2).await.unwrap(),
            MergeOutcome::Blocked {
                reason: "Required status check \"ah-contract/ci\" is expected.".to_string()
            },
            "the forge enforces required checks"
        );
    }
    sb.post_status(&c2, "ah-contract/ci", "success").await;
    sb.post_status(&c2, "ah-contract/lint", "success").await;
    let status = c.pull_request_status(repo, pr.number).await.unwrap();
    assert!(status.required_checks_passed());

    // -- merge with a merge commit ----------------------------------------
    let merged = c.merge_pull_request(repo, pr.number, &c2).await.unwrap();
    log.line(format!("[{}] merge: {merged:?}", sb.label));
    let MergeOutcome::Merged { merge_commit_sha } = merged else {
        panic!("expected Merged, got {merged:?}")
    };
    assert_eq!(
        sb.remote_tip(&base).as_deref(),
        Some(merge_commit_sha.as_str())
    );
    assert_eq!(
        sb.parents_of(&base, &merge_commit_sha),
        vec![base_moved.clone(), c2.clone()],
        "a real two-parent merge commit of the head into the base"
    );
    let found = c.find_pull_requests(repo, &feature, &base).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].state, PullRequestState::Merged);
    assert_eq!(
        found[0].merge_commit_sha.as_deref(),
        Some(merge_commit_sha.as_str())
    );
    assert_eq!(
        c.resolve_merge_pull_request(repo, pr.number, &c2).await.unwrap(),
        MergeOutcome::Merged {
            merge_commit_sha: merge_commit_sha.clone()
        },
        "lookup after an ambiguous merge finds it merged"
    );
    assert_eq!(
        c.merge_pull_request(repo, pr.number, &c2).await.unwrap(),
        MergeOutcome::AlreadyMerged {
            merge_commit_sha: merge_commit_sha.clone()
        }
    );

    // -- delete -------------------------------------------------------------
    assert_eq!(
        c.delete_branch(repo, &feature).await.unwrap(),
        DeleteBranchOutcome::Deleted
    );
    assert_eq!(sb.remote_tip(&feature), None);
    assert_eq!(c.get_branch(repo, &feature).await.unwrap(), None);
    assert_eq!(
        c.delete_branch(repo, &feature).await.unwrap(),
        DeleteBranchOutcome::AlreadyAbsent
    );
    assert_eq!(
        c.resolve_delete_branch(repo, &feature).await.unwrap(),
        DeleteBranchOutcome::Deleted,
        "lookup after an ambiguous delete finds it applied"
    );
    // The merged PR stays findable with its merge commit after the delete.
    let found = c.find_pull_requests(repo, &feature, &base).await.unwrap();
    assert_eq!(found[0].state, PullRequestState::Merged);
}

/// `forge_client_contract_fake_and_live` — one contract suite run against the
/// fake and, opt-in, a real sandbox repository, covering create, checks,
/// merge and lookup after ambiguity.
#[tokio::test(flavor = "multi_thread")]
async fn forge_client_contract_fake_and_live() {
    let log = TestLog::new("forge_client_contract_fake_and_live");
    let _guard = LogOnPanic(log.clone());
    fake_and_live!("contract", log, contract_scenario);
}

// ---------------------------------------------------------------------------
// forge_client_create_ref_if_absent_race
// ---------------------------------------------------------------------------

async fn race_scenario(sb: &Sandbox) {
    let repo = &sb.repo;
    let target = sb.branch("agents-to-dev-race");
    let ca = sb.commit(&sb.root_sha, "race-a");
    let cb = sb.commit(&sb.root_sha, "race-b");
    sb.push(&ca, &sb.branch("seed-a"));
    sb.push(&cb, &sb.branch("seed-b"));
    if let Some(fake) = &sb.fake {
        // Both creates are in flight before either is applied.
        fake.hold_create_ref_until(2);
    }
    // Two independent clients over one adapter, as two server tasks would be.
    let (one, two) = (sb.client.clone(), sb.client.clone());
    let (ra, rb) = tokio::join!(
        one.create_branch_if_absent(repo, &target, &ca),
        two.create_branch_if_absent(repo, &target, &cb)
    );
    let (ra, rb) = (ra.unwrap(), rb.unwrap());
    sb.log.line(format!("[{}] race outcomes: {ra:?} / {rb:?}", sb.label));
    let winner = match (&ra, &rb) {
        (
            CreateBranchOutcome::Created { sha },
            CreateBranchOutcome::AlreadyExists { sha: seen },
        )
        | (
            CreateBranchOutcome::AlreadyExists { sha: seen },
            CreateBranchOutcome::Created { sha },
        ) => {
            assert_eq!(seen, sha, "the loser sees the winner's tip");
            sha.clone()
        }
        other => panic!("exactly one create must win: {other:?}"),
    };
    assert!(winner == ca || winner == cb);
    assert_eq!(
        sb.remote_tip(&target).as_deref(),
        Some(winner.as_str()),
        "Git agrees on the winner"
    );
    assert_eq!(
        sb.client.get_branch(repo, &target).await.unwrap().unwrap().sha,
        winner
    );
    if let Some(fake) = &sb.fake {
        assert_eq!(fake.write_requests(FakeWrite::CreateRef), 2);
        assert_eq!(fake.applied_writes(FakeWrite::CreateRef), 1);
        // Force pagination: one ref per page.
        fake.set_page_size_cap(1);
    }

    // Prefix listing returns the branch with the winner's tip.
    let listed = sb
        .client
        .list_branches_with_prefix(repo, &format!("{}/", sb.prefix))
        .await
        .unwrap();
    let pairs: Vec<(String, String)> = listed.into_iter().map(|b| (b.name, b.sha)).collect();
    assert_eq!(
        pairs,
        vec![
            (target.clone(), winner.clone()),
            (sb.branch("seed-a"), ca.clone()),
            (sb.branch("seed-b"), cb.clone()),
        ]
    );
    let narrow = sb
        .client
        .list_branches_with_prefix(repo, &sb.branch("agents-to-dev-"))
        .await
        .unwrap();
    assert_eq!(narrow.len(), 1);
    assert_eq!(narrow[0].name, target);
    if let Some(fake) = &sb.fake {
        assert!(
            fake.request_log()
                .iter()
                .any(|l| l.contains("matching-refs") && l.contains("page=3")),
            "the listing followed Link pagination"
        );
    }
}

/// `forge_client_create_ref_if_absent_race` — two concurrent create-if-absent
/// calls for one branch name against the fake and, opt-in, the sandbox;
/// exactly one creates and the other gets the already-exists outcome with the
/// winner's tip, and a prefix listing returns the branch.
#[tokio::test(flavor = "multi_thread")]
async fn forge_client_create_ref_if_absent_race() {
    let log = TestLog::new("forge_client_create_ref_if_absent_race");
    let _guard = LogOnPanic(log.clone());
    fake_and_live!("race", log, race_scenario);
}

// ---------------------------------------------------------------------------
// forge_client_pull_request_lookup_by_state
// ---------------------------------------------------------------------------

async fn lookup_by_state_scenario(sb: &Sandbox) {
    let repo = &sb.repo;
    let c = &sb.client;
    let base = sb.branch("base");
    let other_base = sb.branch("other-base");
    let head = sb.branch("topic");
    sb.push(&sb.root_sha, &base);
    sb.push(&sb.root_sha, &other_base);
    let pr_for = |title: &str| NewPullRequest {
        head_branch: head.clone(),
        base_branch: base.clone(),
        title: title.to_string(),
        body: String::new(),
    };

    // 1. merged
    let c1 = sb.commit(&sb.root_sha, "topic-1");
    sb.push(&c1, &head);
    let pr1 = c
        .create_pull_request(repo, &pr_for("first"))
        .await
        .unwrap()
        .pull_request()
        .clone();
    let MergeOutcome::Merged {
        merge_commit_sha: m1,
    } = c.merge_pull_request(repo, pr1.number, &c1).await.unwrap()
    else {
        panic!("first PR must merge")
    };
    // 2. closed without merging
    let c2 = sb.commit(&c1, "topic-2");
    sb.push(&c2, &head);
    let pr2 = c
        .create_pull_request(repo, &pr_for("second"))
        .await
        .unwrap()
        .pull_request()
        .clone();
    sb.wait_for_head(pr2.number, &c2).await;
    sb.close_pr(pr2.number).await;
    // 3. open
    let c3 = sb.commit(&c2, "topic-3");
    sb.push(&c3, &head);
    let pr3 = c
        .create_pull_request(repo, &pr_for("third"))
        .await
        .unwrap()
        .pull_request()
        .clone();
    sb.wait_for_head(pr3.number, &c3).await;

    let found = c.find_pull_requests(repo, &head, &base).await.unwrap();
    sb.log.line(format!("[{}] by head and base: {found:?}", sb.label));
    let summary: Vec<(u64, PullRequestState, Option<String>, String)> = found
        .iter()
        .map(|p| {
            (
                p.number,
                p.state,
                p.merge_commit_sha.clone(),
                p.head_sha.clone(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                pr1.number,
                PullRequestState::Merged,
                Some(m1.clone()),
                c1.clone()
            ),
            (pr2.number, PullRequestState::Closed, None, c2.clone()),
            (pr3.number, PullRequestState::Open, None, c3.clone()),
        ]
    );
    for pr in &found {
        assert_eq!(
            c.get_pull_request(repo, pr.number).await.unwrap().as_ref(),
            Some(pr)
        );
    }
    assert_eq!(
        sb.parents_of(&base, &m1).len(),
        2,
        "the merge commit is a real merge"
    );
    assert!(
        c.find_pull_requests(repo, &head, &other_base).await.unwrap().is_empty(),
        "lookup is by head AND base"
    );
}

/// `forge_client_pull_request_lookup_by_state` — open, merged and
/// closed-without-merge pull requests on one head branch are each found by
/// head and base lookup with their state and merge commit, against the fake
/// and, opt-in, the sandbox.
#[tokio::test(flavor = "multi_thread")]
async fn forge_client_pull_request_lookup_by_state() {
    let log = TestLog::new("forge_client_pull_request_lookup_by_state");
    let _guard = LogOnPanic(log.clone());
    fake_and_live!("lookup", log, lookup_by_state_scenario);
}

// ---------------------------------------------------------------------------
// forge_client_ambiguous_write_resolved_by_lookup
// ---------------------------------------------------------------------------

fn assert_unknown<T: std::fmt::Debug>(r: Result<T, ForgeError>, operation: &str) {
    match r {
        Err(ForgeError::OutcomeUnknown { operation: op, .. }) => assert_eq!(op, operation),
        other => panic!("{operation}: expected OutcomeUnknown, got {other:?}"),
    }
}

/// `forge_client_ambiguous_write_resolved_by_lookup` — the fake drops the
/// response after applying a create, merge or delete; the client resolves
/// each by lookup without repeating the write, and a failing lookup yields
/// unknown.
#[tokio::test(flavor = "multi_thread")]
async fn forge_client_ambiguous_write_resolved_by_lookup() {
    let log = TestLog::new("forge_client_ambiguous_write_resolved_by_lookup");
    let _guard = LogOnPanic(log.clone());
    let sb = fake_sandbox("ambiguity", &log).await;
    let fake = sb.fake.as_ref().unwrap();
    let repo = &sb.repo;
    let c = &sb.client;
    let base = sb.branch("base");
    let feature = sb.branch("feature");
    sb.push(&sb.root_sha, &base);
    let c1 = sb.commit(&sb.root_sha, "feature");
    sb.push(&c1, &sb.branch("seed"));

    // -- applied, response lost, resolved by lookup -------------------------
    fake.drop_response_after_apply(FakeWrite::CreateRef);
    assert_eq!(
        c.create_branch_if_absent(repo, &feature, &c1).await.unwrap(),
        CreateBranchOutcome::Created { sha: c1.clone() }
    );
    assert_eq!(
        fake.write_requests(FakeWrite::CreateRef),
        1,
        "the create is not repeated"
    );
    assert_eq!(sb.remote_tip(&feature).as_deref(), Some(c1.as_str()));

    let new_pr = NewPullRequest {
        head_branch: feature.clone(),
        base_branch: base.clone(),
        title: "ambiguity".to_string(),
        body: String::new(),
    };
    fake.drop_response_after_apply(FakeWrite::CreatePullRequest);
    let pr = match c.create_pull_request(repo, &new_pr).await.unwrap() {
        CreatePullRequestOutcome::Created(pr) => pr,
        other => panic!("expected Created, got {other:?}"),
    };
    assert_eq!(fake.write_requests(FakeWrite::CreatePullRequest), 1);
    assert_eq!(
        c.find_pull_requests(repo, &feature, &base).await.unwrap().len(),
        1
    );

    fake.drop_response_after_apply(FakeWrite::Merge);
    let MergeOutcome::Merged {
        merge_commit_sha: m,
    } = c.merge_pull_request(repo, pr.number, &c1).await.unwrap()
    else {
        panic!("expected Merged")
    };
    assert_eq!(
        fake.write_requests(FakeWrite::Merge),
        1,
        "the merge is not repeated"
    );
    assert_eq!(sb.remote_tip(&base).as_deref(), Some(m.as_str()));
    assert_eq!(
        sb.parents_of(&base, &m),
        vec![sb.root_sha.clone(), c1.clone()]
    );

    fake.drop_response_after_apply(FakeWrite::DeleteRef);
    assert_eq!(
        c.delete_branch(repo, &feature).await.unwrap(),
        DeleteBranchOutcome::Deleted
    );
    assert_eq!(fake.write_requests(FakeWrite::DeleteRef), 1);
    assert_eq!(sb.remote_tip(&feature), None);

    // -- rejected before applying, resolved as not applied ------------------
    let feature2 = sb.branch("feature-2");
    let c2 = sb.commit(&m, "feature-2");
    sb.push(&c2, &sb.branch("seed-2"));
    fake.fail_write_before_apply(FakeWrite::CreateRef);
    match c.create_branch_if_absent(repo, &feature2, &c2).await {
        Err(ForgeError::NotApplied {
            operation: "create_branch",
            ..
        }) => {}
        other => panic!("expected NotApplied, got {other:?}"),
    }
    assert_eq!(sb.remote_tip(&feature2), None, "really not applied");

    // -- applied, response lost, lookup fails: unknown, never absent --------
    fake.drop_response_after_apply_then_fail_reads(FakeWrite::CreateRef, 1);
    assert_unknown(
        c.create_branch_if_absent(repo, &feature2, &c2).await,
        "create_branch",
    );
    assert_eq!(
        fake.write_requests(FakeWrite::CreateRef),
        3,
        "one request per call, no repeat"
    );
    assert_eq!(
        sb.remote_tip(&feature2).as_deref(),
        Some(c2.as_str()),
        "it was applied"
    );

    let new_pr2 = NewPullRequest {
        head_branch: feature2.clone(),
        ..new_pr.clone()
    };
    fake.drop_response_after_apply_then_fail_reads(FakeWrite::CreatePullRequest, 1);
    assert_unknown(
        c.create_pull_request(repo, &new_pr2).await,
        "create_pull_request",
    );
    let prs = c.find_pull_requests(repo, &feature2, &base).await.unwrap();
    assert_eq!(prs.len(), 1, "it was applied exactly once");
    let pr2 = prs[0].clone();

    fake.fail_write_before_apply(FakeWrite::Merge);
    match c.merge_pull_request(repo, pr2.number, &c2).await {
        Err(ForgeError::NotApplied {
            operation: "merge", ..
        }) => {}
        other => panic!("expected NotApplied, got {other:?}"),
    }
    assert_eq!(
        c.get_pull_request(repo, pr2.number).await.unwrap().unwrap().state,
        PullRequestState::Open
    );

    fake.drop_response_after_apply_then_fail_reads(FakeWrite::Merge, 1);
    assert_unknown(c.merge_pull_request(repo, pr2.number, &c2).await, "merge");
    assert_eq!(fake.applied_writes(FakeWrite::Merge), 2);
    let merged = c.get_pull_request(repo, pr2.number).await.unwrap().unwrap();
    assert_eq!(merged.state, PullRequestState::Merged, "it was applied");

    fake.drop_response_after_apply_then_fail_reads(FakeWrite::DeleteRef, 1);
    assert_unknown(c.delete_branch(repo, &feature2).await, "delete_branch");
    assert_eq!(sb.remote_tip(&feature2), None, "it was applied");

    // The resolve_* entry points report unknown on a failing lookup as well.
    fake.fail_next_reads(1);
    assert_unknown(
        c.resolve_delete_branch(repo, &feature2).await,
        "delete_branch",
    );
    fake.fail_next_reads(1);
    assert_unknown(
        c.resolve_create_branch(repo, &feature2, &c2).await,
        "create_branch",
    );

    // Writes were never repeated: one request per call.
    assert_eq!(fake.write_requests(FakeWrite::CreatePullRequest), 2);
    assert_eq!(fake.write_requests(FakeWrite::Merge), 3);
    assert_eq!(fake.write_requests(FakeWrite::DeleteRef), 2);
    sb.dump_fake_log();
}

// ---------------------------------------------------------------------------
// Shared adapter state
// ---------------------------------------------------------------------------

/// The forge client reuses the GitHub adapter's installation-token cache,
/// per-installation limiter and secondary-rate-limit pause state: one token
/// mint serves many calls, and a rate-limited installation is not called
/// again until its pause ends.
#[tokio::test(flavor = "multi_thread")]
async fn forge_client_shares_adapter_token_cache_limiter_and_pause() {
    let log = TestLog::new("forge_client_shares_adapter_token_cache_limiter_and_pause");
    let _guard = LogOnPanic(log.clone());
    let sb = fake_sandbox("shared", &log).await;
    let fake = sb.fake.as_ref().unwrap();
    const APP_ID: u64 = 12345;
    const INSTALLATION_ID: u64 = 4242;

    let tokens = Arc::new(InstallationTokenCache::new());
    let limiters = Arc::new(GitHubLimiterRegistry::new(4));
    let pauses = Arc::new(GitHubPauseState::new());
    let api = RealGitHubApiClient::new()
        .with_base_url(fake.base_url())
        .with_token_cache(tokens.clone())
        .with_limiter_registry(limiters.clone())
        .with_pause_state(pauses.clone());
    let mut install = token_install("unused");
    install.extra.remove("access_token");
    install.extra.insert("app_id".to_string(), json!(APP_ID));
    install.extra.insert("installation_id".to_string(), json!(INSTALLATION_ID));
    install.extra.insert("app_pem".to_string(), json!(TEST_APP_PEM));
    let client = GitHubForgeWriteClient::new(api, install);
    let repo = &sb.repo;

    assert_eq!(
        client.get_branch(repo, "main").await.unwrap().map(|b| b.sha),
        Some(sb.root_sha.clone())
    );
    assert!(client.list_branches_with_prefix(repo, "ma").await.unwrap().len() == 1);
    assert_eq!(
        fake.token_mints(),
        1,
        "the cached installation token is reused"
    );
    let now = chrono::Utc::now().timestamp();
    assert!(
        tokens.get_fresh(APP_ID, INSTALLATION_ID, now).is_some(),
        "shared cache populated"
    );
    assert!(
        limiters.known_installs().contains(&INSTALLATION_ID),
        "shared limiter used"
    );

    let reset = now + 600;
    fake.rate_limit_next_request(reset);
    match client.get_branch(repo, "main").await {
        Err(ForgeError::Paused { until_unix }) => assert!(until_unix >= reset),
        other => panic!("expected Paused, got {other:?}"),
    }
    assert!(
        pauses.is_paused(INSTALLATION_ID, now),
        "pause recorded in the shared state"
    );
    let sent = fake.request_log().len();
    match client.create_branch_if_absent(repo, "paused-branch", &sb.root_sha).await {
        Err(ForgeError::Paused { .. }) => {}
        other => panic!("expected Paused, got {other:?}"),
    }
    assert_eq!(
        fake.request_log().len(),
        sent,
        "nothing is sent while paused"
    );
    assert_eq!(fake.write_requests(FakeWrite::CreateRef), 0);
    sb.dump_fake_log();
}
