// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Loop-mode E2E harness: drive an `ah` loop through the real binary with a
//! scripted third-party agent standing in for the LLM, across every supported
//! agent CLI.
//!
//! Only the agent is scripted. Provider discovery, the loop body in ah-lib,
//! prompt rendering from ah-lib templates, file writes, the refinement ledger
//! and the phase gates all run unmodified in a child `ah` process.

pub mod scenario;

use anyhow::{Context, Result};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// The agent CLIs `ah ask --only-agents` knows how to invoke.
///
/// This is the list in `parallel_query::agent_cli_invocation`. A loop must
/// behave identically whichever of these answers, so every loop mode runs
/// against all of them — a scenario that only ever ran under `claude` would
/// not catch an argv contract that differs per agent.
pub const SUPPORTED_AGENTS: &[&str] = &["claude", "codex", "copilot", "gemini", "amp"];

/// The unreachable LLM endpoint the harness pins agents at.
///
/// The harness holds no credential for any agent, and must not: in the
/// production path a deployment stands up an LLM proxy and every agent it
/// drives is pointed at it through the agent's own base-URL variable, so the
/// credential is the deployment's. Configuring one here is what makes the
/// daemon's provider discovery offer a scripted agent at all — and the address
/// is never dialled, because the scripted agent answers from its scenario file
/// instead of reaching a model.
const MOCK_LLM_ENDPOINT: &str = "http://127.0.0.1:1/v1";

/// A task an `ah exec` workflow run opened on the private daemon.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowTask {
    pub id: String,
    /// The task row's status, as the REST list reports it.
    pub status: String,
    /// The `ah exec <workflow> <args...>` line the run recorded.
    pub prompt: String,
}

/// A prepared loop-mode test: workspace, scripted agent on PATH, scenario,
/// and a private daemon.
pub struct LoopModeTest {
    workspace: PathBuf,
    bin_dir: PathBuf,
    state_dir: PathBuf,
    ah_home: PathBuf,
    scenario_path: PathBuf,
    trace_path: PathBuf,
    agent: String,
    ah: PathBuf,
    _root: tempfile::TempDir,
}

/// The repository root, three levels up from this crate.
pub fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .and_then(|p| p.parent())
        .map(Path::to_path_buf)
        .expect("crate is three levels below the workspace root")
}

/// The `ah` binary under test, or `None` when it has not been built.
pub fn ah_binary() -> Option<PathBuf> {
    let root = workspace_root();
    for candidate in [
        "target/debug/ah",
        "target/debug/ah.exe",
        "target/release/ah",
    ] {
        let path = root.join(candidate);
        if path.exists() {
            return Some(path);
        }
    }
    which::which("ah").ok()
}

/// The compiled `scripted-agent`, built alongside this test crate.
///
/// `CARGO_BIN_EXE_*` is only defined for integration-test targets, so the
/// binary is located by path instead — which also lets the harness be used
/// from a library context.
pub fn scripted_agent_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("AH_SCRIPTED_AGENT_BIN") {
        let path = PathBuf::from(explicit);
        if path.exists() {
            return Some(path);
        }
    }
    let name = format!("scripted-agent{}", std::env::consts::EXE_SUFFIX);
    let root = workspace_root();
    for profile in ["debug", "release"] {
        let path = root.join("target").join(profile).join(&name);
        if path.exists() {
            return Some(path);
        }
    }
    None
}

pub fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("scenarios")
}

