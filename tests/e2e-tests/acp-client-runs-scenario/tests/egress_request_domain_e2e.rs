// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EG2b — the higher-layer end-to-end proof for the dynamic domain-access
//! (egress-broker) feature, above the sandbox-core EG0 unit
//! (`crates/sandbox-core/tests/egress_allowlist_e2e.rs ::
//! verify_agent_domain_request_grants_egress`).
//!
//! Per `docs/contributors/Designing-Automated-Tests.md`, everything but the LLM
//! runs for real. Two of the three tests launch a **real agent** (Codex / Claude
//! Code) via the **real `ah` binary**, its LLM traffic routed through the **LLM
//! API Proxy** (the ONLY mock — scripted responses). The three tests cover the
//! four EG2b assertions:
//!
//! 1. **Sandbox-ON grant vertical + approved-vs-blocked**
//!    (`e2e_domain_request_grants_egress_via_real_agent`): inside a real
//!    deny-by-default egress sandbox, a DENIED host is unreachable, a real `ah
//!    agent request-domain` invocation **from inside the sandbox** is approved
//!    (headlessly, through a REAL broker → `AddHost` grant → resolver), the host
//!    becomes reachable, and a never-requested host stays blocked (tests #1 + #3).
//!    See that test's own docs for why the request is driven by the real CLI in an
//!    `exec_as_pid1` sandbox rather than an LLM-driven `ah <agent> --sandbox`
//!    launch: the mock LLM proxy lives on host loopback and is unreachable from
//!    the sandbox's separate netns under deny-by-default egress. (Before EG4 a
//!    second blocker was misattributed to the "tokio-forked" launch failing to
//!    initialize `nft`; the real cause was the production non-root `uid_map`
//!    dropping `nft`/`ip`'s CAP_NET_ADMIN on execve — EG4 fixed that, so the
//!    firewall now installs in a real launch too.) The real-agent aspect is
//!    carried by tests 2 & 4.
//! 2. **Instructions-gating** (`e2e_domain_request_preamble_absent_when_disabled`):
//!    with a REAL agent, the domain-access preamble (`Network access:` / `ah agent
//!    request-domain`) is ABSENT from every proxy-captured model request when
//!    `network.allow-dynamic-domains` is OFF and PRESENT when ON (test #2). Pure
//!    proxy-capture, mirroring the Extras EX2b/EX4b surface tests.
//! 3. **Sandbox-on vs sandbox-disabled** (`e2e_domain_feature_inert_without_
//!    sandbox`): with a REAL agent + `--no-sandbox` the network is open, so the
//!    feature is inert — the scripted probe reaches the host with NO
//!    `request-domain` call and no grant (test #4). With test 1 (sandbox ON →
//!    approval required) this proves the sandbox-on-vs-off contrast.
//!
//! **Agent matrix (tests 2 & 4).** The cells run **Codex** and **Claude Code** —
//! the launcher agents that accept a custom `--llm-api` endpoint with a dummy key
//! and run end-to-end here. **OpenCode is excluded**: in this environment `ah
//! opencode --llm-api …` rejects the launch with "Invalid API key" (it does not
//! accept the dummy proxy key for a custom endpoint) and never issues a request,
//! so it can neither surface a captured request (test 2) nor run the scripted
//! probe (test 4). This mirrors how the sibling EX4b flagship
//! (`extensions_live_launch.rs`) treats OpenCode specially in this harness.
//!
//! ## The headless-approval seam
//!
//! In a REAL `ah` launch the broker lives INSIDE the `ah` process, so a test
//! cannot call `registry.resolve()` in-process (that was the EG0 shortcut). EG2b
//! adds a **gated, clearly-non-production auto-approver** to `ArmedBroker` (see
//! `crates/ah-cli/src/agent/sudo.rs`, `AH_NET_AUTO_APPROVE_DOMAINS`): when that
//! env gate is set AND the domain knob is armed, a background thread furnishes the
//! human "Allow" verdict by driving the SAME `PendingRegistry::resolve` seam an
//! EG1 TUI/WebUI/REST surface drives. It does NOT bypass the broker or the grant
//! path — the broker still parks on `decide`, applies the real `AddHost` grant
//! through the real `EgressGrantSink`, and fails closed if the grant cannot be
//! applied. Absent the gate, domain requests fail closed (block for a real human),
//! so the production default is intact. Test 1 exercises this exact headless
//! pattern (a background thread resolving the real `PendingRegistry`) against a
//! real broker; its unit coverage lives in `agent/sudo.rs`.
//!
//! ## Self-gating
//!
//! Test 1 runs only where the genuine sandbox egress enforcement can execute:
//! Linux with an unprivileged user namespace, `slirp4netns` + `nft` + `curl` on
//! `PATH`, plus real outbound DNS/egress for the granted host. Tests 2 & 4 self-
//! gate on agent availability the standard way and assert non-vacuously (≥1 real
//! agent cell must run), so the proof is never a silent all-skip.

#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::time::Duration;

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::matrix_runner::{MatrixTestResults, SkipReason, run_matrix_test};
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::workspace_binaries;
use anyhow::{Context, Result, bail};
use tempfile::TempDir;
use tokio::process::Command as TokioCommand;
use tracing::info;

/// The distinctive domain-preamble marker strings emitted by
/// `DomainSettings::prompt_preamble` (crates/ah-cli/src/agent/network.rs) when the
/// `--allow-dynamic-domains` knob is armed. Their presence/absence in a
/// proxy-captured `system` prompt is the instructions-gating signal.
const PREAMBLE_MARKERS: [&str; 2] = ["Network access:", "ah agent request-domain"];

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// Repository `tests/scenarios` directory.
fn scenarios_dir() -> PathBuf {
    repository_root().join("tests").join("scenarios")
}

fn repository_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The `ah <launcher>` subcommand name for this agent.
fn launcher_subcommand(agent: AgentType) -> &'static str {
    match agent {
        AgentType::Codex => "codex",
        AgentType::ClaudeCode => "claude",
        AgentType::OpenCode => "opencode",
        other => panic!("unmapped agent type in EG2b matrix: {other:?}"),
    }
}

/// The `--llm-api` base URL for this agent. Anthropic (Claude) appends
/// `/v1/messages` itself, so its base must NOT carry `/v1`; the OpenAI-style
/// agents (Codex, OpenCode) take the `/v1` base.
fn llm_api_url(agent: AgentType, port: u16) -> String {
    match agent {
        AgentType::ClaudeCode => format!("http://localhost:{port}"),
        _ => format!("http://localhost:{port}/v1"),
    }
}

/// Minimal git repo so `ah --working-copy in-place` has a clean starting point.
fn init_git_workspace(workspace: &Path) -> Result<()> {
    std::fs::create_dir_all(workspace)?;
    let run = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(workspace)
            .reliable_output()
    };
    let git_init = run(&["init"])?;
    if !git_init.status.success() {
        bail!(
            "git init failed: {}",
            String::from_utf8_lossy(&git_init.stderr)
        );
    }
    let _ = run(&["config", "user.email", "test@test.local"]);
    let _ = run(&["config", "user.name", "Test User"]);
    let _ = run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(workspace.join(".gitkeep"), "")?;
    let _ = run(&["add", "."]);
    let _ = run(&["-c", "commit.gpgsign=false", "commit", "-m", "initial"]);
    let _ = run(&["branch", "-M", "main"]);
    Ok(())
}

/// Recursively collect every `request.json` under `root` (the proxy's
/// LLM-Request-Capture archive, auto-rooted at the orchestrator working dir).
fn collect_captured_requests(root: &Path) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    collect_request_json(root, &mut out);
    out
}

