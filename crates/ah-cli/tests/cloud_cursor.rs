// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M5 verification `cursor_launch_follow_land_canary`
//! (`milestones/2026-12-15-Cloud-Environments.milestones.org`): a task
//! launched with `--service cursor` in the canary repository restores the
//! bundle, reaches a terminal state in the registry, and its pull request
//! lands through `ah cloud land`. Run as the real `ah` binary.
//!
//! # Mocks
//!
//! - **Cursor's API** is `crates/ah-cloud-sessions/tests/common/cursor_mock.rs`,
//!   a real HTTP server on 127.0.0.1 in the OpenAPI's shapes, reached through
//!   `AH_CURSOR_API_BASE_URL`; the mock run is the default because no Cursor
//!   API key is held on test hosts and a live agent spends the account's
//!   model pool. `cursor_launch_follow_land_canary_live` runs the same flow
//!   against `api.cursor.com` when `CURSOR_API_KEY`,
//!   `AH_CURSOR_CANARY_REPO` and `AH_CURSOR_CANARY_CHECKOUT` are set, and
//!   skips (saying why) otherwise.
//! - **The agent's VM** is replaced by a clone that commits and pushes the
//!   agent's branch to the canary repository, which is what a Cursor agent
//!   does before Cursor opens the pull request; "restores the bundle" is
//!   checked on what Cursor is given to run: the environment's
//!   `environmentJson` runs the rendered setup, whose text restores the
//!   bundle and fails the setup when it was not restored.
//! - **GitHub** is a local bare repository. Everything that lands is real:
//!   `git`, the checkout's `pre-push` gate, and the binary's registry.

#![allow(clippy::disallowed_methods)] // Test setup runs git through `Command`.

#[path = "../../ah-cloud-sessions/tests/common/cursor_mock.rs"]
mod cursor_mock;

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_cli::cloud::registry::Registry;
use ah_domain_types::cloud_session::{
    CloudLandStatus, CloudLandStep, CloudSessionRecord, CloudSessionState,
};
use ah_process_output::ReliableOutput;
use axum::http::Method;
use cursor_mock::{CursorMock, KEY};
use serde_json::Value;

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-cursor-{name}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create log");
        Self { path, file }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        writeln!(self.file, "{}", text.as_ref()).expect("append log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.path.display());
        }
    }
}

// ---------------------------------------------------------------------------
// git

fn git_env(command: &mut Command) -> &mut Command {
    command
        .env("GIT_AUTHOR_NAME", "Test Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fleet Host")
        .env("GIT_COMMITTER_EMAIL", "fleet@example.invalid")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let mut command = Command::new("git");
    git_env(&mut command).arg("-C").arg(dir).args(args).stdin(Stdio::null());
    let out = command.reliable_output().expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} in {}: {}",
        dir.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(path: &Path, text: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir");
    }
    std::fs::write(path, text).expect("write file");
}

/// The canary repository (`<root>/canary.git`, branch `agents`), the fleet
/// checkout landing on it (whose `pre-push` gate logs that it ran), and the
/// "VM" clone the agent pushes from.
fn canary(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let bare = root.join("canary.git");
    git(
        root,
        &[
            "init",
            "--quiet",
            "--bare",
            "-b",
            "agents",
            bare.to_str().unwrap(),
        ],
    );
    let seed = root.join("seed");
    git(
        root,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            seed.to_str().unwrap(),
        ],
    );
    write(&seed.join("README.md"), "canary\n");
    git(&seed, &["add", "README.md"]);
    git(&seed, &["commit", "--quiet", "-m", "seed"]);
    git(
        &seed,
        &["push", "--quiet", "origin", "HEAD:refs/heads/agents"],
    );
    let fleet = root.join("fleet");
    git(
        root,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            fleet.to_str().unwrap(),
        ],
    );
    let hook = fleet.join(".git/hooks/pre-push");
    write(
        &hook,
        &format!(
            "#!/bin/sh\necho ran >> '{}.gate-ran'\nexit 0\n",
            fleet.display()
        ),
    );
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
    let vm = root.join("vm");
    git(
        root,
        &[
            "clone",
            "--quiet",
            bare.to_str().unwrap(),
            vm.to_str().unwrap(),
        ],
    );
    (bare, fleet, vm)
}

// ---------------------------------------------------------------------------
// the binary

