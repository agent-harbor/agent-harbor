// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Cursor native-id resume arm of the native resume history matrix
//! (Agent Session Supervision M2, `specs/Agent-Session-Supervision.md` §7.3).
//!
//! `cursor-agent` creates a RECORDED session, then a newer DECOY session,
//! each one `--print` turn against its own mocked Cursor endpoint
//! (`llm-api-proxy test-server --agent-type cursor`). The recorded id is read
//! from Cursor's own chat store (`chats/<md5>/<id>/`, the registry's identity
//! discovery), and that id is resumed with the registry's rendered recipe
//! against a third, fresh mocked endpoint.
//!
//! The mocked endpoint is the repository's mocked LLM: it serves Cursor's
//! conversation state as Cursor's service does (it stores each turn's blobs in
//! cursor-agent's chat store over KV and sends a conversation checkpoint, then
//! on a resumed run reads the turns the run request names back over KV). The
//! resume endpoint holds no state of its own, so the prior turn can only reach
//! it from the conversation cursor-agent reloaded for the id it was given
//! (`specs/3rd-Party-Agents/Cursor-CLI.md` § Session continuation).

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::AgentSoftware;
use anyhow::{Context, Result};

use crate::agent_types::AgentType;
use crate::orchestrator::TestOrchestrator;
use crate::resume_cells::{MockLlmCredential, ResumeSettings};

/// The marker the recorded session's first turn carries.
pub const CURSOR_RECORDED_MARKER: &str = "NATIVE-ID-RECORDED-c5e1d8";
/// The marker of the decoy session created after it.
pub const CURSOR_DECOY_MARKER: &str = "NATIVE-ID-DECOY-3a9f72";
/// The words every prompt of the arm carries: the scenario
/// (`cursor_native_id_resume.yaml`) answers a request whose user message
/// contains them.
const SCENARIO_INPUT: &str = "Reply with one short sentence.";
/// The prompt of the resumed turn.
pub const CURSOR_RESUME_PROMPT: &str =
    "Continue from where you left off. Reply with one short sentence.";
/// The key of the mocked endpoint, the launch's only credential.
const MOCK_LLM_KEY: &str = "test-ahr-resume-key";
/// The longest any one cursor-agent launch may run.
const LAUNCH_LIMIT: Duration = Duration::from_secs(120);

/// What the Cursor native-id arm resumed.
#[derive(Debug, Clone)]
pub struct CursorNativeIdResume {
    /// The id cursor-agent recorded for the session it created.
    pub native_id: String,
    /// The resume argv (after the program).
    pub argv: Vec<String>,
}