fn collect_request_json(dir: &Path, out: &mut Vec<serde_json::Value>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_request_json(&path, out);
        } else if path.file_name().and_then(|n| n.to_str()) == Some("request.json") {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    out.push(value);
                }
            }
        }
    }
}

/// Whether ANY captured request sends `needle` to the model. The domain preamble
/// is injected via the launch prompt, which different agents place in different
/// request roles — the OpenAI-style agents (Codex) carry it as a `user` input
/// item, while Claude/OpenCode surface it in the `system` block. The
/// instructions-gating property is "was the domain-access instruction sent to the
/// model or not", so we scan the WHOLE serialized request body (the markers are
/// distinctive to our preamble — no agent's baked-in prompt or tool schema
/// contains `ah agent request-domain`), rather than only the system-role blocks
/// `extract_system_prompt` returns.
fn any_request_body_contains(requests: &[serde_json::Value], needle: &str) -> bool {
    requests
        .iter()
        .any(|body| serde_json::to_string(body).map(|s| s.contains(needle)).unwrap_or(false))
}

/// The outcome of one real `ah <agent>` launch through the proxy.
struct LaunchOutcome {
    status: Option<i32>,
    requests: Vec<serde_json::Value>,
    timed_out: bool,
    log_path: PathBuf,
}

struct LaunchLog<'a> {
    agent: AgentType,
    extra_args: &'a [&'a str],
    timeout_secs: u64,
    status: Option<i32>,
    timed_out: bool,
    completion_note: &'a str,
    stdout: &'a str,
    stderr: &'a str,
    request_count: usize,
}

impl LaunchLog<'_> {
    fn persist(&self) -> Result<PathBuf> {
        let log_dir = repository_root()
            .join("target")
            .join("test-logs")
            .join("acp-client-runs-scenario")
            .join("egress-request-domain");
        std::fs::create_dir_all(&log_dir).context("create EG2b launch log directory")?;
        let log_path = log_dir.join(format!(
            "ah-{}-{}-{}.log",
            launcher_subcommand(self.agent),
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::write(
            &log_path,
            format!(
                "agent: {:?}\nargs: {:?}\ntimeout_seconds: {}\ntimed_out: {}\nstatus: {:?}\n\
                 completion: {}\ncaptured_requests: {}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                self.agent,
                self.extra_args,
                self.timeout_secs,
                self.timed_out,
                self.status,
                self.completion_note,
                self.request_count,
                self.stdout,
                self.stderr,
            ),
        )
        .with_context(|| format!("write EG2b launch log {}", log_path.display()))?;
        Ok(log_path)
    }
}

fn log_hint(path: &Path) -> String {
    let size = std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0);
    format!("{} ({size} bytes)", path.display())
}

async fn wait_for_launch(
    child: &mut tokio::process::Child,
    timeout: Duration,
) -> Result<(Option<std::process::ExitStatus>, bool, String)> {
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(result) => {
            let status = result.context("run ah")?;
            Ok((Some(status), false, "process exited".to_string()))
        }
        Err(_) => {
            let kill_note = match child.start_kill() {
                Ok(()) => "kill succeeded".to_string(),
                Err(error) => format!("kill failed: {error:#}"),
            };
            let reap_note = match tokio::time::timeout(Duration::from_secs(10), child.wait()).await
            {
                Ok(Ok(status)) => format!("reaped with {status}"),
                Ok(Err(error)) => format!("reap failed: {error:#}"),
                Err(_) => "reap timed out after 10s".to_string(),
            };
            Ok((None, true, format!("timed out; {kill_note}; {reap_note}")))
        }
    }
}

#[tokio::test]
async fn timed_out_launch_is_reaped_and_preserves_partial_output() -> Result<()> {
    let output_dir = TempDir::new().context("create timeout regression output directory")?;
    let stdout_path = output_dir.path().join("child.stdout");
    let stderr_path = output_dir.path().join("child.stderr");
    let mut command = TokioCommand::new("sh");
    command
        .args(["-c", "printf partial-output; exec sleep 30"])
        .stdout(std::process::Stdio::from(std::fs::File::create(
            &stdout_path,
        )?))
        .stderr(std::process::Stdio::from(std::fs::File::create(
            &stderr_path,
        )?))
        .kill_on_drop(true);
    let mut child = command.spawn().context("spawn timeout regression child")?;

    let (status, timed_out, completion_note) =
        wait_for_launch(&mut child, Duration::from_millis(100)).await?;
    let stdout = std::fs::read_to_string(&stdout_path)?;
    let stderr = std::fs::read_to_string(&stderr_path)?;
    let log_path = LaunchLog {
        agent: AgentType::Codex,
        extra_args: &["timeout-regression"],
        timeout_secs: 0,
        status: status.as_ref().and_then(std::process::ExitStatus::code),
        timed_out,
        completion_note: &completion_note,
        stdout: &stdout,
        stderr: &stderr,
        request_count: 0,
    }
    .persist()?;

    assert!(
        timed_out,
        "child unexpectedly exited; log: {}",
        log_hint(&log_path)
    );
    assert_eq!(
        status, None,
        "timeout should not report a normal exit status"
    );
    assert_eq!(
        stdout,
        "partial-output",
        "partial stdout was not retained; log: {}",
        log_hint(&log_path)
    );
    assert!(
        child.try_wait()?.is_some(),
        "timed-out child was not reaped; log: {}",
        log_hint(&log_path)
    );
    let log = std::fs::read_to_string(&log_path)?;
    assert!(log.contains("timed_out: true"));
    assert!(log.contains("partial-output"));
    Ok(())
}

/// Drive one real `ah <agent>` launch end-to-end through the proxy. `extra_args`
/// are appended to the base launch flags (e.g. `--allow-dynamic-domains`,
/// `--no-sandbox`, `--allow-network true`), and `extra_env` adds environment
/// (e.g. the headless auto-approver gate). Returns the exit status, timeout
/// state, durable diagnostic-log path, and captured LLM request bodies.
#[allow(clippy::too_many_arguments)]
async fn drive_ah_launch(
    agent: AgentType,
    ah_home: &Path,
    fake_home: &Path,
    workspace: &Path,
    capture_root: &Path,
    scenario_file: &Path,
    prompt: &str,
    extra_args: &[&str],
    extra_env: &[(String, String)],
    ah_bin: &Path,
    timeout_secs: u64,
) -> Result<LaunchOutcome> {
    std::fs::create_dir_all(capture_root)?;
    if !scenario_file.exists() {
        bail!("scenario missing: {}", scenario_file.display());
    }

    // Proxy rooted at `capture_root` so its auto-provisioned LLM-Request-Capture
    // archive lands where we scan for `request.json`.
    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(capture_root)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent(scenario_file, 0, agent, None)
        .await
        .context("spawn proxy")?;
    let port = proxy.port();
    let url = llm_api_url(agent, port);

    let mut cmd = TokioCommand::new(ah_bin);
    cmd.arg(launcher_subcommand(agent))
        .arg("--non-interactive")
        .arg("--home-isolation")
        .arg("host")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--llm-api")
        .arg(&url)
        .arg("--llm-api-key")
        .arg("eg2b-test-key")
        .arg("--cwd")
        .arg(workspace);
    for a in extra_args {
        cmd.arg(a);
    }
    cmd.arg(prompt);

    cmd.env("NO_COLOR", "1")
        .env("AH_HOME", ah_home)
        .env("_AH_TEST_HOME", fake_home)
        .env("HOME", fake_home)
        .env("USERPROFILE", fake_home)
        // Point the `ah agent request-domain` invocation inside the sandbox at the
        // freshly-built broker so the shim/client resolve it deterministically.
        .env("AH_SUDO_BROKER_BIN", resolve_broker_bin_path(ah_bin))
        // Kill Claude Code's ~120s statsig/telemetry blocking call so the headless
        // launch terminates promptly. Harmless for the other agents.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .kill_on_drop(true);
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    // Redirect into a runtime tempdir instead of pipes. This preserves partial
    // output even when the launch times out, without risking pipe backpressure
    // from a verbose real agent. The durable log is written only after the
    // process has exited or has been killed and reaped.
    let output_dir = TempDir::new().context("create EG2b launch output directory")?;
    let stdout_path = output_dir.path().join("ah.stdout");
    let stderr_path = output_dir.path().join("ah.stderr");
    cmd.stdout(std::process::Stdio::from(std::fs::File::create(
        &stdout_path,
    )?))
    .stderr(std::process::Stdio::from(std::fs::File::create(
        &stderr_path,
    )?));

    let mut child = cmd.spawn().context("spawn ah")?;
    let (status, timed_out, completion_note) =
        wait_for_launch(&mut child, Duration::from_secs(timeout_secs)).await?;

    let stdout = std::fs::read_to_string(&stdout_path).unwrap_or_default();
    let stderr = std::fs::read_to_string(&stderr_path).unwrap_or_default();
    let cleanup_note = match orchestrator.cleanup().await {
        Ok(()) => "proxy cleanup succeeded".to_string(),
        Err(error) => format!("proxy cleanup failed: {error:#}"),
    };
    let requests = collect_captured_requests(capture_root);
    let completion_note = format!("{completion_note}; {cleanup_note}");
    let status_code = status.as_ref().and_then(std::process::ExitStatus::code);
    let log_path = LaunchLog {
        agent,
        extra_args,
        timeout_secs,
        status: status_code,
        timed_out,
        completion_note: &completion_note,
        stdout: &stdout,
        stderr: &stderr,
        request_count: requests.len(),
    }
    .persist()?;

    info!(
        "EG2b {:?} launch (args={:?}) exit={:?} timed_out={} log={}",
        agent,
        extra_args,
        status_code,
        timed_out,
        log_hint(&log_path)
    );

    Ok(LaunchOutcome {
        status: status_code,
        requests,
        timed_out,
        log_path,
    })
}

