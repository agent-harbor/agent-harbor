// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CENV-M8 verification `antigravity_launch_follow_land_canary`
//! (`milestones/2026-12-15-Cloud-Environments.milestones.org`): an
//! environment applied with `ah cloud env apply --service antigravity`, a
//! task launched through `agy --remote-agent` in a pty in it, followed to
//! `finished`, and the branch its VM pushed landed through `ah cloud land`'s
//! lander (`ah_cli::cloud::land::land`).
//!
//! `antigravity_launch_status_land_through_the_cli` drives the same steps
//! through the binary's session commands (`ah cloud --service antigravity
//! launch|status|land`, `crates/ah-cli/src/cloud/antigravity.rs`), which
//! answered `unsupported` (exit 18) until they were routed to the service.
//!
//! # Mocks
//!
//! By default agy is the mock of `crates/ah-cloud-sessions/tests/support`
//! (`mock_agy.py`, the screens Track G captured on agy 1.5.30-1.5.32 and the
//! assumed ones `screen.rs` marks), and GitHub is local bare repositories:
//! the real agy needs a Google AI Pro/Ultra login and runs real cloud VMs.
//! The `ah` binary, the pty, the editor stand-in, the lock, the binding
//! store, git and the lander are real.
//!
//! **Live** (`AH_ANTIGRAVITY_LIVE=1`): the same steps on this device's agy
//! login and GitHub. `AH_ANTIGRAVITY_LIVE_REPO` (`owner/name`, the
//! `antigravity-for-github` App installed on its owner),
//! `AH_ANTIGRAVITY_LIVE_LAND_TO` (a branch of it to land on) and
//! `AH_ANTIGRAVITY_LIVE_CHECKOUT` (a clean checkout of it, remote `origin`)
//! are required; `AH_ANTIGRAVITY_LIVE_PROJECT` names the remote project
//! (default `ah-cloud-canary`). It creates a real remote conversation and
//! pushes to the landing branch.

#![allow(clippy::disallowed_methods)] // A failing test prints its log's path (AGENTS.md, test logs).

#[path = "../../ah-cloud-sessions/tests/support/world.rs"]
mod world;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_cli::cloud::land::{LandRecorder, LandRequest, LandSource, LandStatus, land};
use ah_cloud_sessions::antigravity::{AgyConfig, AntigravityService, GITHUB_BASE, Timeouts};
use ah_cloud_sessions::cloud_service::{Account, CloudService, Cursor, TaskResult, TaskSpec};
use ah_cloud_sessions::state::CloudState;
use ah_cloud_sessions::{BindingStore, ServiceId, binding};
use ah_domain_types::cloud_session::CloudSessionLand;
use ah_process_output::ReliableOutput as _;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use world::{CANARY, World, declaration, git, rendered, setup_script};

/// A per-test log, printed (by path and size) only when the test fails.
struct TestLog {
    path: PathBuf,
    text: String,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-cli-test-logs");
        std::fs::create_dir_all(&dir).unwrap();
        Self {
            path: dir.join(format!(
                "cloud-antigravity-{name}-{}.log",
                std::process::id()
            )),
            text: String::new(),
        }
    }

    fn line(&mut self, text: impl AsRef<str>) {
        self.text.push_str(text.as_ref());
        self.text.push('\n');
        let _ = std::fs::write(&self.path, &self.text);
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "test log: {} ({} bytes)",
                self.path.display(),
                self.text.len()
            );
        }
    }
}

struct Run {
    status: i32,
    stdout: String,
}

/// The `ah` binary in `ws`, on the world's agy (mock) and state directory.
fn ah(log: &mut TestLog, world: &World, ws: &Path, args: &[&str]) -> Run {
    let output = Command::new(env!("CARGO_BIN_EXE_ah"))
        .args(args)
        .current_dir(ws)
        .env("HOME", world.home())
        .env("AH_HOME", world.state_dir())
        .env("AH_LOG_FILE", world.root().join("ah.log"))
        .env("XDG_CONFIG_HOME", world.root().join("config"))
        .env("XDG_DATA_HOME", world.root().join("data"))
        .env("XDG_STATE_HOME", world.root().join("xdg-state"))
        .env("XDG_CACHE_HOME", world.root().join("cache"))
        .env("AH_ANTIGRAVITY_AGY", world::mock_agy())
        .env("AH_ANTIGRAVITY_GIT_BASE", world.git_base())
        .env("AGY_MOCK_STATE", world.mock_state_path())
        .env_remove("AH_INSTANCE_NAME")
        .stdin(std::process::Stdio::null())
        .reliable_output()
        .expect("run ah");
    let run = Run {
        status: output.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
    };
    log.line(format!(
        "$ ah {}\nstatus {}\n{}\n{}",
        args.join(" "),
        run.status,
        run.stdout,
        String::from_utf8_lossy(&output.stderr)
    ));
    run
}