/// Kill a process and every process it started.
///
/// A campaign spawns a supervising agent and a REST server of its own, and both
/// outlive a plain kill of the process that launched them.
fn kill_process_tree(pid: u32) {
    #[cfg(windows)]
    let _ = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
    #[cfg(not(windows))]
    {
        // The daemon and the campaign processes are detached into their own
        // process group, so the group id is the child's pid.
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        let _ = std::process::Command::new("pkill")
            .args(["-TERM", "-P", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}

impl LoopModeTest {
    /// Prepare a workspace with `agent` scripted from `scenario`.
    pub fn new(agent: &str, scenario_file: &str) -> Result<Self> {
        let ah = ah_binary().context("the `ah` binary has not been built")?;
        let shim = scripted_agent_binary().context("scripted-agent has not been built")?;

        let root = tempfile::tempdir().context("create test root")?;
        let workspace = root.path().join("workspace");
        let bin_dir = root.path().join("bin");
        let state_dir = root.path().join("state");
        let ah_home = root.path().join("ah-home");
        std::fs::create_dir_all(&workspace)?;
        std::fs::create_dir_all(&bin_dir)?;
        std::fs::create_dir_all(&state_dir)?;
        std::fs::create_dir_all(&ah_home)?;

        // Install the scripted agent under the name `ah` will invoke. Copying
        // the real executable (rather than writing a script) is what makes the
        // shim resolvable on Windows as well as Unix.
        let exe_suffix = std::env::consts::EXE_SUFFIX;
        std::fs::copy(&shim, bin_dir.join(format!("{agent}{exe_suffix}")))
            .with_context(|| format!("install scripted {agent}"))?;

        let scenario_path = scenarios_dir().join(scenario_file);
        anyhow::ensure!(
            scenario_path.exists(),
            "scenario {} does not exist",
            scenario_path.display()
        );
        // Parse it here so a malformed scenario fails the test that owns it
        // rather than the child process.
        scenario::Scenario::load(&scenario_path)?;

        let trace_path = root.path().join("prompts.log");

        Ok(Self {
            workspace,
            bin_dir,
            state_dir,
            ah_home,
            scenario_path,
            trace_path,
            agent: agent.to_string(),
            ah,
            _root: root,
        })
    }

    pub fn workspace(&self) -> &Path {
        &self.workspace
    }

    /// Every prompt the loop sent, for diagnosing a failure.
    pub fn prompt_trace(&self) -> String {
        std::fs::read_to_string(&self.trace_path).unwrap_or_default()
    }

    /// The environment a child `ah` runs with.
    fn env(&self) -> HashMap<String, String> {
        // The PATH separator is `;` on Windows and `:` elsewhere. Hardcoding
        // the Unix one makes the whole variable a single bogus entry, and the
        // scripted agent is silently never found.
        let separator = if cfg!(windows) { ';' } else { ':' };
        let inherited = std::env::var("PATH").unwrap_or_default();
        let path = format!("{}{separator}{inherited}", self.bin_dir.display());

        let mut env = HashMap::new();
        env.insert("PATH".to_string(), path);
        env.insert(
            "AH_SCENARIO_FILE".to_string(),
            self.scenario_path.display().to_string(),
        );
        env.insert(
            "AH_SCENARIO_STATE".to_string(),
            self.state_dir.display().to_string(),
        );
        env.insert(
            "AH_SCENARIO_TRACE".to_string(),
            self.trace_path.display().to_string(),
        );
        // Pin every agent at a mock LLM endpoint. This is the ONLY credential
        // configuration the harness performs, and it is not per-agent: the
        // daemon maps the endpoint onto each CLI's own base-URL variable, the
        // same way it does for a spawned session. A harness that instead
        // exported each agent's API key would be testing a credential path
        // production does not use — and would need a real secret per agent to
        // do it.
        env.insert(
            "AH_DEFAULT_LLM_PROVIDER_URL".to_string(),
            MOCK_LLM_ENDPOINT.to_string(),
        );
        env.insert("AH_DISABLE_KEYCHAIN_FALLBACK".to_string(), "1".to_string());

        // A private daemon per test. The loops ask through
        // `POST /api/v1/ask`, so a daemon is required — and it must be THIS
        // test's, because it inherits the PATH carrying the scripted agent.
        // Sharing the host daemon would answer every test from whatever agents
        // the developer happens to have installed. `AH_HOME` moves the PID
        // file, the control socket and the rest of the daemon's state together;
        // overriding only the PID file would leave every test contending for
        // one socket.
        env.insert("AH_HOME".to_string(), self.ah_home.display().to_string());
        env
    }

    /// Run `ah <args>` in the workspace and return `(stdout, stderr, ok)`.
    pub fn run_ah(&self, args: &[&str]) -> (String, String, bool) {
        let mut command = std::process::Command::new(&self.ah);
        command.args(args).current_dir(&self.workspace);
        for (key, value) in self.env() {
            command.env(key, value);
        }
        let output = command.output().expect("spawn ah");
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
            output.status.success(),
        )
    }

    /// Run `ah <args>` and stop it — and everything it started — as soon as
    /// `stop_after` appears on stdout, or after `seconds`, whichever is first.
    ///
    /// Some modes hand off to a phase this harness does not script: `ah spec
    /// new --deep` chains into a refinement campaign, which launches a
    /// supervising agent under a relaunch watchdog and a campaign REST server
    /// beside it. The generation half is still worth asserting, so the run is
    /// stopped at the hand-off and whatever it produced first is returned.
    ///
    /// Stopping at the marker rather than only at the deadline matters: a
    /// campaign left running for the rest of the bound competes with the
    /// concurrently-running test for the host's daemon-spawn capacity, and it is
    /// the OTHER test whose cold daemon then dies during initialisation.
    ///
    /// The stop is a TREE kill, not a process kill. Killing only the direct
    /// child leaves the campaign's own processes running against a temp
    /// directory that is about to vanish, still holding the `ah` binary.
    pub fn run_ah_bounded(&self, args: &[&str], seconds: u64, stop_after: Option<&str>) -> String {
        use std::io::{BufRead, BufReader};
        use std::sync::{Arc, Mutex};

        let mut command = std::process::Command::new(&self.ah);
        command
            .args(args)
            .current_dir(&self.workspace)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());
        for (key, value) in self.env() {
            command.env(key, value);
        }
        let mut child = command.spawn().expect("spawn ah");

        // Drain stdout on its own thread. A child whose pipe fills stops making
        // progress, which would turn "bounded" into "deadlocked".
        let collected = Arc::new(Mutex::new(String::new()));
        let seen_marker = Arc::new(Mutex::new(false));
        let reader_handle = child.stdout.take().map(|out| {
            let collected = Arc::clone(&collected);
            let seen_marker = Arc::clone(&seen_marker);
            let marker = stop_after.map(str::to_string);
            std::thread::spawn(move || {
                for line in BufReader::new(out).lines().map_while(Result::ok) {
                    if let Some(marker) = &marker {
                        if line.contains(marker.as_str()) {
                            *seen_marker.lock().expect("marker lock") = true;
                        }
                    }
                    let mut buffer = collected.lock().expect("stdout lock");
                    buffer.push_str(&line);
                    buffer.push('\n');
                }
            })
        });

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(seconds);
        loop {
            let stop_now =
                *seen_marker.lock().expect("marker lock") || std::time::Instant::now() >= deadline;
            match child.try_wait() {
                Ok(Some(_)) => break,
                Ok(None) if stop_now => {
                    kill_process_tree(child.id());
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(100)),
                Err(_) => break,
            }
        }

        if let Some(handle) = reader_handle {
            let _ = handle.join();
        }
        let stdout = collected.lock().expect("stdout lock").clone();
        stdout
    }

    /// Run `ah <args>` and fail with the prompt trace when it does not succeed.
    pub fn run_ah_ok(&self, args: &[&str]) -> String {
        let (stdout, stderr, ok) = self.run_ah(args);
        assert!(
            ok,
            "`ah {}` failed under agent `{}`\n--- stderr ---\n{stderr}\n--- prompts seen ---\n{}",
            args.join(" "),
            self.agent,
            self.prompt_trace(),
        );
        stdout
    }

    pub fn read(&self, relative: &str) -> String {
        let path = self.workspace.join(relative);
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
    }

    pub fn exists(&self, relative: &str) -> bool {
        self.workspace.join(relative).exists()
    }

    /// The REST base URL the private daemon advertises in its PID file.
    ///
    /// `0.0.0.0` is a bind address, not a destination, so it is dialled as
    /// loopback — the daemon is this test's own and lives on this machine.
    fn daemon_rest_base_url(&self) -> Option<String> {
        let raw = std::fs::read_to_string(self.ah_home.join("server.pid")).ok()?;
        let pid: serde_json::Value = serde_json::from_str(&raw).ok()?;
        let rest = pid.get("rest")?;
        let host = match rest.get("host")?.as_str()? {
            "0.0.0.0" | "" => "127.0.0.1",
            host => host,
        };
        let port = rest.get("port")?.as_u64().filter(|port| *port != 0)?;
        Some(format!("http://{host}:{port}"))
    }

    fn rest_url(&self, path: &str) -> String {
        let base = self
            .daemon_rest_base_url()
            .expect("the private daemon advertises a REST endpoint in its PID file");
        format!("{base}/api/v1{path}")
    }

    /// The tasks this test's runs opened through `ah exec`.
    ///
    /// Identified by the prompt `ah exec` records them under, so a task some
    /// other part of the run created is not mistaken for one.
    pub fn workflow_tasks(&self) -> Vec<WorkflowTask> {
        let body: serde_json::Value = ureq::get(&self.rest_url("/tasks"))
            .call()
            .expect("list the daemon's tasks")
            .into_json()
            .expect("task list is JSON");

        body["tasks"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|task| {
                let prompt = task["prompt"].as_str()?;
                if !prompt.starts_with("ah exec ") {
                    return None;
                }
                Some(WorkflowTask {
                    id: task["id"].as_str()?.to_string(),
                    status: task["status"].as_str()?.to_string(),
                    prompt: prompt.to_string(),
                })
            })
            .collect()
    }

    /// Whether the daemon still honours a task-scoped SDK token for `task_id`.
    ///
    /// Mints one the way `ah exec` does — over `POST /tasks/{id}/sdk-token` with
    /// normal REST auth — and puts it to the cheapest SDK route there is. The
    /// answer is decided in the SDK middleware, before any handler runs: a token
    /// whose task has reached a terminal status is refused with 403. Minting
    /// afresh rather than reusing the run's own token is deliberate — the point
    /// is that the *task* is what revokes, so a brand-new credential must be
    /// just as dead as the one the run held.
    pub fn sdk_token_is_honoured(&self, task_id: &str) -> bool {
        let minted: serde_json::Value =
            ureq::post(&self.rest_url(&format!("/tasks/{task_id}/sdk-token")))
                .send_json(serde_json::json!({}))
                .expect("mint a task-scoped SDK token")
                .into_json()
                .expect("mint response is JSON");
        let token = minted["token"].as_str().expect("a minted token");

        match ureq::get(&self.rest_url("/sdk"))
            .set("Authorization", &format!("AhSdkToken {token}"))
            .call()
        {
            Ok(_) => true,
            Err(ureq::Error::Status(403, _)) => false,
            Err(err) => panic!("unexpected reply to an SDK-token probe: {err}"),
        }
    }

    /// The PID of the private daemon this test started, if it started one.
    fn daemon_pid(&self) -> Option<u32> {
        let raw = std::fs::read_to_string(self.ah_home.join("server.pid")).ok()?;
        serde_json::from_str::<serde_json::Value>(&raw)
            .ok()?
            .get("pid")?
            .as_u64()
            .map(|pid| pid as u32)
    }
}

impl Drop for LoopModeTest {
    /// Stop the private daemon.
    ///
    /// It was started detached, so dropping the temp root would otherwise
    /// leave one daemon per test running against a directory that no longer
    /// exists — across the full matrix, dozens of them.
    fn drop(&mut self) {
        let Some(pid) = self.daemon_pid() else {
            return;
        };
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        #[cfg(not(windows))]
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
}