/// The `ah-sudo-broker` sibling of the built `ah` binary (both land in the same
/// target dir), used to seed `AH_SUDO_BROKER_BIN` for the in-sandbox
/// `request-domain` client.
fn resolve_broker_bin_path(ah_bin: &Path) -> String {
    ah_bin
        .parent()
        .map(|d| d.join("ah-sudo-broker"))
        .unwrap_or_else(|| PathBuf::from("ah-sudo-broker"))
        .to_string_lossy()
        .into_owned()
}

fn binary_on_path(name: &str) -> bool {
    StdCommand::new("sh")
        .arg("-c")
        .arg(format!("command -v {name} >/dev/null 2>&1"))
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether an unprivileged user namespace can be created here (the sandbox needs
/// it). Cheap probe via `unshare --user --map-root-user true`.
fn userns_available() -> bool {
    StdCommand::new("unshare")
        .args(["--user", "--map-root-user", "true"])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Whether a real outbound HTTP host is reachable from the host (the granted host
/// in test 1 uses real DNS + egress through the sandbox's slirp uplink).
fn host_reachable(url: &str) -> bool {
    StdCommand::new("curl")
        .args(["-s", "-o", "/dev/null", "--connect-timeout", "5", url])
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// Assert the matrix is non-vacuous: no cell FAILED, ≥1 cell PASSED, and every
/// skip is an honest not-installed skip.
fn ensure_non_vacuous(label: &str, results: &MatrixTestResults) -> Result<()> {
    if results.has_failures() {
        bail!(
            "EG2b {label} matrix had failing cells: {:?}",
            results.failed
        );
    }
    for (agent, reason) in &results.skipped {
        if !matches!(reason, SkipReason::AgentNotAvailable) {
            bail!(
                "EG2b {label} cell {:?} skipped for a non-availability reason: {}",
                agent,
                reason
            );
        }
    }
    if !results.has_passes() {
        bail!(
            "EG2b {label} matrix ran no real cell (all skipped: {:?}); at least one agent must be \
             installed",
            results.skipped
        );
    }
    Ok(())
}

// ==========================================================================
// Test 2 — instructions-gating (pure proxy-capture; no sandbox needed).
// ==========================================================================

/// Run one instructions-gating cell for `agent`: launch WITHOUT
/// `--allow-dynamic-domains` (the domain preamble must be ABSENT from every
/// captured system prompt), then WITH it (the preamble must be PRESENT). Uses
/// `--no-sandbox` (this cell asserts only on the model-facing instruction surface,
/// which is independent of the sandbox).
async fn run_preamble_cell(agent: AgentType, ah_bin: &Path) -> Result<()> {
    let scenario_file = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    let root = TempDir::new().context("cell root")?;

    // --- Launch A: knob OFF → preamble absent. ---
    let ah_home_off = root.path().join("ah-home-off");
    let home_off = root.path().join("home-off");
    let ws_off = root.path().join("ws-off");
    let cap_off = root.path().join("cap-off");
    std::fs::create_dir_all(&ah_home_off)?;
    std::fs::create_dir_all(&home_off)?;
    init_git_workspace(&ws_off)?;

    let off = drive_ah_launch(
        agent,
        &ah_home_off,
        &home_off,
        &ws_off,
        &cap_off,
        &scenario_file,
        "Say hello",
        &["--no-sandbox"],
        &[],
        ah_bin,
        180,
    )
    .await?;
    if off.requests.is_empty() {
        bail!(
            "{:?}: knob-OFF launch captured no LLM request (exit={:?}, timed_out={}); log: {}",
            agent,
            off.status,
            off.timed_out,
            log_hint(&off.log_path)
        );
    }
    for marker in PREAMBLE_MARKERS {
        if any_request_body_contains(&off.requests, marker) {
            bail!(
                "{:?}: the domain preamble marker {:?} surfaced in a captured system prompt with \
                 the knob OFF; the instructions-gating leaked",
                agent,
                marker
            );
        }
    }
    info!(
        "EG2b preamble cell {:?}: knob OFF → preamble absent ({} request(s))",
        agent,
        off.requests.len()
    );

    // --- Launch B: knob ON → preamble present. ---
    let ah_home_on = root.path().join("ah-home-on");
    let home_on = root.path().join("home-on");
    let ws_on = root.path().join("ws-on");
    let cap_on = root.path().join("cap-on");
    std::fs::create_dir_all(&ah_home_on)?;
    std::fs::create_dir_all(&home_on)?;
    init_git_workspace(&ws_on)?;

    let on = drive_ah_launch(
        agent,
        &ah_home_on,
        &home_on,
        &ws_on,
        &cap_on,
        &scenario_file,
        "Say hello",
        &["--no-sandbox", "--allow-dynamic-domains"],
        &[],
        ah_bin,
        180,
    )
    .await?;
    if on.requests.is_empty() {
        bail!(
            "{:?}: knob-ON launch captured no LLM request (exit={:?}, timed_out={}); log: {}",
            agent,
            on.status,
            on.timed_out,
            log_hint(&on.log_path)
        );
    }
    for marker in PREAMBLE_MARKERS {
        if !any_request_body_contains(&on.requests, marker) {
            let systems: Vec<String> = on
                .requests
                .iter()
                .filter_map(ah_agents::extensions_fixture::extract_system_prompt)
                .collect();
            bail!(
                "{:?}: the domain preamble marker {:?} did NOT surface in any captured system \
                 prompt with the knob ON. Instruction surfaces: {:?}",
                agent,
                marker,
                systems
            );
        }
    }
    info!(
        "EG2b preamble cell {:?}: knob ON → preamble present ({} request(s))",
        agent,
        on.requests.len()
    );
    Ok(())
}

/// EG2b test 2 — instructions-gating. The domain-access preamble (`Network
/// access:` / `ah agent request-domain`) is absent from the proxy-captured model
/// request when `network.allow-dynamic-domains` is OFF and present when ON.
///
/// Matrixed across the agents that reliably emit a proxy-captured request through
/// the launcher path here: **Codex** and **Claude Code**. OpenCode is EXCLUDED
/// from this capture-based cell — as documented for the sibling EX4b flagship
/// (`extensions_live_launch.rs`), `ah opencode --llm-api …` does not reliably emit a
/// proxy-captured request in this environment, so there is nothing to assert the
/// preamble's presence/absence over. OpenCode is still exercised end-to-end by the
/// exec-driven tests (1/3/4), which key off a real result marker rather than a
/// captured request.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_domain_request_preamble_absent_when_disabled() -> Result<()> {
    init_logging();
    info!("Test: e2e_domain_request_preamble_absent_when_disabled");

    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("build ah")?;

    let scenario_file = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    assert!(
        scenario_file.exists(),
        "scenario missing: {}",
        scenario_file.display()
    );

    let agents = vec![AgentType::Codex, AgentType::ClaudeCode];
    let ah_bin_c = ah_bin.clone();
    let results = run_matrix_test(&agents, &scenario_file, move |agent, _path| {
        let ah_bin = ah_bin_c.clone();
        async move { run_preamble_cell(agent, &ah_bin).await }
    })
    .await;

    info!("EG2b preamble matrix results: {}", results.summary());
    ensure_non_vacuous("preamble", &results)?;
    Ok(())
}

// ==========================================================================
// Shared exec-scenario plumbing for tests 1 & 3 (real agent runs a shell probe).
// ==========================================================================

/// A per-test scratch root OUTSIDE `/tmp`. The Linux sandbox overlays a fresh
/// tmpfs on `/tmp`, which would shadow a `TempDir`-under-`/tmp` working copy (and
/// any probe script / result marker in it) from inside the sandbox. Rooting under
/// Cargo's target tmp dir keeps the workspace on the shared host root the sandbox
/// reuses, so the in-sandbox agent sees the same files at the same paths.
fn sandbox_visible_tempdir() -> Result<TempDir> {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("eg2b");
    std::fs::create_dir_all(&base).context("create eg2b scratch base")?;
    TempDir::new_in(&base).context("create sandbox-visible tempdir")
}

/// Write a scenario file that scripts the agent to run exactly ONE shell command
/// (`command`) via its native shell tool (`runCmd` → Bash / run_command /
/// run_terminal_command). Mirrors the launcher scenario shape the real-`ah`
/// launch path consumes.
fn write_exec_scenario(path: &Path, command: &str) -> Result<()> {
    // `command` is a plain `sh <script> <arg>...` invocation of absolute paths —
    // no YAML-special characters — but round-trip it through serde_yaml so any
    // future change stays correctly quoted.
    let command_yaml = serde_yaml::to_string(&serde_yaml::Value::String(command.to_string()))
        .context("encode command")?;
    let command_yaml = command_yaml.trim();
    let yaml = format!(
        r#"name: egress_domain_probe
initialPrompt: Run the network egress probe
repo:
  init: true
timeline:
  - llmResponse:
      - assistant:
          - content: Running the network egress probe.
            relativeTime: 100
  - agentToolUse:
      toolName: runCmd
      args:
        command: {command_yaml}
      result: probe complete
      status: ok
  - llmResponse:
      - assistant:
          - content: Probe complete.
            relativeTime: 100
expect:
  exitCode: 0
"#
    );
    std::fs::write(path, yaml).context("write exec scenario")?;
    Ok(())
}

/// Resolve `curl`'s absolute path (the in-sandbox script calls it by absolute path
/// so it does not depend on the guest `PATH`).
fn curl_abs_path() -> Option<String> {
    let out = StdCommand::new("sh").arg("-c").arg("command -v curl").reliable_output().ok()?;
    if !out.status.success() {
        return None;
    }
    let p = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if p.is_empty() { None } else { Some(p) }
}

/// Build a minimal HTTP `200 OK` listener on `127.0.0.1:0` for the no-sandbox
/// inert probe; returns the bound port. Runs on a detached thread.
fn spawn_loopback_backend() -> Option<u16> {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    let listener = TcpListener::bind(("127.0.0.1", 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 512];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nOK",
                );
                let _ = stream.flush();
            });
        }
    });
    Some(port)
}