fn workspace(world: &World, text: &str) -> PathBuf {
    let ws = world.root().join("ws");
    std::fs::create_dir_all(ws.join(".agents")).unwrap();
    std::fs::write(ws.join(".agents/cloud-environments.toml"), text).unwrap();
    ws
}

#[derive(Default)]
struct Steps(Vec<CloudSessionLand>);

#[async_trait::async_trait]
impl LandRecorder for Steps {
    async fn record(&mut self, step: &CloudSessionLand) -> Result<(), String> {
        self.0.push(step.clone());
        Ok(())
    }
}

/// Follow until `finished` (at most `max` looks, `pause` apart).
async fn follow_to_finished(
    svc: &AntigravityService,
    s: &ah_cloud_sessions::cloud_service::SessionRef,
    max: usize,
    pause: Duration,
    log: &mut TestLog,
) -> Vec<CloudState> {
    let mut cursor = Cursor::default();
    let mut states = Vec::new();
    for _ in 0..max {
        let (events, next) = svc.poll(s, cursor).await.unwrap();
        cursor = next;
        for e in &events {
            log.line(format!("poll: {} ({})", e.state, e.detail));
            states.push(e.state);
        }
        if states.last() == Some(&CloudState::Finished) {
            break;
        }
        tokio::time::sleep(pause).await;
    }
    states
}

