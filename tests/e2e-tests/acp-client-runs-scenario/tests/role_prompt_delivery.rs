// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M8: `--role <name>` puts the selected role's prompt in the **request the
//! agent sends upstream**, read off the LLM API Proxy's capture.
//!
//! The reason this cell exists rather than a flag test is in the deliverable's
//! own failure clause: `--role` could be parsed, printed, and never delivered,
//! and no amount of argv inspection would notice. So the observable here is the
//! `system` surface of a real request a real agent really sent — which is also
//! the surface `specs/Configuration.md` § "Why Delivery Mode Matters" argues
//! for, because an instruction in the `system` role is what the provider's
//! instruction hierarchy and prefix cache both key on.
//!
//! ## Determinism
//!
//! The agent is a real binary and the model is not: its traffic is routed
//! through the LLM API Proxy against a scripted scenario
//! (`tests/scenarios/launcher/basic_launcher.yaml`), which is also what
//! archives the request bodies this cell reads. No live model is reached.
//!
//! ## Why the control invocation is load-bearing
//!
//! `extract_system_prompt` concatenates *every* instruction block a request
//! carries, and an agent's own system prompt is thousands of words of it. A
//! `contains` against that haystack would pass for a phrase the agent happened
//! to use. So the same launch is driven **twice**, identical but for `--role`,
//! and the assertion is a *difference*: the role's own sentence is present with
//! the flag and absent without it. That makes the cell fail both when delivery
//! breaks and when the probe stops discriminating.

use ah_process_output::ReliableOutput;
use std::path::{Path, PathBuf};
use std::time::Duration;

use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::workspace_binaries;
use ah_agents::extensions_fixture::extract_system_prompt;
use anyhow::{Context, Result, bail};
use tempfile::TempDir;
use tokio::process::Command as TokioCommand;
use tracing::info;

/// A sentence that exists in `ah-lib/roles/reviewer/lite-prompt.md` and
/// nowhere in an agent's own system prompt.
///
/// Chosen for being *distinctive* rather than for being long: "vacuous" is the
/// reviewer role's own vocabulary and is not a word Claude Code's built-in
/// instructions use, so its presence is attributable to the role prompt and not
/// to the surrounding haystack. The `_NEIGHBOUR` is a second phrase from the
/// same file, so a one-word coincidence cannot carry the cell.
const REVIEWER_PHRASE: &str = "Adversarial Code Reviewer";
const REVIEWER_NEIGHBOUR: &str = "vacuous tests";

/// A phrase from a *different* role's prompt, asserted ABSENT, so the cell
/// shows `--role` selecting rather than merely injecting something.
const IMPLEMENTATION_PHRASE: &str = "Milestone Closure Gates";

