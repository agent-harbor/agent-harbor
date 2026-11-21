// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Manager's full loop, end to end, on the native TUI path (milestone M15
//! of `milestones/2026-10-14-Inbox-Prioritization.milestones.org`;
//! `specs/Manager-Agent.md` § Mechanism selection follows the session UI
//! style, § The evaluation scheduler, § How a decision is delivered).
//!
//! A real Claude Code leaf runs as an interactive native TUI session of the
//! in-process REST server. It ends its turn, and the server's inbox lists
//! the ended turn. The server's evaluation scheduler hands it to the
//! installed Manager. In the default (native) UI style, that Manager is real
//! Claude Code on the proxy-fed baseline (`FM-AREQ36`):
//! - the baseline S is started with `--session-id S`;
//! - S is fed through the capture proxy's feed stage;
//! - the evaluation is a native TUI `claude --resume S --fork-session`.
//!
//! The Manager's decision is delivered back into the leaf, typed into its
//! terminal, and the leaf runs its second turn.
//!
//! The same case runs again in the `ah` UI style, where the Manager is the
//! long-lived ACP host on claude-code-acp (`FM-AREQ37`). The leaf stays a
//! native TUI session in both runs.
//!
//! Case 1 is an ended turn, continued. The cases of a blocking question and a
//! permission request are not here yet:
//! - a task-launched session, the only kind that carries the Manager's
//!   consent (`manager.autoAnswer`), is single-turn;
//! - a direct session, which is interactive, cannot carry that consent.
//!
//! See `issues/2026-11-18-a-task-launched-acp-leaf-cannot-be-continued-or-have-its-questions-answered-by-the-manager.org`.
//!
//! One scenario scripts both sides
//! (`scenarios/manager/manager-full-loop-native-continue.yaml`): the leaf's
//! turns and the Manager fork's turn, routed by what each request says.
//!
//! Stand-ins, and why each is needed:
//! - The LLM is the scenario mock. No test calls a real provider, and the API
//!   key is a placeholder the mock ignores.
//! - The server's cache-warmth clock is a `ManualWarmthClock`, the server's
//!   injectable clock. The scheduler's first evaluation of an ended turn falls
//!   at its acting point, about 54 minutes in by default, so the test moves
//!   the clock there instead of waiting.
//!
//! Everything else is real: the server, its executor and recorder, the
//! capture proxy with its feed stage, the evaluation scheduler, the Manager's
//! mechanism, and both Claude Code processes.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use acp_client_runs_scenario::RestTaskHarnessBuilder;
use acp_client_runs_scenario::agent_fork_harness::require_binary;
use acp_client_runs_scenario::agent_types::AgentType;
use acp_client_runs_scenario::orchestrator::TestOrchestrator;
use acp_client_runs_scenario::workspace_binaries::{resolve_or_build_binary, workspace_root};
use ah_core::agent_selection::ManagerAgentChoice;
use ah_domain_types::{AgentSoftware, AgentUiStyle};
use ah_manager_agent::seed::JournalWindow;
use ah_manager_agent::spawn::ManagerContextSource;
use ah_rest_server::cache_warmth::ManualWarmthClock;
use ah_rest_server::manager_fresh_spawn::ManagerSpawnConfig;
use anyhow::{Context, Result, bail, ensure};
use chrono::{Duration as ChronoDuration, Utc};
use serde_json::{Value, json};

/// The model both sides run: a real Claude model id (the mock ignores it).
const MODEL: &str = "claude-sonnet-4-5";
/// What the leaf is asked to do; the scenario's `leaf` role matches it.
const LEAF_PROMPT: &str = "FULL-LOOP-LEAF-TASK";
/// The leaf's reply to its first turn.
const LEAF_TURN_1: &str = "FULL-LOOP-LEAF-TURN-1-DONE";
/// The Manager's instruction, which the leaf's second turn starts with.
const CONTINUE_MESSAGE: &str = "FULL-LOOP-CONTINUE-1";
/// The leaf's reply to its second turn: the loop closed.
const LEAF_TURN_2: &str = "FULL-LOOP-LEAF-TURN-2-DONE";
/// How long the leaf's first turn may take.
const TURN_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the Manager may take to evaluate and deliver, and the leaf to
/// run its second turn: the baseline's start and feeds, then the fork, each
/// a Claude Code start-up on a loaded host.
const LOOP_TIMEOUT: Duration = Duration::from_secs(900);
/// How long each cleanup step may take before the test gives up on it.
const CLEANUP_LIMIT: Duration = Duration::from_secs(60);
/// How often the server is polled.
const POLL: Duration = Duration::from_secs(2);
/// The Manager's session role label (`ah_rest_server::manager_session`).
const MANAGER_ROLE_LABEL: &str = "ah.manager.role";

