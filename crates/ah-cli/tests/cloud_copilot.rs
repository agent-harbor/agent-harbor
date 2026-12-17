// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M6 verification `copilot_launch_follow_land_canary`
//! (`milestones/2026-12-15-Cloud-Environments.milestones.org`;
//! `specs/Cloud-Environments.md` § The Copilot cloud agent route): the real
//! `ah` binary applies the environment (the committed
//! copilot-setup-steps.yml and the Agents secret), launches a task with
//! `--service copilot`, follows it to a terminal state in the registry and
//! lands its pull request's branch through `ah cloud land`.
//!
//! # Mocks
//!
//! `gh` is `tests/fixtures/mock-gh-copilot.sh`, first on `PATH`: real GitHub
//! costs Copilot premium requests and needs the coding-agent policy on, and
//! the canary runs on every change. The mock is backed by a real bare git
//! repository: the workflow is committed to its `agents` branch through the
//! contents-API path, the "agent" pushes a real branch, and `ah cloud land`
//! runs real git (fetch, merge, the pre-push hook, push) against it. The
//! mock's agent refuses to start unless the committed workflow reads the
//! Agents secret it names and that secret was written, which is what the
//! setup steps need to restore the bundle. Everything in `ah` is real: the
//! declaration, the renderer, the binding store, the registry (SQLite under
//! a temporary `AH_HOME`) and the lander.

#![allow(clippy::disallowed_methods)] // The failure log prints its path.

use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use ah_process_output::ReliableOutput;
use serde_json::Value;

const REPO: &str = "metacraft-labs/reprobuild";
const SECRET: &str = "ghs-canary-installation-token-4b9e1f0a";
const SESSION: &str = "6f9d2a10-3c4b-4d5e-8f70-a1b2c3d4e5f6";

/// A per-test log, printed (by path) only when the test fails.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).expect("log dir");
        let path = dir.join(format!("cloud-copilot-{name}-{}.log", std::process::id()));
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

/// The world of one test: a bare repository standing in for GitHub's, the
/// mock `gh`, a workspace with the declaration, and a fleet checkout.
struct Canary {
    root: tempfile::TempDir,
    bare: PathBuf,
    workspace: PathBuf,
    checkout: PathBuf,
    state: PathBuf,
    path: String,
}

impl Canary {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let r = root.path();
        let bare = r.join("reprobuild.git");
        git(
            r,
            &[
                "init",
                "--quiet",
                "--bare",
                "-b",
                "agents",
                bare.to_str().unwrap(),
            ],
        );
        let seed = r.join("seed");
        git(
            r,
            &[
                "clone",
                "--quiet",
                bare.to_str().unwrap(),
                seed.to_str().unwrap(),
            ],
        );
        std::fs::write(seed.join("README.md"), "seed\n").unwrap();
        git(&seed, &["add", "README.md"]);
        git(&seed, &["commit", "--quiet", "-m", "seed"]);
        git(
            &seed,
            &["push", "--quiet", "origin", "HEAD:refs/heads/agents"],
        );
        let work = r.join("mock-work");
        git(
            r,
            &[
                "clone",
                "--quiet",
                bare.to_str().unwrap(),
                work.to_str().unwrap(),
            ],
        );
        let checkout = r.join("fleet");
        git(
            r,
            &[
                "clone",
                "--quiet",
                bare.to_str().unwrap(),
                checkout.to_str().unwrap(),
            ],
        );

        let bin = r.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let gh = bin.join("gh");
        std::fs::copy(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/mock-gh-copilot.sh"),
            &gh,
        )
        .unwrap();
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!(
            "{}:{}",
            bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );

        let workspace = r.join("workspace");
        std::fs::create_dir_all(workspace.join(".agents")).unwrap();
        let fixture = std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../ah-cloud-sessions/tests/fixtures/cloud-environments.toml"),
        )
        .unwrap();
        std::fs::write(workspace.join(".agents/cloud-environments.toml"), fixture).unwrap();
        let state = r.join("gh-state");
        std::fs::create_dir_all(&state).unwrap();
        let _ = work;
        Self {
            bare,
            workspace,
            checkout,
            state,
            path,
            root,
        }
    }

    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(self.state.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Run `ah --json cloud --service copilot <args>` with `secret` (if any)
    /// as `AH_CLOUD_SECRET_ARTIFACT_READER`.
    fn ah(&self, log: &mut TestLog, args: &[&str], secret: Option<&str>) -> (i32, Value, String) {
        let home = self.root.path().join("home");
        let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
        git_env(&mut command)
            .args(["--json", "cloud", "--service", "copilot"])
            .args(args)
            .current_dir(&self.workspace)
            .env("PATH", &self.path)
            .env("HOME", &home)
            .env("AH_HOME", home.join("ah"))
            .env("AH_LOG_FILE", home.join("ah.log"))
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("XDG_STATE_HOME", home.join("state"))
            .env("XDG_CACHE_HOME", home.join("cache"))
            .env("MOCK_GH_STATE", &self.state)
            .env("MOCK_GH_BARE", &self.bare)
            .env("MOCK_GH_WORK", self.root.path().join("mock-work"))
            .env("MOCK_GH_REPO", REPO)
            .env_remove("AH_INSTANCE_NAME")
            .env_remove("GH_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("AH_CLOUD_SECRET_ARTIFACT_READER")
            .stdin(Stdio::null());
        if let Some(secret) = secret {
            command.env("AH_CLOUD_SECRET_ARTIFACT_READER", secret);
        }
        let output = command.reliable_output().expect("run ah");
        let status = output.status.code().unwrap_or(-1);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        log.line(format!(
            "$ ah --json cloud --service copilot {}\nexit {status}\nstdout:\n{stdout}\nstderr:\n{stderr}",
            args.join(" ")
        ));
        let json = serde_json::from_str(&stdout).unwrap_or(Value::Null);
        (status, json, format!("{stdout}\n{stderr}"))
    }

    /// Everything `ah` wrote that a secret must never reach: its output,
    /// its log, the gh call log, the binding store and the registry files.
    fn assert_secret_nowhere(&self, outputs: &[String]) {
        for text in outputs {
            assert!(!text.contains(SECRET), "the secret is in ah's output");
        }
        for call in self.calls() {
            assert!(
                !call.contains(SECRET),
                "the secret is in gh's arguments: {call}"
            );
        }
        fn walk(dir: &Path) {
            for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path);
                } else if let Ok(bytes) = std::fs::read(&path) {
                    let needle = SECRET.as_bytes();
                    assert!(
                        !bytes.windows(needle.len()).any(|w| w == needle),
                        "the secret is in {}",
                        path.display()
                    );
                }
            }
        }
        walk(&self.root.path().join("home"));
        walk(&self.bare);
    }
}