const DECLARATION: &str = r#"
[family.devshell-canary]
create = { shipped = "devshell-bundle", project = "ah-cloud-canary", system = "x86_64-linux" }
upload = { shipped = "github-release", repository = "agent-harbor/devshell-bundles" }
access = { shipped = "github-release", app-id = 1234567, installation-id = 76543210 }

[environment.canary]
bundle = { selector = "ah-cloud-canary", family = "devshell-canary" }
repos = ["agent-harbor/ah-cloud-canary"]
network = { level = "limited", hosts = [] }
secrets = ["ARTIFACT_READER"]
on-start = ["true"]

[environment.canary.services]
cursor = { accounts = ["work"] }
"#;

struct Run {
    status: i32,
    stdout: String,
    stderr: String,
}

impl Run {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not one JSON answer ({e}): {}", self.stdout))
    }

    /// Each stdout line as JSON (the `--follow` / `watch` streams).
    fn json_lines(&self) -> Vec<Value> {
        self.stdout
            .lines()
            .filter(|l| l.starts_with('{'))
            .map(|l| serde_json::from_str(l).expect("a JSON line"))
            .collect()
    }
}

/// The isolated environment of every run.
struct Env {
    home: tempfile::TempDir,
    workspace: PathBuf,
    base: Option<String>,
    key: Option<String>,
}

impl Env {
    fn new(workspace: &Path, base: Option<String>, key: Option<String>) -> Self {
        Self {
            home: tempfile::tempdir().expect("home"),
            workspace: workspace.to_path_buf(),
            base,
            key,
        }
    }

    async fn ah(&self, log: &mut TestLog, args: &[&str]) -> Run {
        let home = self.home.path().to_path_buf();
        let all: Vec<String> = args.iter().map(|a| (*a).to_owned()).collect();
        let cwd = self.workspace.clone();
        let base = self.base.clone();
        let key = self.key.clone();
        let logged = all.clone();
        let output = tokio::task::spawn_blocking(move || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
            git_env(&mut command)
                .args(&all)
                .current_dir(&cwd)
                .env("HOME", &home)
                .env("AH_HOME", home.join("ah"))
                .env("AH_LOG_FILE", home.join("ah.log"))
                .env("XDG_CONFIG_HOME", home.join("config"))
                .env("XDG_DATA_HOME", home.join("data"))
                .env("XDG_STATE_HOME", home.join("state"))
                .env("XDG_CACHE_HOME", home.join("cache"))
                .env_remove("CURSOR_API_KEY")
                .env_remove("AH_CURSOR_API_BASE_URL")
                .env_remove("AH_CURSOR_MODEL")
                .env_remove("AH_INSTANCE_NAME")
                .env_remove("TMUX")
                .env_remove("TMUX_PANE")
                .stdin(Stdio::null());
            if let Some(base) = &base {
                command.env("AH_CURSOR_API_BASE_URL", base);
            }
            if let Some(key) = &key {
                command.env("CURSOR_API_KEY", key);
            }
            command.reliable_output().expect("run ah")
        })
        .await
        .expect("join the ah run");
        let run = Run {
            status: output.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        };
        log.line(format!(
            "$ ah {}\nexit {}\nstdout:\n{}\nstderr:\n{}\n",
            logged.join(" "),
            run.status,
            run.stdout,
            run.stderr
        ));
        if let Some(key) = &self.key {
            assert!(
                !run.stdout.contains(key.as_str()) && !run.stderr.contains(key.as_str()),
                "the API key was printed"
            );
        }
        run
    }

    async fn record(&self, session_id: &str) -> CloudSessionRecord {
        let db = find_named(self.home.path(), "state.db")
            .into_iter()
            .next()
            .expect("the binary's state.db");
        let registry = Registry::open(&db, None).await.expect("open the local registry");
        registry.get_local(session_id).await.expect("read").expect("a record")
    }
}

fn find_named(dir: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().is_some_and(|n| n == name) {
                found.push(path);
            }
        }
    }
    found
}