fn scenario() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("scenarios/manager/manager-full-loop-native-continue.yaml")
}

fn path(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// A git repository holding the Manager's context: the seed's workspace
/// root. The default context paths are used. With no journal yet, the
/// baseline holds the role prompt and the workspace index only.
fn seed_workspace(root: &Path) -> Result<()> {
    std::fs::create_dir_all(root.join(".ah"))?;
    std::fs::write(
        root.join(".ah/workspace-index.md"),
        "# Workspace index\n\nThe full-loop test's workspace.\n",
    )?;
    for args in [
        &["init", "-q", "-b", "latest"][..],
        &["add", "-A"],
        &["commit", "-q", "-m", "seed"],
    ] {
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args([
                "-c",
                "user.name=Manager Test",
                "-c",
                "user.email=manager@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .status()
            .context("run git")?;
        ensure!(status.success(), "git {args:?} failed");
    }
    Ok(())
}

/// A client whose every request is bounded, so a server that stops
/// answering fails the test with the step it was on, never hangs it.
fn http() -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build the HTTP client")
}

/// The test's own log (`progress.log` in the run's directory): each step and
/// what the server answered, so a failure can be read without rerunning.
struct Progress {
    path: PathBuf,
}

impl Progress {
    fn record(&self, line: impl AsRef<str>) {
        use std::io::Write;
        if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&self.path)
        {
            let _ = writeln!(file, "{} {}", Utc::now().to_rfc3339(), line.as_ref());
        }
    }
}

/// GET `path` on the server, as text.
async fn get_text(base_url: &str, path: &str) -> Result<String> {
    http()?
        .get(format!("{base_url}{path}"))
        .send()
        .await
        .with_context(|| format!("GET {path}"))?
        .text()
        .await
        .with_context(|| format!("read GET {path}"))
}

/// The server's sessions, as the session list returns them.
async fn sessions(base_url: &str) -> Result<Vec<Value>> {
    let list: Value =
        serde_json::from_str(&get_text(base_url, "/api/v1/sessions?perPage=200").await?)
            .context("the session list is JSON")?;
    Ok(list["items"]
        .as_array()
        .or_else(|| list["sessions"].as_array())
        .or_else(|| list.as_array())
        .cloned()
        .unwrap_or_default())
}

/// The mock's request log: its records, one JSON value each (the log is
/// pretty-printed, so a record spans many lines). A record still being
/// written ends the read.
fn mock_records(request_log: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(request_log).unwrap_or_default();
    serde_json::Deserializer::from_str(&text)
        .into_iter::<Value>()
        .map_while(Result::ok)
        .collect()
}

/// The text a streamed (SSE) Messages response carried: the `text_delta`s
/// of its `content_block_delta` events, joined, as the agent assembles them
/// (<https://docs.anthropic.com/en/api/messages-streaming>). A scripted reply
/// arrives in several deltas, so a marker can span two of them.
fn streamed_text(sse: &str) -> String {
    sse.lines()
        .filter_map(|line| line.strip_prefix("data: "))
        .filter_map(|data| serde_json::from_str::<Value>(data).ok())
        .filter_map(|event| event["delta"]["text"].as_str().map(str::to_string))
        .collect()
}

/// Whether the mock served a response whose text carries `text`: the
/// scenario's scripted reply was played, so the agent received it.
fn mock_served(request_log: &Path, text: &str) -> bool {
    mock_records(request_log).iter().any(|record| {
        record["type"] == "response"
            && record["sse_data"].as_str().is_some_and(|sse| streamed_text(sse).contains(text))
    })
}

/// Whether a request that is not the Manager's (no heartbeat decision in it)
/// carried `text`: the leaf sent it to the model.
fn leaf_sent(request_log: &Path, text: &str) -> bool {
    mock_records(request_log).iter().any(|record| {
        let body = record["body"].to_string();
        record["type"] != "response" && !body.contains("Heartbeat Decision") && body.contains(text)
    })
}

/// Poll `check` until it holds or `limit` passes; each poll and the outcome
/// go to `progress` as `step`.
async fn wait_until<F, Fut>(
    step: &str,
    limit: Duration,
    progress: &Progress,
    mut check: F,
) -> Result<()>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<bool>>,
{
    progress.record(format!("waiting: {step}"));
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        match check().await {
            Ok(true) => {
                progress.record(format!("done: {step}"));
                return Ok(());
            }
            Ok(false) => {}
            Err(error) => progress.record(format!("poll error ({step}): {error:#}")),
        }
        if tokio::time::Instant::now() >= deadline {
            progress.record(format!("timed out: {step}"));
            bail!(
                "{step}: not within {limit:?} (see {})",
                progress.path.display()
            );
        }
        tokio::time::sleep(POLL).await;
    }
}