/// The command the shared session-capability fragment exists to put in front of
/// a launched agent (`ah-lib/roles/fragments/session-capabilities-lite.md`).
///
/// This string is in a *fragment* and in no role prompt: the twelve prompts
/// carry an `ah-lib:include` marker and `crate` expands it at load time. So its
/// presence in the request proves the whole chain — the marker was found, the
/// fragment resolved through the `ah-lib` overlay chain, the expansion ran, and
/// the assembled text travelled on the system-prompt channel. Its absence is
/// the one failure a file-level assertion cannot see: text that is in the
/// repository and never reaches the agent.
const CAPABILITY_COMMAND: &str = "ah agent command fork";
/// A second phrase from the same fragment, so a one-command coincidence (say,
/// an agent that happened to mention forking) cannot carry the cell.
const CAPABILITY_NEIGHBOUR: &str = "inherits your context";

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// A launch with `--role` puts that role's prompt in the request the agent
/// sends upstream.
///
/// Fails if `--role` is parsed, printed and never delivered — which a flag test
/// alone cannot catch — and fails too if the role prompt arrives as something
/// other than a system instruction, because that is the channel the
/// configuration's delivery table is about.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[tokio::test]
async fn test_the_selected_role_prompt_reaches_the_agent_as_its_system_prompt() -> Result<()> {
    init_logging();
    info!("Test: test_the_selected_role_prompt_reaches_the_agent_as_its_system_prompt");

    // The agent has to be here for the cell to mean anything, and the cell
    // refuses to pass vacuously if it is not.
    if which::which("claude").is_err() {
        bail!(
            "`claude` is not installed, and this cell's whole claim is about the request a \
             real agent sends; it cannot be satisfied by a stand-in"
        );
    }

    let root = TempDir::new().context("tempdir")?;

    // With `--role reviewer`.
    let with_role = drive_launch(root.path(), "with-role", Some("reviewer")).await?;
    let system_with_role = joined_system_prompts(&with_role);
    assert!(
        !with_role.is_empty(),
        "the proxy captured at least one request, or there is nothing to read a system \
         prompt off"
    );
    assert!(
        !system_with_role.is_empty(),
        "the captured requests carry a system surface at all ({} requests)",
        with_role.len()
    );
    assert!(
        system_with_role.contains(REVIEWER_PHRASE),
        "`--role reviewer` put the reviewer role's prompt in the agent's system surface; \
         {} requests captured, {} characters of system prompt, and {REVIEWER_PHRASE:?} is \
         not in it",
        with_role.len(),
        system_with_role.len(),
    );
    assert!(
        system_with_role.contains(REVIEWER_NEIGHBOUR),
        "…and the rest of that file came with it, so this is the prompt and not one \
         coincidental phrase"
    );
    assert!(
        !system_with_role.contains(IMPLEMENTATION_PHRASE),
        "…and only that role's: {IMPLEMENTATION_PHRASE:?} belongs to `implementation` and \
         must not arrive with `--role reviewer`"
    );

    // Without it: the control. Identical invocation, one flag fewer.
    let without_role = drive_launch(root.path(), "without-role", None).await?;
    let system_without_role = joined_system_prompts(&without_role);
    assert!(
        !system_without_role.is_empty(),
        "the control captured a system surface too, or its absence below would prove \
         nothing about the flag ({} requests)",
        without_role.len()
    );
    assert!(
        !system_without_role.contains(REVIEWER_PHRASE),
        "without `--role` the reviewer prompt is absent; it being present would mean this \
         cell cannot tell the flag's effect from the agent's own instructions"
    );

    Ok(())
}

/// Drive one real `ah claude` launch through the proxy and return the captured
/// request bodies.
async fn drive_launch(
    root: &Path,
    label: &str,
    role: Option<&str>,
) -> Result<Vec<serde_json::Value>> {
    let workspace = root.join(format!("{label}-workspace"));
    let capture_root = root.join(format!("{label}-capture"));
    let ah_home = root.join(format!("{label}-ah-home"));
    let fake_home = root.join(format!("{label}-home"));
    for dir in [&workspace, &capture_root, &ah_home, &fake_home] {
        std::fs::create_dir_all(dir).context("create a launch directory")?;
    }
    init_git_workspace(&workspace)?;

    let scenario_file = scenarios_dir().join("launcher").join("basic_launcher.yaml");
    if !scenario_file.exists() {
        bail!("scenario missing: {}", scenario_file.display());
    }

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&capture_root)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let proxy = orchestrator
        .spawn_proxy_for_agent(&scenario_file, 0, AgentType::ClaudeCode, None)
        .await
        .context("spawn the LLM API Proxy")?;
    let port = proxy.port();

    let ah_bin = workspace_binaries::resolve_or_build_binary("ah").context("resolve ah")?;
    let mut cmd = TokioCommand::new(&ah_bin);
    cmd.arg("claude")
        .arg("--non-interactive")
        .arg("--no-sandbox")
        .arg("--no-record")
        .arg("--home-isolation")
        .arg("host")
        .arg("--working-copy")
        .arg("in-place")
        .arg("--llm-api")
        .arg(format!("http://localhost:{port}"))
        .arg("--llm-api-key")
        .arg("m8-role-prompt-test-key")
        .arg("--cwd")
        .arg(&workspace);
    if let Some(role) = role {
        cmd.arg("--role").arg(role);
    }
    // A prompt, so the cell is about `--role` and not about the empty start:
    // the two are separate deliverables and this one needs a turn to inspect.
    cmd.arg("Say hello");

    cmd.env("NO_COLOR", "1")
        .env("AH_HOME", &ah_home)
        .env("_AH_TEST_HOME", &fake_home)
        .env("HOME", &fake_home)
        .env("USERPROFILE", &fake_home)
        .env_remove("IN_AGENT_SHELL")
        .env_remove("AH_DETACH_AGENTS")
        .env_remove("AH_API_BASE_URL")
        // Claude Code's statsig/telemetry call blocks a headless launch for
        // ~120s; the suite's own Claude cells set this for the same reason.
        .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let child = cmd.spawn().context("spawn ah")?;
    let output =
        match tokio::time::timeout(Duration::from_secs(180), child.wait_with_output()).await {
            Ok(result) => result.context("run ah")?,
            Err(_) => {
                orchestrator.cleanup().await.ok();
                bail!("`ah claude` ({label}) timed out after 180s");
            }
        };
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let stderr = String::from_utf8_lossy(&output.stderr).to_string();
    orchestrator.cleanup().await.ok();

    info!("role-prompt {label} launch exit={:?}", output.status.code());
    if !output.status.success() {
        let code = output.status.code();
        bail!(
            "`ah claude` ({label}) failed with {code:?}\n--- stdout ---\n{stdout}\n--- stderr \
             ---\n{stderr}"
        );
    }
    Ok(collect_captured_requests(&capture_root))
}