/// Create a recorded and a decoy Cursor session against the mocked endpoint,
/// discover the recorded id from Cursor's store and resume exactly that id
/// with the registry's recipe; see the module documentation. Writes
/// `key=value` lines into `report`.
///
/// # Errors
///
/// A launch fails or outlives `budget`, a launch does not create exactly one
/// chat, or the first resumed request does not carry the recorded session's
/// turn (or carries the decoy's).
pub async fn cursor_native_id_resume(
    executable: &Path,
    report: &mut String,
    budget: Duration,
) -> Result<CursorNativeIdResume> {
    let started = Instant::now();
    let dir = tempfile::tempdir()?;
    let home = dir.path().join("home");
    let project = dir.path().join("project");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&project)?;
    init_git_repo(&project)?;
    let project = dunce::canonicalize(&project).unwrap_or(project);
    write_cursor_cli_config(&home)?;
    let scenario = scenario_path();
    anyhow::ensure!(
        scenario.exists(),
        "scenario {} is missing",
        scenario.display()
    );
    let model = ah_domain_types::model_defaults::provider_model("cursor");
    let stores = chat_store_roots(&home);
    let _ = writeln!(report, "cursor_model={model}");

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(dir.path())
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let outcome = async {
        // One mocked endpoint per launch, each with its own request log, so
        // the resumed launch's first request is unambiguous and the resume
        // endpoint holds nothing from the sessions it resumes.
        let mut ids = Vec::new();
        for (marker, phase) in [
            (CURSOR_RECORDED_MARKER, "recorded"),
            (CURSOR_DECOY_MARKER, "decoy"),
        ] {
            let log = dir.path().join(format!("requests-{phase}.jsonl"));
            let proxy = orchestrator
                .spawn_proxy_for_agent_with_options(
                    &scenario,
                    0,
                    AgentType::Cursor,
                    None,
                    Some(&log),
                )
                .await?;
            let endpoint = format!("http://127.0.0.1:{}", proxy.port());
            let before = chats(&stores);
            let mut cmd = tokio::process::Command::new(executable);
            cmd.arg("--model").arg(&model);
            print_turn_args(&mut cmd, &endpoint);
            cmd.arg(format!("{marker}: {SCENARIO_INPUT}"));
            cursor_mock_env(&mut cmd, &home);
            cmd.env("CURSOR_API_KEY", MOCK_LLM_KEY);
            ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
            let limit = remaining(started, budget)?.min(LAUNCH_LIMIT);
            let ran = run_cursor_to_exit(cmd, phase, limit, report).await;
            let _ = proxy.kill().await;
            ran?;
            anyhow::ensure!(
                logged_request_payloads(&log).iter().any(|request| request.contains(marker)),
                "the {phase} session's turn never reached the mocked LLM"
            );
            let created: Vec<PathBuf> = chats(&stores).difference(&before).cloned().collect();
            anyhow::ensure!(
                created.len() == 1,
                "the {phase} launch created {created:?} under {stores:?}, not exactly one chat"
            );
            let chat = &created[0];
            let _ = writeln!(
                report,
                "cursor_{phase}_chat={}\ncursor_{phase}_has_conversation={}",
                chat.display(),
                has_conversation(chat)
            );
            let id = chat
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .context("chat directory has no name")?;
            ids.push(id);
        }
        let recorded_id = ids[0].clone();
        let _ = writeln!(report, "recorded_id={recorded_id}\ndecoy_id={}", ids[1]);

        let log = dir.path().join("requests-resume.jsonl");
        let proxy = orchestrator
            .spawn_proxy_for_agent_with_options(&scenario, 0, AgentType::Cursor, None, Some(&log))
            .await?;
        let endpoint = format!("http://127.0.0.1:{}", proxy.port());
        // The registry's recipe (model, the recorded id, the credential
        // reference), then cursor-agent's one-turn `--print` flags, the mocked
        // endpoint and the prompt.
        let rendered = crate::resume_cells::render_resume_launch(
            AgentSoftware::CursorCli,
            &recorded_id,
            &project,
            &ResumeSettings {
                model: Some(model.clone()),
                ..Default::default()
            },
            &MockLlmCredential::new(AgentSoftware::CursorCli, MOCK_LLM_KEY),
        )
        .map_err(|error| anyhow::anyhow!("render CursorCli's registry resume recipe: {error}"))?;
        let mut cmd = tokio::process::Command::new(executable);
        cursor_mock_env(&mut cmd, &home);
        apply_rendered_launch(&mut cmd, &rendered);
        print_turn_args(&mut cmd, &endpoint);
        cmd.arg(CURSOR_RESUME_PROMPT);
        ah_core::child_working_dir::set_tokio_child_working_dir(&mut cmd, &project);
        let argv = resumes_exact_id(&cmd, &recorded_id)?;
        let limit = remaining(started, budget)?.min(LAUNCH_LIMIT);
        let ran = run_cursor_to_exit(cmd, "resumed", limit, report).await;
        let _ = proxy.kill().await;
        ran?;
        let requests = logged_request_payloads(&log);
        let _ = writeln!(report, "resumed_requests={}", requests.len());
        // The first request of the resumed turn: the first that carries its
        // prompt.
        let first = requests
            .iter()
            .find(|request| request.contains(CURSOR_RESUME_PROMPT))
            .with_context(|| {
                format!(
                    "no resumed request reached the mocked LLM ({} logged)",
                    requests.len()
                )
            })?;
        anyhow::ensure!(
            first.contains(CURSOR_RECORDED_MARKER),
            "the first resumed request does not carry the recorded session's turn: {first}"
        );
        anyhow::ensure!(
            !first.contains(CURSOR_DECOY_MARKER),
            "the first resumed request carries the decoy session's turn: {first}"
        );
        anyhow::ensure!(
            first.contains("\"role\":\"assistant\"") && first.contains("\"role\":\"user\""),
            "the first resumed request has no prior conversation: {first}"
        );
        let _ = writeln!(
            report,
            "resume=the first resumed request carried the recorded session's turn, not the decoy's"
        );
        Ok(CursorNativeIdResume {
            native_id: recorded_id,
            argv,
        })
    }
    .await;
    orchestrator.cleanup().await?;
    outcome
}