/// How the server makes the Manager's sessions (`specs/Manager-Agent.md`
/// § Mechanism selection follows the session UI style).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagerUi {
    /// The default UI style: native TUI Claude Code on the proxy-fed
    /// baseline.
    Native,
    /// The `ah` UI style: the long-lived ACP host, running claude-code-acp.
    Acp,
}

/// Run `body` on a thread with the entrypoint stack, in a runtime whose
/// workers have it too.
///
/// The in-process server is built on this thread, and in an unoptimized
/// build its router's layer stack (`Server::build_app`) moves the whole
/// service by value through each layer: it overflows a test thread's default
/// 2 MiB stack
/// (`issues/2026-11-21-rest-task-harness-tests-overflow-their-stack-in-the-servers-router-layering.org`).
fn on_entrypoint_stack(ui: ManagerUi) -> Result<()> {
    ah_core::async_entrypoint::run_on_entrypoint_stack("manager-full-loop", move || {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .thread_stack_size(ah_core::async_entrypoint::ENTRYPOINT_STACK_BYTES)
            .enable_all()
            .build()
            .context("build the test's runtime")?
            .block_on(Box::pin(ended_turn_continued(ui)))
    })
    .context("start the test's thread")?
}

/// Case 1: the leaf ends its first turn, the native Manager continues it,
/// and the leaf runs its second turn with the Manager's instruction. The
/// Manager's sessions are the baseline's start, with its evaluation fork
/// nested under it as a sub-agent session (assumption A1, confirmed).
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#mechanism-selection-follows-the-session-ui-style
#[test]
fn an_ended_turn_is_continued_by_the_native_manager() -> Result<()> {
    on_entrypoint_stack(ManagerUi::Native)
}

/// Case 1 in the ACP mode: the same leaf, but the server's UI style is `ah`,
/// so the Manager is the long-lived ACP host on claude-code-acp. The host
/// holds the baseline in one process and forks it with `session/fork`. Its
/// Manager session and forks are recorded the same way, so the nesting is
/// asserted the same way.
///
/// @tag inbox-prioritization
/// @spec specs/Manager-Agent.md#the-long-lived-acp-agent-host
#[test]
#[ignore = "claude-code-acp refuses its capture proxy's CA: \
            issues/2026-11-21-the-acp-mode-managers-claude-code-acp-refuses-its-capture-proxys-ca.org"]
fn an_ended_turn_is_continued_by_the_acp_manager() -> Result<()> {
    on_entrypoint_stack(ManagerUi::Acp)
}