/// Every instruction block of every captured request, concatenated.
///
/// `extract_system_prompt` is the suite's existing reader of this surface and
/// already joins *all* system/developer/instruction blocks, which matters:
/// newer agents spread their instruction surface across several blocks, so
/// reading only the first would miss an appended system prompt.
fn joined_system_prompts(requests: &[serde_json::Value]) -> String {
    requests.iter().filter_map(extract_system_prompt).collect::<Vec<_>>().join("\n")
}

/// Recursively collect every `request.json` under `root` (the proxy's
/// LLM-Request-Capture archive).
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
        } else if path.file_name().and_then(|name| name.to_str()) == Some("request.json") {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                    out.push(value);
                }
            }
        }
    }
}

/// Repository `tests/scenarios` directory.
fn scenarios_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("tests")
        .join("scenarios")
}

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

/// The shared session-capability fragment reaches a launched role session as
/// part of its system prompt.
///
/// M10's fourth-from-last deliverable, asserted where it can actually fail:
/// `ah-lib/tests/role-prompt-capabilities.test.ts` proves every role prompt
/// carries the include marker and
/// `ah_prompt_assembly::role::tests::test_every_working_role_prompt_states_the_in_session_capabilities`
/// proves the marker expands — but neither can see the gap this cell exists
/// for, which is capability text that is present in the repository and absent
/// from what the agent was told. Read off the LLM API Proxy's capture, so "the
/// agent was told" is asserted from the request the agent *sent* rather than
/// from a file on disk.
///
/// `implementation` rather than `reviewer`, deliberately: it is the role whose
/// prompt this campaign measured as missing the capabilities in the first
/// place, and using the other role here means the two cells in this file are
/// not two readings of one launch.
///
/// @tag ah-cli
/// @tag cli
/// @tag e2e
#[tokio::test]
async fn test_the_capability_fragment_reaches_a_launched_session_as_its_system_prompt() -> Result<()>
{
    init_logging();
    if which::which("claude").is_err() {
        bail!(
            "`claude` is not installed, and this cell's whole claim is about the request a \
             real agent sends; it cannot be satisfied by a stand-in"
        );
    }
    let root = TempDir::new()?;
    let requests = drive_launch(root.path(), "capability-fragment", Some("implementation")).await?;
    assert!(
        !requests.is_empty(),
        "no upstream request was captured, so there is nothing to read the system prompt out of"
    );
    let system = joined_system_prompts(&requests);
    assert!(
        !system.is_empty(),
        "the captured requests carry no system surface, so an absence below would prove nothing"
    );
    assert!(
        system.contains(CAPABILITY_COMMAND),
        "the launched session was never told it can fork itself: {CAPABILITY_COMMAND:?} is in \
         the shared fragment and not in what the agent sent upstream"
    );
    assert!(
        system.contains(CAPABILITY_NEIGHBOUR),
        "only one phrase of the fragment arrived, which a coincidence could explain; \
         {CAPABILITY_NEIGHBOUR:?} is from the same fragment and must be there too"
    );
    // And the include marker itself must NOT be there: a prompt delivered with
    // the marker unexpanded is the failure mode the expansion refuses, and it
    // would otherwise satisfy a naive "the role prompt arrived" assertion.
    assert!(
        !system.contains("ah-lib:include"),
        "an unexpanded include marker reached the agent, which means it was handed a prompt \
         with the section cut out of it"
    );
    Ok(())
}