/// `tests/scenarios/session/cursor_native_id_resume.yaml`.
fn scenario_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../..")
        .join("tests/scenarios/session/cursor_native_id_resume.yaml")
}

/// The time left of `budget` since `started`.
fn remaining(started: Instant, budget: Duration) -> Result<Duration> {
    budget
        .checked_sub(started.elapsed())
        .filter(|left| !left.is_zero())
        .with_context(|| format!("Cursor native-id resume exhausted its {budget:?} budget"))
}

/// cursor-agent's one-turn flags and the mocked endpoint: `--print` (one
/// turn, then exit), `--trust` (the workspace), JSON output, every service
/// endpoint at the mock, and HTTP/1.1 (the mock serves no HTTP/2).
fn print_turn_args(cmd: &mut tokio::process::Command, endpoint: &str) {
    cmd.arg("--print")
        .arg("--trust")
        .arg("--output-format")
        .arg("json")
        .arg("--endpoint")
        .arg(endpoint)
        .arg("--agent-endpoint")
        .arg(endpoint)
        .arg("--repo-endpoint")
        .arg(endpoint)
        .arg("--http-version")
        .arg("1.1");
}

/// cursor-agent's environment against the mocked endpoint: an isolated home
/// (its chat store is `$XDG_CONFIG_HOME/cursor/chats` on Linux and
/// `~/.cursor/chats` on macOS) and the in-memory credential store, so the key
/// exchanged at the mock never reaches a keychain.
fn cursor_mock_env(cmd: &mut tokio::process::Command, home: &Path) {
    cmd.env("HOME", home)
        .env("USERPROFILE", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("AGENT_CLI_CREDENTIAL_STORE", "memory")
        .env("NO_OPEN_BROWSER", "1")
        .env_remove("CURSOR_AUTH_TOKEN")
        .env_remove("CURSOR_API_KEY")
        .env_remove("NODE_OPTIONS")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
}

/// cursor-agent's CLI config in both places it reads it: the agent stream
/// over HTTP/1.1 (`network.useHttp1ForAgent`).
fn write_cursor_cli_config(home: &Path) -> Result<()> {
    let config = serde_json::json!({
        "version": 1,
        "permissions": { "allow": [], "deny": [] },
        "network": { "useHttp1ForAgent": true },
    })
    .to_string();
    for dir in [home.join(".cursor"), home.join(".config").join("cursor")] {
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("cli-config.json"), &config)?;
    }
    Ok(())
}

/// The roots of cursor-agent's chat store under `home`.
fn chat_store_roots(home: &Path) -> Vec<PathBuf> {
    vec![
        home.join(".config").join("cursor").join("chats"),
        home.join(".cursor").join("chats"),
    ]
}

/// Every chat directory (`<root>/<md5>/<id>`) under `roots`.
fn chats(roots: &[PathBuf]) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    for root in roots {
        let Ok(workspaces) = std::fs::read_dir(root) else {
            continue;
        };
        for workspace in workspaces.flatten() {
            let Ok(entries) = std::fs::read_dir(workspace.path()) else {
                continue;
            };
            out.extend(entries.flatten().map(|entry| entry.path()).filter(|path| path.is_dir()));
        }
    }
    out
}