/// The body of both cases.
async fn ended_turn_continued(ui: ManagerUi) -> Result<()> {
    let claude = require_binary("claude")?;
    let acp_command = match ui {
        ManagerUi::Native => None,
        ManagerUi::Acp => Some(path(&require_binary("claude-code-acp")?)),
    };
    let proxy_bin = resolve_or_build_binary("llm-api-proxy").context("the llm-api-proxy binary")?;
    let temp = tempfile::Builder::new().prefix("manager-full-loop-").tempdir()?;
    let dir = temp.path().to_path_buf();
    let progress = Progress {
        path: dir.join("progress.log"),
    };
    // The in-process server's own log, at debug for the Manager's modules.
    let server_log = std::fs::File::create(dir.join("server.log"))?;
    let _ = tracing_subscriber::fmt()
        .with_writer(std::sync::Mutex::new(server_log))
        .with_ansi(false)
        .with_env_filter(tracing_subscriber::EnvFilter::new(
            "info,ah_rest_server::evaluation_scheduler=debug,ah_rest_server::manager_session=debug,\
             ah_rest_server::manager_proxy_fed=debug,ah_rest_server::manager_fresh_spawn=debug,\
             ah_rest_server::executor=debug,ah_rest_server::session_delivery=debug",
        ))
        .try_init();
    let leaf_workspace = dir.join("leaf");
    std::fs::create_dir_all(&leaf_workspace)?;
    std::fs::write(leaf_workspace.join("README.md"), "full loop\n")?;
    let seed_root = dir.join("seed");
    seed_workspace(&seed_root)?;
    let home = dir.join("home");
    std::fs::create_dir_all(home.join(".config"))?;
    std::fs::create_dir_all(home.join(".local/share"))?;

    let mut orchestrator = TestOrchestrator::new()
        .with_working_dir(&leaf_workspace)
        .with_spawn_timeout(Duration::from_secs(30))
        .with_health_check_timeout(Duration::from_secs(10));
    let request_log = dir.join("llm-api-proxy-requests.jsonl");
    let proxy = orchestrator
        .spawn_proxy_for_agent_with_options(
            scenario(),
            0,
            AgentType::ClaudeCode,
            None,
            Some(&request_log),
        )
        .await
        .context("spawn the LLM API Proxy")?;
    let backend = format!("http://127.0.0.1:{}", proxy.port());
    drop(proxy);

    // Both sides go through the capture proxy: the Manager's feed stage runs
    // in it. Each launch keeps its own capture directory, the default
    // (`ah_domain_types::capture_dir::session_out_dir`), which the server
    // resolves to read a feed's ledger back. Sharing one directory between
    // launches is wrong: each capture wrapper writes its own fresh CA to the
    // directory's `ca.pem`, so a later launch replaces the CA an earlier,
    // still-running one (the leaf) trusts, and the leaf's next connection
    // fails its TLS handshake ("self-signed certificate").

    // A test run from inside a Claude Code session inherits its child-session
    // marker, and a Claude Code that inherits it saves no transcript ("Transcript
    // saving is off — inherited CLAUDE_CODE_CHILD_SESSION marker"): neither the
    // leaf's nor the Manager's transcript would exist for the recorders to
    // follow. Every agent this server starts inherits this process's
    // environment, so it is removed here.
    // SAFETY: set before the server starts, and only this test's process
    // reads it.
    unsafe { std::env::remove_var("CLAUDE_CODE_CHILD_SESSION") };
    let mut env = vec![
        ("HOME".to_string(), path(&home)),
        ("XDG_CONFIG_HOME".to_string(), path(&home.join(".config"))),
        (
            "XDG_DATA_HOME".to_string(),
            path(&home.join(".local/share")),
        ),
        ("AH_CLAUDE_BINARY".to_string(), path(&claude)),
        (
            "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC".to_string(),
            "1".to_string(),
        ),
        // A placeholder the mock ignores. It must be `test-key-main_agent`: the
        // mock takes any other `test-key-<x>` as role `x`, ahead of the
        // scenario's prompt-routed roles, and the leaf and the Manager share
        // one key, so only what a request says tells them apart.
        (
            "ANTHROPIC_API_KEY".to_string(),
            "test-key-main_agent".to_string(),
        ),
        ("AH_REQUEST_CAPTURE".to_string(), "required".to_string()),
        ("AH_REQUEST_CAPTURE_BACKEND".to_string(), backend.clone()),
        (
            "AH_REQUEST_CAPTURE_ROUTES".to_string(),
            format!("api.anthropic.com={backend},backend={backend}"),
        ),
        ("AH_LLM_API_PROXY_BIN".to_string(), path(&proxy_bin)),
        // The recorders' native session-file watcher at debug: whether it
        // follows each Claude transcript is what the Manager's reply reading
        // rests on.
        (
            "RUST_LOG".to_string(),
            "info,ah_agents::session_watchers=debug,ah_recorder::passthrough_recorder=debug,\
             ah_tui::passthrough_control_bridge=debug,ah_tui::recorder_control_link=debug"
                .to_string(),
        ),
    ];
    let node_shim = workspace_root().join("scripts").join("ah_node_connect_redirect.cjs");
    if node_shim.is_file() {
        env.push(("AH_NODE_CONNECT_SHIM_PATH".to_string(), path(&node_shim)));
    }

    let clock = Arc::new(ManualWarmthClock::new(Utc::now()));
    let seed = Arc::new(ManagerContextSource {
        root: seed_root.clone(),
        context: Default::default(),
        role_prompt: ah_lib_loader::AhLib::embedded()
            .agent_prompt("Manager-Agent")
            .context("the embedded Manager role prompt")?,
        window: JournalWindow::default(),
    });
    let manager_dir = dir.join("manager-run");
    let feed_state = dir.join("manager-feed");
    let mut builder = RestTaskHarnessBuilder::new_real_agent("claude")
        .agent_software(AgentSoftware::Claude)
        .model(MODEL)
        .working_dir(leaf_workspace.clone())
        .timeout(TURN_TIMEOUT)
        .prompt(LEAF_PROMPT)
        .log_dir(dir.join("logs"))
        .warmth_clock(clock.clone())
        // The recorders' state, the AHRs and Claude's transcripts, kept for
        // a failure.
        .preserve_ah_home()
        .server_config(move |config| {
            // The Manager on Claude Code: in the default UI style its native
            // TUI, in the `ah` style claude-code-acp under the ACP host.
            if let Some(command) = &acp_command {
                config.manager_agent_ui_style = AgentUiStyle::Ah;
                config.manager_acp_command = Some(command.clone());
            }
            config.manager_agent = Some(Ok(ManagerAgentChoice {
                agent: AgentSoftware::Claude,
                model: Some(MODEL.to_string()),
            }));
            config.manager_spawn = Some(ManagerSpawnConfig {
                seed: seed.clone(),
                workdir: manager_dir.clone(),
                feed_state: feed_state.clone(),
            });
        });
    for (key, value) in &env {
        builder = builder.agent_env_override(key, value);
    }
    let mut harness = builder.build().await.context("build the REST harness")?;
    let base_url = harness.start_server_only().await.context("start the server")?;

    // The leaf's id once it exists, so the cleanup can stop it: an
    // interactive session never ends by itself, and the harness stops only
    // the session it launched.
    let leaf_id = std::sync::Mutex::new(None::<String>);
    let outcome: Result<()> = async {
        // The leaf: a direct session, interactive, so it outlives its turn
        // and takes the Manager's message as its next one. (A task's session
        // is single-turn.)
        let created: Value = http()?
            .post(format!("{base_url}/api/v1/sessions"))
            .json(&json!({
                "prompt": LEAF_PROMPT,
                "agent": {
                    "agent": {"software": "claude", "version": "latest"},
                    "model": MODEL,
                },
                "output": {"format": "text", "flavor": "native", "nonInteractive": false},
                "workspace_path": path(&leaf_workspace),
            }))
            .send()
            .await
            .context("create the leaf session")?
            .json()
            .await?;
        let leaf = created["session_id"]
            .as_str()
            .with_context(|| format!("the created session's id: {created}"))?
            .to_string();
        progress.record(format!("leaf session {leaf}"));
        *leaf_id.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(leaf.clone());

        wait_until(
            "the mock served the leaf's first turn",
            TURN_TIMEOUT,
            &progress,
            || {
                let log = request_log.clone();
                async move { Ok(mock_served(&log, LEAF_TURN_1)) }
            },
        )
        .await?;
        // Moved only once the ended turn is an inbox item: an item first
        // seen after the move would be timed from the moved clock, and its
        // acting point would be another 54 minutes on.
        wait_until(
            "the leaf's ended turn is in the inbox",
            TURN_TIMEOUT,
            &progress,
            || {
                let (base_url, leaf) = (base_url.clone(), leaf.clone());
                async move { Ok(get_text(&base_url, "/api/v1/inbox").await?.contains(&leaf)) }
            },
        )
        .await?;

        // The scheduler's first evaluation of the ended turn is at its acting
        // point. The clock is moved there once and left, so the claim taken
        // when the evaluation starts does not lapse while the Manager runs.
        clock.set(Utc::now() + ChronoDuration::minutes(55));
        progress.record("clock moved 55 minutes on");

        wait_until(
            "the leaf sent the Manager's message",
            LOOP_TIMEOUT,
            &progress,
            || {
                let log = request_log.clone();
                async move { Ok(leaf_sent(&log, CONTINUE_MESSAGE)) }
            },
        )
        .await?;
        wait_until(
            "the mock served the leaf's second turn",
            TURN_TIMEOUT,
            &progress,
            || {
                let log = request_log.clone();
                async move { Ok(mock_served(&log, LEAF_TURN_2)) }
            },
        )
        .await?;

        // The Manager's sessions: the baseline's start is the Manager
        // session, and the evaluation is its sub-agent session.
        let all = sessions(&base_url).await?;
        let role = |session: &Value| {
            session["task"]["labels"][MANAGER_ROLE_LABEL].as_str().map(str::to_string)
        };
        let starts: Vec<&Value> = all
            .iter()
            .filter(|session| {
                role(session).as_deref() == Some("feed")
                    && session["parentSessionIds"].as_array().is_none_or(Vec::is_empty)
            })
            .collect();
        ensure!(
            starts.len() == 1,
            "one Manager session (the start): {all:#?}"
        );
        let start = starts[0]["id"].as_str().context("the start's id")?;
        let evaluations: Vec<&Value> = all
            .iter()
            .filter(|session| role(session).as_deref() == Some("evaluation"))
            .collect();
        ensure!(!evaluations.is_empty(), "an evaluation session: {all:#?}");
        for evaluation in evaluations {
            ensure!(
                evaluation["parentSessionIds"]
                    .as_array()
                    .is_some_and(|parents| parents.iter().any(|parent| parent == start)),
                "the evaluation is a sub-agent session of the Manager session: {evaluation:#}"
            );
        }
        Ok(())
    }
    .await;
    if outcome.is_err() {
        // The server's view at the failure, for reading without a rerun.
        let leaf = leaf_id.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let mut snapshots = vec![
            ("inbox.json", "/api/v1/inbox".to_string()),
            ("sessions.json", "/api/v1/sessions?perPage=200".to_string()),
            ("manager-status.json", "/api/v1/manager/status".to_string()),
        ];
        if let Some(leaf) = leaf {
            snapshots.push((
                "leaf-history.json",
                format!("/api/v1/sessions/{leaf}/events/history?limit=1000"),
            ));
        }
        for (file, path) in snapshots {
            let text = get_text(&base_url, &path)
                .await
                .unwrap_or_else(|error| format!("GET {path} failed: {error:#}"));
            let _ = std::fs::write(dir.join(file), text);
        }
    }
    let leaf = leaf_id.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    if let (Some(leaf), Some(client)) = (leaf, harness.rest_client()) {
        let _ = tokio::time::timeout(
            CLEANUP_LIMIT,
            client.stop_session(&leaf, Some("test cleanup")),
        )
        .await;
    }
    let _ = tokio::time::timeout(CLEANUP_LIMIT, harness.shutdown_runtime()).await;
    match outcome {
        Ok(()) => Ok(()),
        Err(error) => {
            // Keep the run's files for the failure.
            let kept = temp.keep();
            Err(error.context(format!("the run's files are in {}", kept.display())))
        }
    }
}