/// The canary flow's checks after a landing: the agent's commit is on the
/// landing branch, the gate ran, and the registry records the landing.
async fn assert_landed(
    env: &Env,
    bare: &Path,
    fleet: &Path,
    id: &str,
    agent_commit: &str,
    land: &Run,
) {
    assert_eq!(land.status, 0, "{}\n{}", land.stdout, land.stderr);
    let report = land.json();
    assert_eq!(report["status"], "landed", "{report}");
    let tip = git(bare, &["rev-parse", "refs/heads/agents"]);
    let contained = Command::new("git")
        .args([
            "-C",
            bare.to_str().unwrap(),
            "merge-base",
            "--is-ancestor",
            agent_commit,
            &tip,
        ])
        .status()
        .expect("git merge-base");
    assert!(
        contained.success(),
        "the agent's commit {agent_commit} is on agents ({tip})"
    );
    let gate = std::fs::read_to_string(format!("{}.gate-ran", fleet.display())).unwrap_or_default();
    assert!(
        gate.lines().count() >= 1,
        "the checkout's pre-push gate ran"
    );
    let record = env.record(id).await;
    assert!(
        record
            .lands
            .iter()
            .any(|l| l.step == CloudLandStep::Done && l.status == CloudLandStatus::Ok),
        "the landing is recorded: {:?}",
        record.lands
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_launch_follow_land_canary() {
    let mut log = TestLog::new("canary");
    let mock = CursorMock::start().await;
    let root = tempfile::tempdir().unwrap();
    let (bare, fleet, vm) = canary(root.path());
    let workspace = root.path().join("workspace");
    write(
        &workspace.join(".agents/cloud-environments.toml"),
        DECLARATION,
    );
    let env = Env::new(&workspace, Some(mock.base.clone()), Some(KEY.to_owned()));

    // 1. The environment: the rendered environment.json goes to Cursor, and
    //    the setup it installs restores the bundle.
    let rendered_dir = root.path().join("rendered");
    let run = env
        .ah(
            &mut log,
            &[
                "cloud",
                "env",
                "render",
                "canary",
                "--service",
                "cursor",
                "--out",
                rendered_dir.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let setup = std::fs::read_to_string(rendered_dir.join(".cursor/ah-setup.sh"))
        .expect("the rendered setup");
    assert!(
        setup.contains("restore.sh") && setup.contains("--activate"),
        "the setup restores the bundle"
    );
    assert!(
        setup.contains("was not restored") && setup.contains("exit 1"),
        "a setup that did not restore fails"
    );

    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "env",
                "apply",
                "canary",
                "--account",
                "work",
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let environment = {
        let state = mock.lock();
        assert_eq!(state.environments.len(), 1);
        state.environments.values().next().cloned().unwrap()
    };
    let installed: Value = serde_json::from_str(&environment.environment_json).unwrap();
    assert_eq!(installed["install"], "bash .cursor/ah-setup.sh");
    assert_eq!(
        std::fs::read_to_string(rendered_dir.join(".cursor/environment.json")).unwrap(),
        environment.environment_json,
        "Cursor holds exactly the rendered environment.json"
    );
    assert_eq!(environment.builds, 1);
    assert_eq!(
        environment.repos,
        ["https://github.com/agent-harbor/ah-cloud-canary"]
    );

    // Applying again writes nothing.
    let writes = mock.writes().len();
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "env",
                "apply",
                "canary",
                "--account",
                "work",
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(
        mock.writes().len(),
        writes,
        "an unchanged environment is not written again"
    );

    // 2. Launch in the bound environment.
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "launch",
                "--account",
                "work",
                "--repo",
                "agent-harbor/ah-cloud-canary",
                "--prompt",
                "Add a canary line to README.md",
                "--batch",
                "canary-b1",
                "--task-key",
                "canary-1",
                "--environment",
                "canary",
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let id = run.json()["session_id"].as_str().expect("a session id").to_owned();
    let agent = mock.only_agent();
    assert_eq!(agent.id, id);
    assert_eq!(agent.env_name.as_deref(), Some(environment.name.as_str()));
    assert!(agent.auto_create_pr);
    let record = env.record(&id).await;
    assert_eq!(record.service, "cursor");
    assert_eq!(record.account, "work");
    assert_eq!(record.batch_id, "canary-b1");
    assert_eq!(record.task_key, "canary-1");
    assert_eq!(record.repo, "agent-harbor/ah-cloud-canary");
    assert_eq!(record.state, CloudSessionState::Running);

    // The agent works: it pushes its branch, and Cursor opens the PR.
    let branch = "cursor/canary-1-a1b2";
    git(&vm, &["checkout", "--quiet", "-b", branch]);
    write(&vm.join("README.md"), "canary\ncanary line\n");
    git(&vm, &["commit", "--quiet", "-am", "Add a canary line"]);
    git(
        &vm,
        &[
            "push",
            "--quiet",
            "origin",
            &format!("HEAD:refs/heads/{branch}"),
        ],
    );
    let agent_commit = git(&vm, &["rev-parse", "HEAD"]);
    let pr = "https://github.com/agent-harbor/ah-cloud-canary/pull/1";
    mock.push_branch(&id, bare.to_str().unwrap(), branch, Some(pr));

    // Negative control: a running agent is not landed.
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "land",
                &id,
                "--checkout",
                fleet.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(run.status, 10, "{}", run.stdout);
    assert_eq!(run.json()["refusal"], "session_not_stopped");
    assert_eq!(
        git(&bare, &["rev-parse", "refs/heads/agents"]),
        git(&fleet, &["rev-parse", "HEAD"]),
        "nothing was pushed"
    );

    // 3. Follow until it stops; each change is recorded.
    mock.lock().advance_on_read = true;
    // `watch --once` reads every open session of the batch once; the mock's
    // run moves one step per read, so a few passes reach the end (the
    // watcher's own interval is at least 10 s).
    let mut states: Vec<String> = Vec::new();
    for _ in 0..5 {
        let run = env
            .ah(
                &mut log,
                &[
                    "--json",
                    "cloud",
                    "--service",
                    "cursor",
                    "watch",
                    "--batch",
                    "canary-b1",
                    "--once",
                ],
            )
            .await;
        assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
        states.extend(
            run.json_lines()
                .iter()
                .map(|l| l["state"].as_str().unwrap_or_default().to_owned()),
        );
        if states.last().map(String::as_str) == Some("finished") {
            break;
        }
    }
    assert_eq!(
        states.first().map(String::as_str),
        Some("running"),
        "{states:?}"
    );
    assert_eq!(
        states.last().map(String::as_str),
        Some("finished"),
        "{states:?}"
    );
    let record = env.record(&id).await;
    assert_eq!(
        record.state,
        CloudSessionState::Finished,
        "the registry holds the terminal state"
    );
    assert_eq!(record.branches, [branch]);

    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "status", &id],
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let status = run.json();
    assert_eq!(status["state"], "finished");
    assert_eq!(status["pull_request"], pr);
    assert_eq!(status["branches"][0], branch);

    // 4. Land the pull request's branch.
    let land = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "land",
                &id,
                "--checkout",
                fleet.to_str().unwrap(),
            ],
        )
        .await;
    assert_landed(&env, &bare, &fleet, &id, &agent_commit, &land).await;

    // The key went only into the Authorization header.
    for r in &mock.lock().requests {
        assert_eq!(
            r.authorization.as_deref(),
            Some(format!("Bearer {KEY}").as_str())
        );
        assert!(!r.body.to_string().contains(KEY));
    }
    let record = env.record(&id).await;
    assert!(
        !serde_json::to_string(&record).unwrap().contains(KEY),
        "the registry never holds the key"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_commands_report_auth_errors_and_refuse_claude_only_routes() {
    let mut log = TestLog::new("errors");
    let mock = CursorMock::start().await;
    let root = tempfile::tempdir().unwrap();
    let workspace = root.path().join("workspace");
    write(
        &workspace.join(".agents/cloud-environments.toml"),
        DECLARATION,
    );
    let id = "bc-00000000-0000-4000-8000-000000000001";

    // No key: exit 3 (login_missing), nothing sent.
    let env = Env::new(&workspace, Some(mock.base.clone()), None);
    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "status", id],
        )
        .await;
    assert_eq!(run.status, 3, "{}", run.stdout);
    assert_eq!(run.json()["error"]["code"], "login_missing");
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "env",
                "apply",
                "canary",
                "--account",
                "work",
            ],
        )
        .await;
    assert_ne!(run.status, 0, "{}", run.stdout);
    assert!(run.stdout.contains("login_missing"), "{}", run.stdout);
    assert!(
        mock.lock().requests.is_empty(),
        "nothing reached Cursor without a key"
    );

    // A refused key: exit 3 (login_expired).
    let env = Env::new(
        &workspace,
        Some(mock.base.clone()),
        Some("key_revoked".to_owned()),
    );
    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "status", id],
        )
        .await;
    assert_eq!(run.status, 3, "{}", run.stdout);
    assert_eq!(run.json()["error"]["code"], "login_expired");

    let env = Env::new(&workspace, Some(mock.base.clone()), Some(KEY.to_owned()));
    // Unknown agent: exit 4. A malformed id: exit 2, nothing sent.
    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "status", id],
        )
        .await;
    assert_eq!(run.status, 4, "{}", run.stdout);
    let before = mock.lock().requests.len();
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "status",
                "bc-../../v1/me",
            ],
        )
        .await;
    assert_eq!(run.status, 2, "{}", run.stdout);
    assert_eq!(mock.lock().requests.len(), before);

    // Launch in an environment never applied: refused before any call.
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "launch",
                "--account",
                "work",
                "--repo",
                "o/r",
                "--prompt",
                "x",
                "--batch",
                "b",
                "--task-key",
                "k",
                "--environment",
                "canary",
            ],
        )
        .await;
    assert_eq!(run.json()["error"]["code"], "not_applied", "{}", run.stdout);
    assert_eq!(mock.lock().requests.len(), before);

    // Claude Code's own routes are refused with exit 18, naming why.
    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "approve", id],
        )
        .await;
    assert_eq!(run.status, 18, "{}", run.stdout);
    assert!(run.json()["error"]["message"].as_str().unwrap().contains("no approvals"));

    // A follow-up to an archived agent: exit 7.
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "launch",
                "--account",
                "work",
                "--repo",
                "o/r",
                "--prompt",
                "x",
                "--batch",
                "b",
                "--task-key",
                "k",
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stdout);
    let launched = run.json()["session_id"].as_str().unwrap().to_owned();
    assert_eq!(mock.requests(&Method::POST, "/v1/agents").len(), 1);
    mock.set_run_status(&launched, "FINISHED", None);
    mock.archive(&launched);
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "send",
                &launched,
                "more please",
            ],
        )
        .await;
    assert_eq!(run.status, 7, "{}", run.stdout);
    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "log", &launched],
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stdout);
    assert_eq!(run.json()["runs"][0]["status"], "FINISHED");
    let run = env
        .ah(
            &mut log,
            &["--json", "cloud", "--service", "cursor", "list"],
        )
        .await;
    assert_eq!(run.json()["sessions"][0]["id"], launched.as_str());
}