#[tokio::test(flavor = "multi_thread")]
async fn antigravity_launch_follow_land_canary() {
    if std::env::var("AH_ANTIGRAVITY_LIVE").as_deref() == Ok("1") {
        return live_canary().await;
    }
    let mut log = TestLog::new("canary");
    let world = World::new();
    let text = declaration("canary", &[CANARY], "repro hooks ensure --vcs");
    let ws = workspace(&world, &text);

    // Apply through the binary: the rendered env-setup.sh is the project's.
    let run = ah(
        &mut log,
        &world,
        &ws,
        &[
            "cloud",
            "env",
            "apply",
            "reprobuild",
            "--service",
            "antigravity",
            "--json",
        ],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let applied: Value = serde_json::from_str(&run.stdout).unwrap();
    assert_eq!(
        applied["applied"][0]["result"]["outcome"], "applied",
        "{applied}"
    );
    let r = rendered(&text);
    let script = setup_script(&r).to_string();
    assert_eq!(
        world.mock_state()["projects"]["canary"]["setup_script"],
        script.as_str()
    );
    let run = ah(
        &mut log,
        &world,
        &ws,
        &["cloud", "env", "status", "reprobuild", "--json"],
    );
    assert_eq!(run.status, 0, "{}", run.stdout);
    let status: Value = serde_json::from_str(&run.stdout).unwrap();
    let row = status["environments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["service"] == "antigravity")
        .cloned()
        .unwrap();
    assert_eq!(row["drift"], "in-sync", "{status}");

    // Launch, follow and read the result through the service, on the same
    // state directory as the binary.
    let store = BindingStore::at(world.state_dir().join(binding::BINDINGS_FILE));
    let bound = store.get(ServiceId::Antigravity, "default", "reprobuild").unwrap().unwrap();
    assert_eq!(bound.environment_id, "canary");
    let svc = world.service();
    let s = svc
        .launch(
            &Account("default".into()),
            &bound,
            &world::task("canary-readme"),
        )
        .await
        .unwrap();
    let states = follow_to_finished(&svc, &s, 6, Duration::ZERO, &mut log).await;
    assert_eq!(states, [CloudState::Running, CloudState::Finished]);
    let TaskResult::Branch { repo, branch } = svc.result(&s).await.unwrap() else {
        panic!("no branch")
    };
    assert_eq!(
        (repo.as_deref(), branch.as_str()),
        (Some(CANARY), "ah/antigravity/canary-readme")
    );

    // Land it on `agents` of the canary repository.
    let url = format!("{}{CANARY}.git", world.git_base());
    let checkout = world.root().join("checkout");
    git(
        world.root(),
        &["clone", "-q", &url, checkout.to_str().unwrap()],
    );
    let request = LandRequest {
        session_id: s.session_id.clone(),
        checkout: checkout.clone(),
        remote: "origin".into(),
        to: Some("agents".into()),
        source: LandSource::Branch(Some(branch.clone())),
        session_repo: Some(url.clone()),
        session_branches: vec![branch.clone()],
        host: "test-host".into(),
        echo_push_output: false,
    };
    let mut steps = Steps::default();
    let report = land(&request, &mut steps).await.unwrap();
    log.line(format!("{report:#?}"));
    assert_eq!(report.status, LandStatus::Landed, "{report:#?}");
    assert!(!steps.0.is_empty());

    // The landed commit is the VM's, made with the applied setup script.
    let landed = world.root().join("landed");
    git(
        world.root(),
        &[
            "clone",
            "-q",
            "-b",
            "agents",
            &url,
            landed.to_str().unwrap(),
        ],
    );
    let task_file = std::fs::read_to_string(landed.join("ANTIGRAVITY_TASK.md")).unwrap();
    let sha = hex::encode(Sha256::digest(script.as_bytes()));
    assert!(
        task_file.contains(&format!("setup-script-sha256: {sha}")),
        "{task_file}"
    );
    assert!(
        task_file.contains(&format!("conversation: {}", s.session_id)),
        "{task_file}"
    );
}

#[test]
fn cloud_env_apply_on_antigravity_names_the_owner_missing_the_github_app() {
    let mut log = TestLog::new("github-app");
    let world = World::new();
    let ws = workspace(
        &world,
        &declaration("mixed", &[CANARY, "metacraft-labs/reprobuild"], "true"),
    );
    let run = ah(
        &mut log,
        &world,
        &ws,
        &[
            "cloud",
            "env",
            "apply",
            "reprobuild",
            "--service",
            "antigravity",
            "--json",
        ],
    );
    assert_ne!(run.status, 0, "{}", run.stdout);
    let value: Value = serde_json::from_str(&run.stdout).unwrap();
    let result = &value["applied"][0]["result"];
    assert_eq!(result["outcome"], "failed", "{value}");
    assert_eq!(result["code"], "github_app_missing", "{value}");
    let message = result["message"].as_str().unwrap();
    assert!(
        message.contains("metacraft-labs") && message.contains("installations/new"),
        "{message}"
    );
    assert!(world.mock_state()["projects"].get("mixed").is_none());
}

/// The canary on the real agy and GitHub (module docs).
async fn live_canary() {
    let mut log = TestLog::new("canary-live");
    let need = |name: &str| {
        std::env::var(name).unwrap_or_else(|_| panic!("AH_ANTIGRAVITY_LIVE=1 needs {name}"))
    };
    let repo = need("AH_ANTIGRAVITY_LIVE_REPO");
    let land_to = need("AH_ANTIGRAVITY_LIVE_LAND_TO");
    let checkout = PathBuf::from(need("AH_ANTIGRAVITY_LIVE_CHECKOUT"));
    let project =
        std::env::var("AH_ANTIGRAVITY_LIVE_PROJECT").unwrap_or_else(|_| "ah-cloud-canary".into());
    let state = tempfile::tempdir().unwrap();
    let svc = AntigravityService::new(AgyConfig {
        program: PathBuf::from("agy"),
        env: Vec::new(),
        agy_home: PathBuf::from(std::env::var("HOME").unwrap()),
        state_dir: state.path().to_path_buf(),
        git_base: GITHUB_BASE.into(),
        timeouts: Timeouts::default(),
    });
    let r = rendered(&declaration(&project, &[repo.as_str()], "true"));
    let store = BindingStore::at(state.path().join(binding::BINDINGS_FILE));
    let applied = binding::apply(
        &svc,
        &store,
        &Account("default".into()),
        &r,
        false,
        false,
        1,
    )
    .await;
    log.line(format!("apply: {applied:?}"));
    let bound = store
        .get(ServiceId::Antigravity, "default", "reprobuild")
        .unwrap()
        .expect("applied");
    let key = format!("live-{}", std::process::id());
    let task = TaskSpec {
        prompt: "Add a file CANARY.md that says which VM you ran on (`uname -a`).".into(),
        repos: vec![repo.clone()],
        batch_id: key.clone(),
        task_key: key,
    };
    let s = svc.launch(&Account("default".into()), &bound, &task).await.unwrap();
    log.line(format!("launched {}", s.session_id));
    let states = follow_to_finished(&svc, &s, 60, Duration::from_secs(60), &mut log).await;
    assert_eq!(states.last(), Some(&CloudState::Finished), "{states:?}");
    let TaskResult::Branch { branch, .. } = svc.result(&s).await.unwrap() else {
        panic!("no branch")
    };
    let request = LandRequest {
        session_id: s.session_id.clone(),
        checkout,
        remote: "origin".into(),
        to: Some(land_to),
        source: LandSource::Branch(Some(branch.clone())),
        session_repo: Some(format!("{GITHUB_BASE}{repo}.git")),
        session_branches: vec![branch],
        host: "live".into(),
        echo_push_output: true,
    };
    let report = land(&request, &mut Steps::default()).await.unwrap();
    log.line(format!("{report:#?}"));
    assert_eq!(report.status, LandStatus::Landed, "{report:#?}");
}

/// `ah cloud --service antigravity <args…> --json`, parsed.
fn agy_cli(log: &mut TestLog, world: &World, ws: &Path, args: &[&str]) -> (i32, Value) {
    let mut full = vec!["--json", "cloud", "--service", "antigravity"];
    full.extend_from_slice(args);
    let run = ah(log, world, ws, &full);
    let value = serde_json::from_str(run.stdout.trim())
        .unwrap_or_else(|e| panic!("ah {full:?} printed no JSON ({e}): {:?}", run.stdout));
    (run.status, value)
}

/// The tip of `branch` in the bare remote `slug`.
fn remote_tip(world: &World, slug: &str, branch: &str) -> String {
    let out = Command::new("git")
        .args(["rev-parse", &format!("refs/heads/{branch}")])
        .current_dir(world.root().join("remotes").join(format!("{slug}.git")))
        .reliable_output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[test]
fn antigravity_launch_status_land_through_the_cli() {
    let mut log = TestLog::new("cli");
    let world = World::new();
    let text = declaration("canary", &[CANARY], "repro hooks ensure --vcs");
    let ws = workspace(&world, &text);
    let (status, applied) = agy_cli(&mut log, &world, &ws, &["env", "apply", "reprobuild"]);
    assert_eq!(status, 0, "{applied}");

    // Launch in the applied environment's remote project.
    let (status, launched) = agy_cli(
        &mut log,
        &world,
        &ws,
        &[
            "launch",
            "--account",
            "default",
            "--environment",
            "reprobuild",
            "--repo",
            CANARY,
            "--prompt",
            "Make the canary's README say hello.",
            "--batch",
            "batch-cli",
            "--task-key",
            "cli-readme",
        ],
    );
    assert_eq!(status, 0, "launch: {launched}");
    assert_eq!(launched["service"], "antigravity", "{launched}");
    assert_eq!(launched["project"], "canary", "{launched}");
    assert_eq!(
        launched["branch"], "ah/antigravity/cli-readme",
        "{launched}"
    );
    let id = launched["session_id"].as_str().unwrap().to_owned();
    assert!(!id.is_empty(), "{launched}");
    let conversations = &world.mock_state()["conversations"];
    assert!(
        conversations.get(&id).is_some(),
        "the mock agy started conversation {id}: {conversations}"
    );

    // Landing a running conversation is refused and pushes nothing.
    let url = format!("{}{CANARY}.git", world.git_base());
    let checkout = world.root().join("checkout");
    git(
        world.root(),
        &["clone", "-q", &url, checkout.to_str().unwrap()],
    );
    let checkout = checkout.to_str().unwrap().to_owned();
    let before = remote_tip(&world, CANARY, "agents");
    let (status, refused) = agy_cli(
        &mut log,
        &world,
        &ws,
        &["land", &id, "--checkout", &checkout, "--to", "agents"],
    );
    assert_eq!(status, 10, "{refused}");
    assert_eq!(refused["refusal"], "session_not_stopped", "{refused}");
    assert_eq!(remote_tip(&world, CANARY, "agents"), before);

    // Follow with `status` until finished.
    let mut states = Vec::new();
    for _ in 0..6 {
        let (status, read) = agy_cli(&mut log, &world, &ws, &["status", &id]);
        assert_eq!(status, 0, "status: {read}");
        assert_eq!(read["service"], "antigravity", "{read}");
        let state = read["state"].as_str().unwrap().to_owned();
        states.push(state.clone());
        if state == "finished" {
            assert_eq!(read["branch"], "ah/antigravity/cli-readme", "{read}");
            break;
        }
    }
    assert_eq!(
        states.last().map(String::as_str),
        Some("finished"),
        "{states:?}"
    );

    // The registry holds it under antigravity.
    let (status, listed) = agy_cli(&mut log, &world, &ws, &["list", "--registry"]);
    assert_eq!(status, 0, "{listed}");
    let record = listed["records"]
        .as_array()
        .and_then(|r| r.iter().find(|r| r["session_id"] == id.as_str()))
        .unwrap_or_else(|| panic!("the conversation is in the registry: {listed}"));
    assert_eq!(record["service"], "antigravity", "{record}");
    assert_eq!(record["state"], "finished", "{record}");
    assert_eq!(record["batch_id"], "batch-cli", "{record}");
    assert_eq!(record["task_key"], "cli-readme", "{record}");

    // Land the pushed branch on `agents` through the shared lander.
    let (status, landed) = agy_cli(
        &mut log,
        &world,
        &ws,
        &["land", &id, "--checkout", &checkout, "--to", "agents"],
    );
    assert_eq!(status, 0, "land: {landed}");
    assert_eq!(landed["status"], "landed", "{landed}");
    assert_ne!(remote_tip(&world, CANARY, "agents"), before);
    let landed_dir = world.root().join("landed");
    git(
        world.root(),
        &[
            "clone",
            "-q",
            "-b",
            "agents",
            &url,
            landed_dir.to_str().unwrap(),
        ],
    );
    let task_file = std::fs::read_to_string(landed_dir.join("ANTIGRAVITY_TASK.md")).unwrap();
    assert!(
        task_file.contains(&format!("conversation: {id}")),
        "{task_file}"
    );
}

#[test]
fn antigravity_cli_refuses_what_it_has_no_route_for() {
    let mut log = TestLog::new("cli-refusals");
    let world = World::new();
    let ws = workspace(&world, &declaration("canary", &[CANARY], "true"));
    let launch = |environment: Option<&str>| {
        let mut args = vec![
            "launch",
            "--account",
            "default",
            "--repo",
            CANARY,
            "--prompt",
            "p",
            "--batch",
            "b",
            "--task-key",
            "k",
        ];
        if let Some(env) = environment {
            args.extend(["--environment", env]);
        }
        args.into_iter().map(str::to_owned).collect::<Vec<_>>()
    };
    fn refs(v: &[String]) -> Vec<&str> {
        v.iter().map(String::as_str).collect()
    }

    // No environment, and an environment never applied: nothing reaches agy.
    let args = launch(None);
    let (status, answer) = agy_cli(&mut log, &world, &ws, &refs(&args));
    assert_eq!(answer["error"]["code"], "usage", "{answer}");
    assert_eq!(status, 2, "{answer}");
    let args = launch(Some("reprobuild"));
    let (status, answer) = agy_cli(&mut log, &world, &ws, &refs(&args));
    assert_ne!(status, 0, "{answer}");
    assert_eq!(answer["error"]["code"], "not_applied", "{answer}");
    assert!(
        world.events("conversation").is_empty(),
        "no agy conversation started"
    );
    assert!(world.mock_state()["conversations"].as_object().unwrap().is_empty());

    // The commands without an Antigravity route are refused, naming the ones that run.
    for command in [&["log", "c1"][..], &["send", "c1", "hi"], &["watch"]] {
        let (status, answer) = agy_cli(&mut log, &world, &ws, command);
        assert_eq!(status, 18, "{command:?}: {answer}");
        assert_eq!(answer["error"]["code"], "unsupported", "{answer}");
        assert!(
            answer["error"]["message"].as_str().unwrap().contains("no Antigravity route"),
            "{answer}"
        );
    }
    // A conversation id that is not one plain word is refused before agy runs.
    let (status, answer) = agy_cli(&mut log, &world, &ws, &["status", "not/an-id"]);
    assert_eq!(status, 2, "{answer}");
    assert_eq!(answer["error"]["code"], "invalid_session_id", "{answer}");
}