#[test]
fn copilot_launch_follow_land_canary() {
    let mut log = TestLog::new("canary");
    let canary = Canary::new();
    let mut outputs = Vec::new();

    // Apply: the Agents secret, the firewall variable and the committed
    // workflow.
    let (status, apply, out) = canary.ah(&mut log, &["env", "apply", "reprobuild"], Some(SECRET));
    outputs.push(out);
    assert_eq!(status, 0, "env apply: {apply}");
    assert_eq!(
        apply["applied"][0]["result"]["outcome"], "applied",
        "{apply}"
    );
    assert_eq!(
        apply["applied"][0]["result"]["binding"]["environment_id"],
        REPO
    );
    assert_eq!(
        std::fs::read_to_string(canary.state.join("secret-ARTIFACT_READER")).unwrap(),
        SECRET,
        "the Agents secret holds the value from AH_CLOUD_SECRET_ARTIFACT_READER"
    );
    assert_eq!(
        std::fs::read_to_string(
            canary.state.join("var-COPILOT_AGENT_FIREWALL_ALLOW_LIST_ADDITIONS")
        )
        .unwrap(),
        "devshells.example.com"
    );
    let committed = git(
        &canary.bare,
        &["show", "agents:.github/workflows/copilot-setup-steps.yml"],
    );
    let golden = std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
        "../ah-cloud-sessions/tests/golden/copilot/.github/workflows/copilot-setup-steps.yml",
    ))
    .unwrap();
    assert_eq!(
        format!("{committed}\n"),
        golden,
        "the rendered workflow is committed"
    );

    // The same declaration again: no gh call at all.
    let calls = canary.calls().len();
    let (status, again, out) = canary.ah(&mut log, &["env", "apply", "reprobuild"], Some(SECRET));
    outputs.push(out);
    assert_eq!(status, 0, "{again}");
    assert_eq!(
        again["applied"][0]["result"]["outcome"], "unchanged",
        "{again}"
    );
    assert_eq!(
        canary.calls().len(),
        calls,
        "an unchanged digest runs no gh"
    );
    let (_, env_status, _) = canary.ah(&mut log, &["env", "status", "reprobuild"], None);
    assert_eq!(
        env_status["environments"][0]["drift"], "in-sync",
        "{env_status}"
    );

    // Launch.
    let (status, launched, out) = canary.ah(
        &mut log,
        &[
            "launch",
            "--account",
            "default",
            "--repo",
            REPO,
            "--prompt",
            "Fix the build",
            "--batch",
            "canary-1",
            "--task-key",
            "CENV-M6",
        ],
        None,
    );
    outputs.push(out);
    assert_eq!(status, 0, "launch: {launched}");
    assert_eq!(launched["session_id"], SESSION);
    assert_eq!(launched["service"], "copilot");
    assert_eq!(
        std::fs::read_to_string(canary.state.join("prompt")).unwrap(),
        "Fix the build",
        "the prompt reached gh on stdin"
    );

    // Follow to a terminal state.
    let mut states = Vec::new();
    for _ in 0..5 {
        let (status, read, _) = canary.ah(&mut log, &["status", SESSION], None);
        assert_eq!(status, 0, "status: {read}");
        let state = read["state"].as_str().unwrap().to_owned();
        states.push(state.clone());
        if state == "finished" {
            assert_eq!(
                read["pull_request"],
                format!("https://github.com/{REPO}/pull/1")
            );
            break;
        }
    }
    assert_eq!(states, ["running", "running", "finished"]);

    // The registry has it, under copilot, finished.
    let home = canary.root.path().join("home");
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    let listed = command
        .args([
            "--json",
            "cloud",
            "--service",
            "copilot",
            "list",
            "--registry",
        ])
        .env("HOME", &home)
        .env("AH_HOME", home.join("ah"))
        .env("XDG_CONFIG_HOME", home.join("config"))
        .env("XDG_DATA_HOME", home.join("data"))
        .env("XDG_STATE_HOME", home.join("state"))
        .env("XDG_CACHE_HOME", home.join("cache"))
        .env_remove("AH_INSTANCE_NAME")
        .stdin(Stdio::null())
        .reliable_output()
        .unwrap();
    let listed: Value = serde_json::from_slice(&listed.stdout).unwrap();
    log.line(format!("registry: {listed}"));
    let record = listed["records"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["session_id"] == SESSION))
        .unwrap_or_else(|| panic!("the session is in the registry: {listed}"));
    assert_eq!(record["service"], "copilot");
    assert_eq!(record["state"], "finished");
    assert_eq!(record["batch_id"], "canary-1");
    assert_eq!(record["task_key"], "CENV-M6");

    // Land the pull request's branch.
    let before = git(&canary.bare, &["rev-parse", "refs/heads/agents"]);
    let checkout = canary.checkout.to_str().unwrap().to_owned();
    let (status, landed, out) =
        canary.ah(&mut log, &["land", SESSION, "--checkout", &checkout], None);
    outputs.push(out);
    assert_eq!(status, 0, "land: {landed}");
    assert_eq!(landed["status"], "landed", "{landed}");
    let after = git(&canary.bare, &["rev-parse", "refs/heads/agents"]);
    assert_ne!(before, after);
    assert!(
        git(&canary.bare, &["show", "agents:AGENT.md"]).contains("Fix the build"),
        "the agent's commit is on agents"
    );
    canary.assert_secret_nowhere(&outputs);
}