/// `hasConversation` of the chat's `meta.json` (absent reads as false).
fn has_conversation(chat: &Path) -> bool {
    std::fs::read_to_string(chat.join("meta.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|meta| meta.get("hasConversation").and_then(serde_json::Value::as_bool))
        .unwrap_or(false)
}

/// Run one cursor-agent launch to its exit within `limit`, failing on a
/// non-zero exit with its output.
async fn run_cursor_to_exit(
    mut cmd: tokio::process::Command,
    what: &str,
    limit: Duration,
    report: &mut String,
) -> Result<()> {
    let output = tokio::time::timeout(limit, cmd.output())
        .await
        .with_context(|| format!("cursor-agent ({what}) did not exit within {limit:?}"))?
        .with_context(|| format!("spawn cursor-agent ({what})"))?;
    let _ = writeln!(
        report,
        "cursor_{what}_status={}\ncursor_{what}_stdout={}\ncursor_{what}_stderr={}",
        output.status,
        excerpt(&String::from_utf8_lossy(&output.stdout)),
        excerpt(&String::from_utf8_lossy(&output.stderr)),
    );
    anyhow::ensure!(
        output.status.success(),
        "cursor-agent ({what}) exited {}",
        output.status
    );
    Ok(())
}

/// At most the first 4000 bytes of `output`, on one line.
fn excerpt(output: &str) -> String {
    const MAX_BYTES: usize = 4_000;
    let mut end = output.len().min(MAX_BYTES);
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    output[..end].replace('\n', "\\n")
}

/// Append a rendered launch's argv and environment to `cmd`.
fn apply_rendered_launch(
    cmd: &mut tokio::process::Command,
    launch: &ah_recovery_capability::StructuredLaunch,
) {
    cmd.args(&launch.argv);
    for (name, value) in &launch.env {
        match value {
            ah_recovery_capability::RenderedEnvValue::Plain(value) => cmd.env(name, value),
            ah_recovery_capability::RenderedEnvValue::Secret(secret) => {
                cmd.env(name, secret.expose())
            }
        };
    }
}

/// The argv of `cmd` (after the program), checked to resume exactly
/// `native_id`: it carries the registry's selection words for it, contiguous
/// and in order, and names the id nowhere else.
fn resumes_exact_id(cmd: &tokio::process::Command, native_id: &str) -> Result<Vec<String>> {
    let selection =
        crate::resume_cells::launcher_selection_args(AgentSoftware::CursorCli, native_id)
            .map_err(|error| anyhow::anyhow!("render CursorCli's registry recipe: {error}"))?;
    let words: Vec<String> = cmd
        .as_std()
        .get_args()
        .map(|word| word.to_string_lossy().into_owned())
        .collect();
    anyhow::ensure!(
        !selection.is_empty()
            && words.windows(selection.len()).any(|window| window == selection.as_slice()),
        "CursorCli argv {words:?} does not carry the registry's selection {selection:?}"
    );
    anyhow::ensure!(
        words.iter().filter(|word| word.contains(native_id)).count() == 1,
        "CursorCli argv {words:?} does not name {native_id} exactly once"
    );
    Ok(words)
}

/// Every request payload the mocked endpoint logged at `log_path`, serialized.
fn logged_request_payloads(log_path: &Path) -> Vec<String> {
    let Ok(content) = std::fs::read_to_string(log_path) else {
        return Vec::new();
    };
    serde_json::Deserializer::from_str(&content)
        .into_iter::<serde_json::Value>()
        .flatten()
        .filter(|value| value.get("type").and_then(serde_json::Value::as_str) == Some("request"))
        .filter_map(|value| {
            value
                .get("request")
                .or_else(|| value.get("payload"))
                .or_else(|| value.get("body"))
                .and_then(|payload| serde_json::to_string(payload).ok())
        })
        .collect()
}

/// `git init` a minimal repository with one empty commit in `dir`.
fn init_git_repo(dir: &Path) -> Result<()> {
    for args in [
        &["init", "-q", "--initial-branch=main"][..],
        &[
            "-c",
            "user.email=test@e2e.test",
            "-c",
            "user.name=E2E Test",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "init",
        ][..],
    ] {
        let status = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .stdin(std::process::Stdio::null())
            .status()
            .with_context(|| format!("run git {args:?}"))?;
        anyhow::ensure!(status.success(), "git {args:?} exited {status}");
    }
    Ok(())
}