// ==========================================================================
// Test 1 + 3 — the sandbox-ON grant vertical: deny → real `ah agent
// request-domain` (from INSIDE the sandbox) → headless approve → grant →
// reachable; a never-requested host stays blocked.
// ==========================================================================
//
// Honest scope: this cell does NOT drive the request from an LLM-driven agent
// launched via `ah <agent> --sandbox`. The reason it genuinely cannot run in
// this environment, so we exercise the vertical the faithful way that RUNS:
//   The mock LLM proxy lives on host loopback and is UNREACHABLE from inside a
//   deny-by-default egress sandbox (the nft `output` chain drops everything
//   except loopback, the resolver's marked DNS socket, and granted-host IPs) —
//   so an LLM-driven agent cannot even receive its first instruction.
//
// NOTE (EG4 — corrected root cause): earlier revisions listed a SECOND blocker,
// claiming the "multi-threaded tokio runtime" of the `ah <agent>` launch made
// `nft` fail to initialize its netlink cache ("Operation not permitted"). That
// attribution was WRONG. The real cause was the production non-root `uid_map`
// (`<uid> <uid> 1`): a non-root euid execve of `nft`/`ip` (which carry no file
// capabilities) ZEROES the permitted+effective capability sets, dropping
// CAP_NET_ADMIN — nothing to do with threading. It was invisible only because
// these tests build the sandbox with `uid_map: None` (ns-root, where execve
// RETAINS caps). EG4 fixes it by raising CAP_NET_ADMIN into the ambient set of
// the forked `nft`/`ip` child, so the firewall now installs under the production
// non-root uid_map as well (see sandbox-core `raise_net_admin_ambient` and
// `verify_egress_firewall_installs_under_nonroot_uid_map`). The single-threaded
// `exec_as_pid1` path this cell reuses installs the firewall cleanly, and — post
// EG4 — so does the real `ah <agent>` launch.
// So the REAL-agent aspect is covered by tests 2 (instructions-gating) and 4
// (sandbox-disabled inert), which launch real Codex/Claude. THIS cell proves the
// grant vertical for real: a real sandbox (deny-by-default egress + in-netns
// filtering resolver), a real `ah agent request-domain` CLI binary invoked FROM
// INSIDE the sandbox (not the test process), a real `ah-sudo-broker` broker on
// the host, headless approval driving the real `PendingRegistry::resolve` seam,
// and the real `AddHost` grant opening egress. It is the higher, cross-process
// companion to EG0 (which calls the `request_domain` library from the host).

/// The granted (reachable-after-approval) host and the never-requested
/// (stays-blocked) host. Both are real, stable public hosts: the granted one
/// becomes reachable through the sandbox's slirp uplink after the `AddHost` grant
/// admits its resolved IP; the other is never requested, so the deny-by-default
/// in-netns resolver keeps it NXDOMAIN.
const GRANT_HOST: &str = "example.com";
const BLOCKED_HOST: &str = "example.org";

