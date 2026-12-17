// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Antigravity test world (CENV-M8), shared by
//! `crates/ah-cloud-sessions/tests/antigravity.rs` and
//! `crates/ah-cli/tests/cloud_antigravity.rs` (through `#[path]`): the mock
//! agy (`mock_agy.py` beside this file) with its shared "cloud" state, a
//! home, Agent Harbor's state directory and local bare remotes.

#![allow(dead_code)] // Each including test binary uses a subset.
#![allow(clippy::disallowed_methods)] // Test setup runs git through `Command::status`.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use ah_cloud_sessions::antigravity::{AgyConfig, AntigravityService, Timeouts};
use ah_cloud_sessions::cloud_service::{Binding, TaskSpec};
use ah_cloud_sessions::{
    BindingStore, Declaration, RenderedEnvironment, ServiceId, binding, render, resolve_access,
};
use serde_json::{Value, json};

/// The mock agy.
pub fn mock_agy() -> PathBuf {
    sessions_crate().join("tests/support/mock_agy.py")
}

/// The canary repository the tasks push to (an owner the mock's GitHub App
/// is installed on).
pub const CANARY: &str = "agent-harbor/ah-cloud-canary";

/// One test's world: the mock's state, a home, the state directory and the
/// remotes. Its directory is printed when the test fails (the transcripts of
/// every agy run are under `state/antigravity/transcripts/`).
pub struct World {
    dir: tempfile::TempDir,
    keep: bool,
}

impl Drop for World {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let transcripts = self.state_dir().join("antigravity").join("transcripts");
            let size: u64 = std::fs::read_dir(&transcripts)
                .map(|d| {
                    d.filter_map(Result::ok)
                        .filter_map(|e| e.metadata().ok())
                        .map(|m| m.len())
                        .sum()
                })
                .unwrap_or(0);
            eprintln!(
                "antigravity test logs: {} ({size} bytes of agy transcripts); mock state {}",
                transcripts.display(),
                self.mock_state_path().display()
            );
            self.keep = true;
        }
        if self.keep {
            let path = std::mem::replace(&mut self.dir, tempfile::tempdir().unwrap()).keep();
            eprintln!("kept {}", path.display());
        }
    }
}

pub fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
    assert!(status.success(), "git {args:?} in {}", dir.display());
}

impl World {
    pub fn new() -> Self {
        let world = Self {
            dir: tempfile::tempdir().unwrap(),
            keep: false,
        };
        std::fs::create_dir_all(world.home()).unwrap();
        world.remote(CANARY);
        world.write_mock_state(json!({
            "signed_in": true,
            "github_connected": true,
            "installed_owners": ["agent-harbor"],
            "available_repos": [CANARY, "agent-harbor/other", "metacraft-labs/reprobuild"],
            "current_project": "CLI Project (mock)",
            "projects": {"CLI Project (mock)": {"repos": [], "setup_script": ""}},
            "conversations": {},
            "git_base": world.git_base(),
            "work_polls": 2,
            "submit_delay": 0,
            "show_conversation_id": true,
            "env_time_exhausted": false,
            "events": [],
        }));
        world
    }

    pub fn root(&self) -> &Path {
        self.dir.path()
    }

    pub fn home(&self) -> PathBuf {
        self.root().join("home")
    }

    pub fn state_dir(&self) -> PathBuf {
        self.root().join("state")
    }

    pub fn mock_state_path(&self) -> PathBuf {
        self.root().join("agy-cloud.json")
    }

    pub fn git_base(&self) -> String {
        format!("file://{}/remotes/", self.root().display())
    }