/// The canary against the real service. Skipped, saying why, unless
/// `CURSOR_API_KEY` (a dashboard API key), `AH_CURSOR_CANARY_REPO`
/// (`owner/name` of the canary repository, connected to Cursor) and
/// `AH_CURSOR_CANARY_CHECKOUT` (a clean checkout of it with an `agents`
/// branch to land on) are set. It launches a real, billed agent.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cursor_launch_follow_land_canary_live() {
    let vars: Vec<Option<String>> = [
        "CURSOR_API_KEY",
        "AH_CURSOR_CANARY_REPO",
        "AH_CURSOR_CANARY_CHECKOUT",
    ]
    .iter()
    .map(|v| std::env::var(v).ok().filter(|s| !s.trim().is_empty()))
    .collect();
    let [Some(key), Some(repo), Some(checkout)] =
        [vars[0].clone(), vars[1].clone(), vars[2].clone()]
    else {
        eprintln!(
            "skipped: the live Cursor canary needs CURSOR_API_KEY, AH_CURSOR_CANARY_REPO and AH_CURSOR_CANARY_CHECKOUT"
        );
        return;
    };
    let mut log = TestLog::new("canary-live");
    let checkout = PathBuf::from(checkout);
    let env = Env::new(
        &checkout,
        std::env::var("AH_CURSOR_API_BASE_URL").ok(),
        Some(key),
    );
    let task_key = format!("cursor-canary-{}", std::process::id());
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "launch",
                "--account",
                "canary",
                "--repo",
                &repo,
                "--prompt",
                "Append one line `cursor canary` to CANARY.md and commit it.",
                "--batch",
                &task_key,
                "--task-key",
                &task_key,
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}\n{}", run.stdout, run.stderr);
    let id = run.json()["session_id"].as_str().expect("a session id").to_owned();
    let run = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "log",
                &id,
                "--follow",
                "--interval",
                "30",
            ],
        )
        .await;
    assert_eq!(run.status, 0, "{}", run.stderr);
    let record = env.record(&id).await;
    assert_eq!(record.state, CloudSessionState::Finished, "{record:?}");
    let land = env
        .ah(
            &mut log,
            &[
                "--json",
                "cloud",
                "--service",
                "cursor",
                "land",
                &id,
                "--checkout",
                checkout.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(land.status, 0, "{}\n{}", land.stdout, land.stderr);
    assert_eq!(land.json()["status"], "landed");
}