#[test]
fn copilot_launch_reports_a_disabled_coding_agent_with_where_to_enable_it() {
    let mut log = TestLog::new("disabled");
    let canary = Canary::new();
    std::fs::write(canary.state.join("policy-off"), "").unwrap();
    let (status, answer, _) = canary.ah(
        &mut log,
        &[
            "launch",
            "--account",
            "default",
            "--repo",
            REPO,
            "--prompt",
            "p",
            "--batch",
            "b",
            "--task-key",
            "k",
        ],
        None,
    );
    assert_eq!(status, 13, "{answer}");
    assert_eq!(
        answer["error"]["code"], "copilot_agent_disabled",
        "{answer}"
    );
    let message = answer["error"]["message"].as_str().unwrap();
    assert!(message.contains("not enabled"), "{message}");
    assert!(
        message.contains("https://github.com/settings/copilot"),
        "{message}"
    );
}

#[test]
fn copilot_apply_without_the_secret_value_writes_nothing() {
    let mut log = TestLog::new("no-secret");
    let canary = Canary::new();
    let (status, answer, _) = canary.ah(&mut log, &["env", "apply", "reprobuild"], None);
    assert_ne!(status, 0, "{answer}");
    let row = &answer["applied"][0]["result"];
    assert_eq!(row["code"], "secret_missing", "{answer}");
    assert!(
        row["message"].as_str().unwrap().contains("AH_CLOUD_SECRET_ARTIFACT_READER"),
        "{answer}"
    );
    assert!(
        canary.calls().is_empty(),
        "no gh call: {:?}",
        canary.calls()
    );
    let (_, env_status, _) = canary.ah(&mut log, &["env", "status", "reprobuild"], None);
    assert_eq!(
        env_status["environments"][0]["drift"], "not-applied",
        "{env_status}"
    );
}

#[test]
fn copilot_land_refuses_a_running_task_and_other_commands_are_unsupported() {
    let mut log = TestLog::new("refusals");
    let canary = Canary::new();
    // The workflow and the secret must exist for the mock agent to start.
    let (status, _, _) = canary.ah(&mut log, &["env", "apply", "reprobuild"], Some(SECRET));
    assert_eq!(status, 0);
    let (status, _, _) = canary.ah(
        &mut log,
        &[
            "launch",
            "--account",
            "default",
            "--repo",
            REPO,
            "--prompt",
            "p",
            "--batch",
            "b",
            "--task-key",
            "k",
        ],
        None,
    );
    assert_eq!(status, 0);
    let checkout = canary.checkout.to_str().unwrap().to_owned();
    let (status, refused, _) =
        canary.ah(&mut log, &["land", SESSION, "--checkout", &checkout], None);
    assert_eq!(status, 10, "{refused}");
    assert_eq!(refused["refusal"], "session_not_stopped", "{refused}");

    let (status, answer, _) = canary.ah(&mut log, &["log", SESSION], None);
    assert_eq!(status, 18, "{answer}");
    assert_eq!(answer["error"]["code"], "unsupported");
    assert!(
        answer["error"]["message"].as_str().unwrap().contains("no Copilot route"),
        "{answer}"
    );
    let (status, answer, _) = canary.ah(&mut log, &["status", "not/an-id"], None);
    assert_eq!(status, 2, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_session_id", "{answer}");
}