    /// A bare repository `owner/name` with one commit on `agents`.
    pub fn remote(&self, slug: &str) -> PathBuf {
        let bare = self.root().join("remotes").join(format!("{slug}.git"));
        std::fs::create_dir_all(&bare).unwrap();
        git(&bare, &["init", "-q", "--bare", "-b", "agents"]);
        let work = self.root().join("seed").join(slug);
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "agents"]);
        std::fs::write(work.join("README.md"), "canary\n").unwrap();
        git(&work, &["add", "README.md"]);
        git(
            &work,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.invalid",
                "commit",
                "-q",
                "-m",
                "seed",
            ],
        );
        git(&work, &["push", "-q", bare.to_str().unwrap(), "agents"]);
        bare
    }

    pub fn write_mock_state(&self, state: Value) {
        std::fs::write(
            self.mock_state_path(),
            serde_json::to_string_pretty(&state).unwrap(),
        )
        .unwrap();
    }

    pub fn mock_state(&self) -> Value {
        serde_json::from_str(&std::fs::read_to_string(self.mock_state_path()).unwrap()).unwrap()
    }

    pub fn set(&self, key: &str, value: Value) {
        let mut state = self.mock_state();
        state[key] = value;
        self.write_mock_state(state);
    }

    pub fn events(&self, kind: &str) -> Vec<Value> {
        self.mock_state()["events"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|e| e[1] == kind)
            .cloned()
            .collect()
    }

    pub fn config(&self) -> AgyConfig {
        AgyConfig {
            program: mock_agy(),
            env: vec![
                ("HOME".into(), self.home().display().to_string()),
                (
                    "AGY_MOCK_STATE".into(),
                    self.mock_state_path().display().to_string(),
                ),
            ],
            agy_home: self.home(),
            state_dir: self.state_dir(),
            git_base: self.git_base(),
            timeouts: Timeouts {
                start: Duration::from_secs(20),
                step: Duration::from_secs(10),
                launch: Duration::from_secs(20),
                follow: Duration::from_secs(10),
                quiet: Duration::from_millis(300),
                lock: Duration::from_secs(120),
            },
        }
    }

    pub fn service(&self) -> AntigravityService {
        AntigravityService::new(self.config())
    }

    pub fn store(&self) -> BindingStore {
        BindingStore::at(self.state_dir().join(binding::BINDINGS_FILE))
    }
}

pub fn declaration(project: &str, repos: &[&str], on_start: &str) -> String {
    let text = std::fs::read_to_string(fixtures().join("cloud-environments.toml")).unwrap();
    let repos = repos.iter().map(|r| format!("{r:?}")).collect::<Vec<_>>().join(", ");
    text.replace(
        r#"repos = ["metacraft-labs/reprobuild", "metacraft-labs/reprobuild-pm"]"#,
        &format!("repos = [{repos}]"),
    )
    .replace(
        r#"antigravity = { project = "reprobuild" }"#,
        &format!("antigravity = {{ project = {project:?} }}"),
    )
    .replace(
        r#"on-start = ["repro hooks ensure --vcs"]"#,
        &format!("on-start = [{on_start:?}]"),
    )
}

pub fn rendered(text: &str) -> RenderedEnvironment {
    let decl = Declaration::parse(text).unwrap();
    let env = decl.environment("reprobuild").unwrap();
    let access = resolve_access(
        env,
        decl.family_of(env),
        ServiceId::Antigravity,
        &fixtures(),
    )
    .unwrap();
    render(ServiceId::Antigravity, env, &access).unwrap()
}

pub fn setup_script(r: &RenderedEnvironment) -> &str {
    &r.artifacts["settings/env-setup.sh"].content
}

/// `crates/ah-cloud-sessions/tests/fixtures`.
pub fn fixtures() -> PathBuf {
    sessions_crate().join("tests/fixtures")
}

fn sessions_crate() -> PathBuf {
    // This file is `<crate>/tests/support/world.rs`; `file!()` is relative to
    // the workspace root, which is two levels above every crate.
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").join(file!());
    here.parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .unwrap_or_default()
}

pub fn task(key: &str) -> TaskSpec {
    TaskSpec {
        prompt: "Make the canary's README say hello.".into(),
        repos: vec![CANARY.into()],
        batch_id: "batch-1".into(),
        task_key: key.into(),
        revision: None,
    }
}

pub fn bound(project: &str) -> Binding {
    Binding {
        service: ServiceId::Antigravity,
        account: "default".into(),
        environment: "reprobuild".into(),
        environment_id: project.into(),
        digest: "sha256:x".into(),
        applied_at_ms: 1,
        allow_unfit: false,
    }
}