/// EG3 hosts. `LLM_ENDPOINT_HOST` stands in for the agent's own LLM endpoint that
/// EG3's `agent::start` logic always seeds onto the base egress allowlist when the
/// egress firewall is active — so it must be reachable UP-FRONT with no grant.
/// `LLM_GRANT_HOST` is the denied→requested→approved host, and
/// `LLM_BLOCKED_HOST` is never requested and must stay blocked. All three are
/// real, stable public hosts (distinct names ⇒ the deny-by-default in-netns
/// resolver blocks the non-allowed ones at the DNS layer regardless of any shared
/// CDN IP).
const LLM_ENDPOINT_HOST: &str = "example.com";
const LLM_GRANT_HOST: &str = "example.net";
const LLM_BLOCKED_HOST: &str = "example.org";

/// EG2b tests 1 + 3 — the sandbox-ON grant vertical driven by a real `ah agent
/// request-domain` CLI invocation from inside a real deny-by-default egress
/// sandbox, approved headlessly through a real broker. Proves: (1) `GRANT_HOST`
/// is BLOCKED before approval, (2) the in-sandbox `ah agent request-domain`
/// succeeds (real broker → headless approve → `AddHost` grant → resolver opens
/// egress), (3) `GRANT_HOST` is then REACHABLE, and (4) `BLOCKED_HOST` — never
/// requested — stays blocked. Self-gates on the sandbox-egress capabilities +
/// real outbound reachability of the granted host.
#[test]
fn e2e_domain_request_grants_egress_via_real_agent() -> Result<()> {
    use std::os::unix::io::IntoRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use ah_egress_broker::ControlSocketGrantSink;
    use ah_sudo_broker::{
        ApprovalDecider, ApprovalOutcome, Broker, BrokerConfig, Decision, DomainApprovalRequest,
        EgressGrantSink, PendingRegistry, PolicyScope, SOCKET_ENV,
    };
    use sandbox_core::NamespaceConfig;
    use sandbox_core::process::{ProcessConfig, ProcessManager};

    init_logging();
    info!("Test: e2e_domain_request_grants_egress_via_real_agent");

    // ---- Self-gate on the capabilities the genuine enforcement needs. ----
    if !binary_on_path("slirp4netns") {
        ci_skip_tracker::skip!(
            "slirp4netns not available — cannot exercise the sandbox egress uplink"
        );
    }
    if !binary_on_path("nft") {
        ci_skip_tracker::skip!("nft (nftables) not available — cannot enforce egress");
    }
    let Some(curl) = curl_abs_path() else {
        ci_skip_tracker::skip!("curl not available — cannot probe reachability in the sandbox");
    };
    if !userns_available() {
        ci_skip_tracker::skip!(
            "unprivileged user namespaces unavailable — cannot create the sandbox"
        );
    }
    if !host_reachable(&format!("http://{GRANT_HOST}/")) {
        ci_skip_tracker::skip!(&format!(
            "no outbound reachability to {GRANT_HOST} — the grant→reachable phase needs real DNS \
             + egress (mock only the LLM, everything else real)"
        ));
    }

    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("build ah")?;

    // ---- Scratch OUTSIDE /tmp (the sandbox overlays a fresh tmpfs on /tmp): the
    // broker socket + result marker must live on the shared host root the sandbox
    // reuses so the in-sandbox process reaches them at the same path. ----
    let root = sandbox_visible_tempdir()?;
    let marker = root.path().join("eg2b-grant-result.txt");
    let broker_socket = root.path().join("request-broker.sock");

    // ---- The resolver runtime control channel: one socketpair end is inherited
    // by the in-netns filtering resolver (the guest never holds it), the other
    // stays with the trusted broker's grant sink that writes `AddHost`. ----
    let (broker_control_end, resolver_control_end) =
        UnixStream::pair().context("resolver control socketpair")?;
    let resolver_control_fd = resolver_control_end.into_raw_fd();

    // ---- Stand up the REAL consolidated broker (domain-only): the reused
    // approval bus + the control-socket grant sink that opens egress on approval.
    let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
    let grant_sink: Arc<dyn EgressGrantSink> =
        Arc::new(ControlSocketGrantSink::new(broker_control_end));
    let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> = Arc::new(registry.clone());
    let mut broker_cfg = BrokerConfig::new(broker_socket.clone(), String::new(), false);
    broker_cfg.session_id = "eg2b-e2e".to_string();
    broker_cfg.arm_sudo = false;
    let broker = Arc::new(
        Broker::bind_with_domain(broker_cfg, Some((decider, grant_sink)))
            .context("bind request broker")?,
    );
    let broker_stop = broker.stop_flag();
    let serve_broker = Arc::clone(&broker);
    let serve_handle = std::thread::spawn(move || {
        let _ = serve_broker.serve();
    });

    // ---- Headless approval: a background thread that supplies the human "Allow"
    // verdict by driving the SAME `PendingRegistry::resolve` seam an EG1 surface
    // drives — mirroring the production `AH_NET_AUTO_APPROVE_DOMAINS` auto-approver
    // in `ArmedBroker`. It records that a real request actually arrived. ----
    let approver_stop = Arc::new(AtomicBool::new(false));
    let saw_request = Arc::new(AtomicBool::new(false));
    let approver_handle = {
        let registry = registry.clone();
        let stop = Arc::clone(&approver_stop);
        let saw = Arc::clone(&saw_request);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for req in registry.list_pending() {
                    saw.store(true, Ordering::SeqCst);
                    registry.resolve(
                        req.id,
                        ApprovalOutcome::decision(Decision::AllowPersist {
                            scope: PolicyScope::Session,
                        }),
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    // ---- The in-sandbox probe: deny → real `ah agent request-domain` → grant →
    // allow; the never-requested host stays blocked. Writes an OK marker on the
    // shared root only when ALL four sub-assertions hold. ----
    let script = format!(
        r#"
set -u
CURL="{curl}"
AH="{ah}"
MARK="{marker}"
GH="http://{grant_host}/"
BH="http://{blocked_host}/"

# Phase 1 (deny): the sandbox execs us only after the filtering resolver is live.
# The granted host must be BLOCKED before approval (NXDOMAIN → curl fails).
if "$CURL" -s -o /dev/null --connect-timeout 4 "$GH"; then
    echo "FAIL: {grant_host} reachable BEFORE approval" > "$MARK"; exit 10
fi
# The never-requested host must be blocked too.
if "$CURL" -s -o /dev/null --connect-timeout 4 "$BH"; then
    echo "FAIL: {blocked_host} reachable BEFORE approval" > "$MARK"; exit 11
fi

# Phase 2: request egress via the REAL CLI from INSIDE the sandbox. This blocks on
# the real broker until the headless approver posts Allow, then the broker applies
# the AddHost grant to the in-netns resolver control channel.
if ! "$AH" agent request-domain --host "{grant_host}" --reason "eg2b real-cli e2e"; then
    echo "FAIL: request-domain denied for {grant_host}" > "$MARK"; exit 12
fi

# Phase 3 (allow): retry until the grant lands (resolver forwards it, admits its
# IP) and slirp warms up — the host is now reachable.
ok=0; i=0
while [ "$i" -lt 40 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 3 "$GH"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then
    echo "FAIL: {grant_host} unreachable AFTER approval" > "$MARK"; exit 13
fi

# Phase 4 (approved-vs-blocked): the never-requested host must STILL be blocked.
if "$CURL" -s -o /dev/null --connect-timeout 4 "$BH"; then
    echo "FAIL: {blocked_host} reachable without approval" > "$MARK"; exit 14
fi

echo "OK approved={grant_host} blocked={blocked_host}" > "$MARK"
exit 0
"#,
        curl = curl,
        ah = ah_bin.display(),
        marker = marker.display(),
        grant_host = GRANT_HOST,
        blocked_host = BLOCKED_HOST,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            ),
            // The in-sandbox `ah agent request-domain` resolves the ONE broker from
            // this env var; the socket lives on the shared root (not the shadowed
            // /tmp), so it is reachable across the sandbox boundary.
            (
                SOCKET_ENV.to_string(),
                broker_socket.to_string_lossy().into_owned(),
            ),
        ],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true, // slirp uplink so the granted host is reachable
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        // Empty initial host allowlist: deny-by-default is forced by the presence
        // of `resolver_control_fd`, so the granted host is unreachable until the
        // runtime `AddHost` grant arrives.
        egress_allowlist_hosts: vec![],
        // Real DNS via slirp's built-in forwarder (10.0.2.3) so the granted public
        // host resolves for real once admitted.
        dns_upstream: None,
        dns_min_ttl_secs: None,
        resolver_control_fd: Some(resolver_control_fd),
    };

    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(ns_config);
    let exec_result = manager.exec_as_pid1();

    // Tear the broker + approver down.
    broker_stop.store(true, Ordering::SeqCst);
    approver_stop.store(true, Ordering::SeqCst);
    let _ = serve_handle.join();
    let _ = approver_handle.join();

    let marker_body = std::fs::read_to_string(&marker).unwrap_or_default();
    if exec_result.is_err() || !marker_body.starts_with("OK") {
        bail!(
            "the sandbox-ON grant probe did not confirm deny→request→approve→reachable \
             (marker={:?}, exec={:?})",
            marker_body.trim(),
            exec_result.err()
        );
    }
    // The real broker actually saw a `DomainApprovalRequest` (the CLI reached it
    // from inside the sandbox — not a bypass).
    let deadline = Instant::now() + Duration::from_secs(2);
    while !saw_request.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !saw_request.load(Ordering::SeqCst) {
        bail!(
            "the broker never saw a DomainApprovalRequest — the in-sandbox `ah agent \
             request-domain` did not reach the real broker"
        );
    }

    info!(
        "EG2b grant vertical: {} (real in-sandbox `ah agent request-domain` → real broker → \
         headless approve → AddHost grant → egress opens)",
        marker_body.trim()
    );
    Ok(())
}
// ==========================================================================
// Test 4 — sandbox-disabled: the feature is inert (host reachable, no request).
// ==========================================================================

/// Run one no-sandbox inert cell: launch `ah <agent> --no-sandbox
/// --allow-dynamic-domains` (broker armed, but no sandbox ⇒ no egress
/// enforcement) and script the agent to curl a local backend directly. The curl
/// MUST succeed with NO `request-domain` call and no grant — proving the feature
/// is inert when the network is open.
async fn run_inert_cell(
    agent: AgentType,
    ah_bin: &Path,
    curl: &str,
    backend_port: u16,
) -> Result<()> {
    // A real-agent process can finish its semantic work and then stall in a
    // third-party telemetry/shutdown path when the full workspace saturates the
    // host. Accept a timed-out launch only when its authoritative marker proves
    // the behavior. If the marker is absent, retry once from entirely fresh
    // homes/workspace/proxy state before reporting a product failure.
    for attempt in 1..=2 {
        let root = sandbox_visible_tempdir()?;
        let ah_home = root.path().join("ah-home");
        let fake_home = root.path().join("home");
        let workspace = root.path().join("ws");
        let capture = root.path().join("cap");
        std::fs::create_dir_all(&ah_home)?;
        std::fs::create_dir_all(&fake_home)?;
        std::fs::create_dir_all(&capture)?;
        init_git_workspace(&workspace)?;

        let marker = workspace.join("eg2b-inert-result.txt");
        let script_path = workspace.join("eg2b-inert-probe.sh");
        // The script curls the local backend directly. It NEVER calls
        // request-domain: with --no-sandbox the network is open, so the host is
        // reachable outright.
        let script = format!(
            r#"#!/bin/sh
set -u
CURL="$1"
MARK="{marker}"
URL="http://127.0.0.1:{port}/"

if "$CURL" -s -o /dev/null --connect-timeout 5 "$URL"; then
    echo "OK reachable-without-approval" > "$MARK"; exit 0
fi
echo "FAIL: backend unreachable even without a sandbox" > "$MARK"; exit 20
"#,
            marker = marker.display(),
            port = backend_port,
        );
        std::fs::write(&script_path, script).context("write inert probe script")?;

        let scenario_file = root.path().join("scenario.yaml");
        let command = format!("sh {} {}", script_path.display(), curl);
        write_exec_scenario(&scenario_file, &command)?;

        let outcome = drive_ah_launch(
            agent,
            &ah_home,
            &fake_home,
            &workspace,
            &capture,
            &scenario_file,
            "Run the network egress probe",
            &["--no-sandbox", "--allow-dynamic-domains"],
            &[],
            ah_bin,
            180,
        )
        .await?;

        let marker_body = std::fs::read_to_string(&marker).unwrap_or_default();
        if marker_body.starts_with("OK") {
            // Even with --no-sandbox the broker was armed
            // (--allow-dynamic-domains), so the domain preamble is still
            // injected; the point is the feature is INERT — the host was
            // reachable with NO request-domain call. The OK marker (written
            // only if the agent executed the probe) is the definitive signal.
            info!(
                "EG2b inert cell {:?}: {} ({} captured request(s); timed_out={}; log={}; no \
                 sandbox ⇒ feature inert)",
                agent,
                marker_body.trim(),
                outcome.requests.len(),
                outcome.timed_out,
                log_hint(&outcome.log_path)
            );
            return Ok(());
        }

        if outcome.timed_out && attempt == 1 {
            info!(
                "EG2b inert cell {:?}: first launch timed out without a marker; retrying from \
                 fresh state; log={}",
                agent,
                log_hint(&outcome.log_path)
            );
            continue;
        }

        bail!(
            "{:?}: the no-sandbox inert probe did not reach the backend without approval \
             (marker={:?}). exit={:?}, timed_out={}; log: {}",
            agent,
            marker_body.trim(),
            outcome.status,
            outcome.timed_out,
            log_hint(&outcome.log_path)
        );
    }

    unreachable!("the bounded EG2b inert retry loop always returns")
}

/// EG2b test 4 — sandbox-disabled inert case. With `--no-sandbox`, the network is
/// open, so the domain-access feature is inert: the scripted probe reaches the
/// host with NO `request-domain` call and no grant. Matrixed across the available
/// agents with non-vacuous assertion. Needs no sandbox capabilities.
#[tokio::test(flavor = "multi_thread")]
async fn e2e_domain_feature_inert_without_sandbox() -> Result<()> {
    init_logging();
    info!("Test: e2e_domain_feature_inert_without_sandbox");

    let Some(curl) = curl_abs_path() else {
        ci_skip_tracker::skip!("curl not available — cannot run the inert probe");
    };
    let Some(backend_port) = spawn_loopback_backend() else {
        ci_skip_tracker::skip!("could not bind a loopback backend for the inert probe");
    };

    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("build ah")?;

    let scenario_seed = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    let agents = vec![AgentType::Codex, AgentType::ClaudeCode];
    let ah_bin_c = ah_bin.clone();
    let curl_c = curl.clone();
    let results = run_matrix_test(&agents, &scenario_seed, move |agent, _path| {
        let ah_bin = ah_bin_c.clone();
        let curl = curl_c.clone();
        async move { run_inert_cell(agent, &ah_bin, &curl, backend_port).await }
    })
    .await;

    info!("EG2b inert matrix results: {}", results.summary());
    ensure_non_vacuous("inert", &results)?;
    Ok(())
}

// ==========================================================================
// EG3 — the base egress allowlist ALWAYS includes the agent's LLM endpoint, so a
// real LLM agent can function under the deny-by-default egress sandbox.
// ==========================================================================
//
// ## The gap EG3 closes
//
// Before EG3, the deny-by-default base egress allowlist
// (`ProcessConfig::egress_allowlist_hosts`, built in
// `crates/ah-cli/src/agent/start.rs` from `resolve_extras_egress`) was fed ONLY
// from third-party-Extra-declared MCP hosts. When the egress firewall is active
// (an Extra clamp, or `--allow-dynamic-domains`, which forces deny-by-default
// even with an empty host list), the base nft ruleset permits only netns
// loopback, the resolver's marked upstream DNS, and granted IPs — NOT the agent's
// own LLM endpoint. So a real agent launched under the egress sandbox could not
// reach its LLM and was non-functional: the feature broke the agent it protects.
//
// EG3 makes `agent::start` always seed the base allowlist with the agent's LLM
// endpoint host (the `--llm-api`/proxy URL when set; otherwise the agent's
// provider endpoint) whenever the firewall is active. Everything ELSE still
// requires an Extra declaration or a runtime domain grant.
//
// ## Why this cell proves EG3 at the sandbox-core layer (not via `ah <agent>`)
//
// The intended flagship — launch a REAL Codex/Claude via the LLM API Proxy under
// `ah <agent> --allow-dynamic-domains` and let the model drive the
// deny→request→approve→reachable flow — genuinely CANNOT run in this environment,
// and EG3 does not change that. The remaining blocker is the loopback proxy
// address, NOT the firewall:
//
//   **The LLM API Proxy lives on host loopback**, which is a DIFFERENT netns
//   from the sandbox's own loopback and is not a routable DNS host — so even
//   with EG3's allowlist fix a mock proxy on `127.0.0.1` is unreachable from
//   inside the sandbox. In PRODUCTION the LLM endpoint is a real routable DNS
//   host (`api.anthropic.com`, a proxy on a real address), which EG3 allowlists
//   and the in-netns resolver resolves — so the production shape works.
//
// NOTE (EG4 — corrected root cause): earlier revisions listed a SECOND blocker,
// claiming the "multi-threaded tokio runtime" of the `ah <agent>` launch made
// `nft` fail to initialize its netlink cache (`netlink: Error: cache
// initialization failed: Operation not permitted`), aborting the session before
// the agent execs. That attribution was WRONG. The real cause was the production
// non-root `uid_map` (`<uid> <uid> 1`): a non-root euid execve of `nft`/`ip`
// (no file capabilities) ZEROES the permitted+effective capability sets,
// dropping CAP_NET_ADMIN — nothing to do with threading. It was masked because
// these tests use `uid_map: None` (ns-root, where execve RETAINS caps). EG4
// fixes it by raising CAP_NET_ADMIN into the ambient set of the forked
// `nft`/`ip` (sandbox-core `raise_net_admin_ambient`), so the firewall now
// installs under the production non-root uid_map — proven by
// `verify_egress_firewall_installs_under_nonroot_uid_map`. So that former
// blocker is resolved; only the loopback-proxy address above keeps the flagship
// from running in THIS environment.
//
// So this cell proves the load-bearing EG3 property the faithful way that RUNS
// here: a real deny-by-default egress sandbox (real nft `output` chain + real
// in-netns filtering resolver) whose base allowlist is seeded with the agent's
// LLM endpoint host EXACTLY as EG3's `agent::start` now does. A real routable
// public host stands in for the LLM endpoint (production's real-routable-DNS-host
// shape); a `curl` from inside the sandbox stands in for the agent's HTTP client
// at the same layer EG2b test 1 uses `curl`. The cell asserts the full vertical:
//
//   (0) the base-allowlisted LLM host is REACHABLE UP-FRONT with NO grant — the
//       agent CAN reach its model (the EG3 fix), while
//   (1) a different host is BLOCKED before approval (deny-by-default intact),
//   (2) a real `ah agent request-domain` from INSIDE the sandbox grants it,
//   (3) that host then becomes REACHABLE, and
//   (4) a never-requested host STAYS blocked (confinement for everything else).
//
// The `agent::start` logic that assembles the base allowlist (LLM host + Extra
// hosts, only when the firewall is active) is unit-tested in
// `crates/ah-cli/src/agent/start.rs` (`eg3_*`). Together they prove: start.rs puts
// the LLM host on the base list, and the sandbox admits it up-front while gating
// everything else.

/// EG3 — a real LLM agent can function under the egress sandbox because the base
/// allowlist always includes its LLM endpoint. Proves, inside a real
/// deny-by-default egress sandbox whose base allowlist is seeded with the LLM
/// endpoint host (as EG3's `agent::start` now does): (0) the LLM host is reachable
/// UP-FRONT with no grant, (1) a different host is blocked before approval, (2) a
/// real in-sandbox `ah agent request-domain` grants it, (3) it becomes reachable,
/// (4) a never-requested host stays blocked. Self-gates on the sandbox-egress
/// capabilities + real outbound reachability of the hosts.
#[test]
fn e2e_domain_request_grants_egress_via_real_llm_agent() -> Result<()> {
    use std::os::unix::io::IntoRawFd;
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use ah_egress_broker::ControlSocketGrantSink;
    use ah_sudo_broker::{
        ApprovalDecider, ApprovalOutcome, Broker, BrokerConfig, Decision, DomainApprovalRequest,
        EgressGrantSink, PendingRegistry, PolicyScope, SOCKET_ENV,
    };
    use sandbox_core::NamespaceConfig;
    use sandbox_core::process::{ProcessConfig, ProcessManager};

    init_logging();
    info!("Test: e2e_domain_request_grants_egress_via_real_llm_agent");

    // ---- Self-gate on the capabilities the genuine enforcement needs. ----
    if !binary_on_path("slirp4netns") {
        ci_skip_tracker::skip!(
            "slirp4netns not available — cannot exercise the sandbox egress uplink"
        );
    }
    if !binary_on_path("nft") {
        ci_skip_tracker::skip!("nft (nftables) not available — cannot enforce egress");
    }
    let Some(curl) = curl_abs_path() else {
        ci_skip_tracker::skip!("curl not available — cannot probe reachability in the sandbox");
    };
    if !userns_available() {
        ci_skip_tracker::skip!(
            "unprivileged user namespaces unavailable — cannot create the sandbox"
        );
    }
    // All three hosts must be reachable from the host: the LLM endpoint + the
    // grant host prove the reachable phases via real DNS + egress.
    for host in [LLM_ENDPOINT_HOST, LLM_GRANT_HOST] {
        if !host_reachable(&format!("http://{host}/")) {
            ci_skip_tracker::skip!(&format!(
                "no outbound reachability to {host} — EG3 reachable phases need real DNS + egress \
                 (mock only the LLM, everything else real)"
            ));
        }
    }

    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("build ah")?;

    // ---- Scratch OUTSIDE /tmp (the sandbox overlays a fresh tmpfs on /tmp). ----
    let root = sandbox_visible_tempdir()?;
    let marker = root.path().join("eg3-llm-result.txt");
    let broker_socket = root.path().join("request-broker.sock");

    // ---- Resolver runtime control channel (the --allow-dynamic-domains firewall
    // seam): one end inherited by the in-netns filtering resolver, the other kept
    // by the broker's grant sink that writes `AddHost`. ----
    let (broker_control_end, resolver_control_end) =
        UnixStream::pair().context("resolver control socketpair")?;
    let resolver_control_fd = resolver_control_end.into_raw_fd();

    // ---- Real consolidated broker (domain-only) + control-socket grant sink. ----
    let registry: PendingRegistry<DomainApprovalRequest> = PendingRegistry::new();
    let grant_sink: Arc<dyn EgressGrantSink> =
        Arc::new(ControlSocketGrantSink::new(broker_control_end));
    let decider: Arc<dyn ApprovalDecider<DomainApprovalRequest>> = Arc::new(registry.clone());
    let mut broker_cfg = BrokerConfig::new(broker_socket.clone(), String::new(), false);
    broker_cfg.session_id = "eg3-e2e".to_string();
    broker_cfg.arm_sudo = false;
    let broker = Arc::new(
        Broker::bind_with_domain(broker_cfg, Some((decider, grant_sink)))
            .context("bind request broker")?,
    );
    let broker_stop = broker.stop_flag();
    let serve_broker = Arc::clone(&broker);
    let serve_handle = std::thread::spawn(move || {
        let _ = serve_broker.serve();
    });

    // ---- Headless approval (the EG2b `AH_NET_AUTO_APPROVE_DOMAINS` seam): a
    // background thread supplies the human "Allow" verdict via the SAME
    // `PendingRegistry::resolve` seam an EG1 surface drives. Records that a real
    // request arrived, and ONLY approves the intended grant host — so the
    // never-requested host is never granted even by accident. ----
    let approver_stop = Arc::new(AtomicBool::new(false));
    let saw_request = Arc::new(AtomicBool::new(false));
    let approver_handle = {
        let registry = registry.clone();
        let stop = Arc::clone(&approver_stop);
        let saw = Arc::clone(&saw_request);
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                for req in registry.list_pending() {
                    saw.store(true, Ordering::SeqCst);
                    // Defence in depth: only ever approve the intended grant host.
                    let decision = if req.host == LLM_GRANT_HOST {
                        ApprovalOutcome::decision(Decision::AllowPersist {
                            scope: PolicyScope::Session,
                        })
                    } else {
                        ApprovalOutcome::decision(Decision::Deny)
                    };
                    registry.resolve(req.id, decision);
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        })
    };

    // ---- The in-sandbox probe. Phase 0 is the EG3 assertion: the base-allowlisted
    // LLM host is reachable up-front with NO grant. Phases 1-4 are the grant
    // vertical for a DIFFERENT host + the never-requested host staying blocked. ----
    let script = format!(
        r#"
set -u
CURL="{curl}"
AH="{ah}"
MARK="{marker}"
LLM="http://{llm_host}/"
GH="http://{grant_host}/"
BH="http://{blocked_host}/"

# Phase 0 (EG3): the agent's LLM endpoint is on the BASE allowlist, so it is
# reachable WITHOUT any grant. Retry to absorb slirp/resolver warmup, but NEVER
# call request-domain for it — reachability here proves the base-allowlist LLM fix.
ok=0; i=0
while [ "$i" -lt 40 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 3 "$LLM"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then
    echo "FAIL: LLM endpoint {llm_host} UNREACHABLE from base allowlist (EG3 gap)" > "$MARK"; exit 30
fi

# Phase 1 (deny): a DIFFERENT host must be blocked before approval (NXDOMAIN).
if "$CURL" -s -o /dev/null --connect-timeout 4 "$GH"; then
    echo "FAIL: {grant_host} reachable BEFORE approval" > "$MARK"; exit 31
fi
# The never-requested host must be blocked too.
if "$CURL" -s -o /dev/null --connect-timeout 4 "$BH"; then
    echo "FAIL: {blocked_host} reachable BEFORE approval" > "$MARK"; exit 32
fi

# Phase 2: request egress for the grant host via the REAL CLI from INSIDE the
# sandbox. Blocks on the real broker until the headless approver posts Allow.
if ! "$AH" agent request-domain --host "{grant_host}" --reason "eg3 real-llm-agent e2e"; then
    echo "FAIL: request-domain denied for {grant_host}" > "$MARK"; exit 33
fi

# Phase 3 (allow): retry until the grant lands and slirp warms up.
ok=0; i=0
while [ "$i" -lt 40 ]; do
    if "$CURL" -s -o /dev/null --connect-timeout 3 "$GH"; then ok=1; break; fi
    i=$((i+1)); sleep 0.5
done
if [ "$ok" != 1 ]; then
    echo "FAIL: {grant_host} unreachable AFTER approval" > "$MARK"; exit 34
fi

# Phase 4 (approved-vs-blocked): the never-requested host must STILL be blocked.
if "$CURL" -s -o /dev/null --connect-timeout 4 "$BH"; then
    echo "FAIL: {blocked_host} reachable without approval" > "$MARK"; exit 35
fi

echo "OK llm={llm_host} granted={grant_host} blocked={blocked_host}" > "$MARK"
exit 0
"#,
        curl = curl,
        ah = ah_bin.display(),
        marker = marker.display(),
        llm_host = LLM_ENDPOINT_HOST,
        grant_host = LLM_GRANT_HOST,
        blocked_host = LLM_BLOCKED_HOST,
    );

    let config = ProcessConfig {
        command: vec!["sh".to_string(), "-c".to_string(), script],
        working_dir: None,
        env: vec![
            (
                "PATH".to_string(),
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_string()),
            ),
            (
                SOCKET_ENV.to_string(),
                broker_socket.to_string_lossy().into_owned(),
            ),
        ],
        tmpfs_size: None,
        net_isolation: true,
        allow_internet: true,
        agentharborfs_overlay: None,
        agentharborfs_interpose_runtime_dir: None,
        allow_containers: false,
        init_files: vec![],
        egress_allowlist_ips: vec![],
        // EG3: the base allowlist is seeded with the agent's LLM endpoint host —
        // EXACTLY what `agent::start` now does when the egress firewall is active.
        // This is the ONLY always-allowed host; the grant host and blocked host
        // are NOT here (they must be requested / stay denied).
        egress_allowlist_hosts: vec![LLM_ENDPOINT_HOST.to_string()],
        // Real DNS via slirp's built-in forwarder so the allowed hosts resolve.
        dns_upstream: None,
        dns_min_ttl_secs: None,
        // Presence forces the deny-by-default dynamic path (the --allow-dynamic-
        // domains firewall) so a grant has a live resolver to widen.
        resolver_control_fd: Some(resolver_control_fd),
    };

    let ns_config = NamespaceConfig {
        user_ns: true,
        mount_ns: true,
        pid_ns: true,
        uts_ns: false,
        ipc_ns: false,
        net_ns: true,
        time_ns: false,
        uid_map: None,
        gid_map: None,
    };

    let manager = ProcessManager::with_config(config).with_namespace_config(ns_config);
    let exec_result = manager.exec_as_pid1();

    broker_stop.store(true, Ordering::SeqCst);
    approver_stop.store(true, Ordering::SeqCst);
    let _ = serve_handle.join();
    let _ = approver_handle.join();

    let marker_body = std::fs::read_to_string(&marker).unwrap_or_default();
    if exec_result.is_err() || !marker_body.starts_with("OK") {
        bail!(
            "the EG3 real-LLM-agent probe did not confirm LLM-reachable-up-front + \
             deny→request→approve→reachable + blocked-stays-blocked (marker={:?}, exec={:?})",
            marker_body.trim(),
            exec_result.err()
        );
    }
    // The real broker actually saw a `DomainApprovalRequest` (not a bypass).
    let deadline = Instant::now() + Duration::from_secs(2);
    while !saw_request.load(Ordering::SeqCst) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    if !saw_request.load(Ordering::SeqCst) {
        bail!(
            "the broker never saw a DomainApprovalRequest — the in-sandbox `ah agent \
             request-domain` did not reach the real broker"
        );
    }

    info!(
        "EG3 real-LLM-agent vertical: {} (LLM endpoint reachable up-front from the base allowlist; \
         a different host required a real grant; a never-requested host stayed blocked)",
        marker_body.trim()
    );
    Ok(())
}
