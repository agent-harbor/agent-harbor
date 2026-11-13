// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A resumed launch through the real `ah <agent>` launcher and the real agent
//! binary: the REST server's resumed launches (a dormant session's relaunch, a
//! session branch's child) run
//! `ah <agent> … --resume-session-file <seeded> <pending turn> -- <resume args>`
//! with the caller's own `HOME`, and the launcher carries the session the
//! session forker seeded in the fork's workspace into the agent home it runs
//! the agent with (`ah_agents::resumed_session`).
//!
//! Each cell seeds a fork of a two-turn conversation with the production
//! session writers, launches the agent's resume through `ah` in the default
//! `--home-isolation isolated` mode under a temporary `HOME` that holds the
//! fake credentials, and checks that
//!
//! - the launch got past the agent's authentication (its preflight did not
//!   refuse it, and the agent sent a model request with the fake credential),
//! - the agent ran in the AH-managed home under that `HOME`, not in the
//!   workspace, and
//! - its first model request carries the seeded history and then the pending
//!   turn.
//!
//! ## Mock
//!
//! The model endpoint is a local server that records every request and refuses
//! it (`400`), so no agent ever reaches a real provider and none needs a
//! scripted answer: what is under test is what the resumed agent sends. The
//! agent then exits with the refusal, which is expected.
//!
//! A seeded session file outside the launch's workspace is refused
//! (`a_seeded_session_file_outside_the_workspace_is_refused`).
//!
//! A cell whose agent binary is not installed is skipped, visibly (it prints
//! why and records the skip with `ci_skip_tracker`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_core::{
    AgentType, ObservedEvent, ObservedEventKind, ObservedEventTimeline, SessionMetadata,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use anyhow::{Context, Result, bail, ensure};
use launcher_commands_e2e::resolve_ah_bin;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// A seeded conversation and the turn its resumed launch delivers.
#[derive(Clone, Copy)]
struct Conversation {
    seed_turn: &'static str,
    seed_answer: &'static str,
    pending_turn: &'static str,
}

/// The conversation each cell checks.
const RESUMED: Conversation = Conversation {
    seed_turn: "SEED-TURN-ALPHA please remember the word heliotrope",
    seed_answer: "SEED-ANSWER-ALPHA remembered heliotrope",
    pending_turn: "PENDING-TURN-OMEGA which word did I ask you to remember",
};

/// Another session resumed first in the same HOME, so the checked one is
/// carried into an agent home already in use: one holding the agent's own
/// session store (goose's `sessions.db`, opencode's `opencode.db`) as the
/// agent created and migrated it, and another session in it.
const PRIMING: Conversation = Conversation {
    seed_turn: "PRIME-TURN-BETA please remember the word marigold",
    seed_answer: "PRIME-ANSWER-BETA remembered marigold",
    pending_turn: "PRIME-PENDING-GAMMA which word did I ask you to remember",
};

/// One request the mock received.
#[derive(Debug, Clone)]
struct Captured {
    path: String,
    headers: String,
    body: String,
}

/// A model endpoint that records every request and refuses it.
struct RefusingMock {
    base_url: String,
    requests: Arc<Mutex<Vec<Captured>>>,
    task: tokio::task::JoinHandle<()>,
}

impl RefusingMock {
    async fn start() -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let base_url = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&requests);
        let task = tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let recorded = Arc::clone(&recorded);
                tokio::spawn(async move {
                    let _ = serve(stream, recorded).await;
                });
            }
        });
        Ok(Self {
            base_url,
            requests,
            task,
        })
    }

    fn requests(&self) -> Vec<Captured> {
        self.requests.lock().expect("mock lock").clone()
    }
}

impl Drop for RefusingMock {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Read one HTTP/1.1 request (Content-Length or chunked body), record it, and
/// answer `400` with a provider-shaped error body.
async fn serve(
    mut stream: tokio::net::TcpStream,
    recorded: Arc<Mutex<Vec<Captured>>>,
) -> Result<()> {
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0u8; 8192];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
            break end + 4;
        }
    };
    let headers = String::from_utf8_lossy(&buffer[..header_end]).into_owned();
    let lower = headers.to_ascii_lowercase();
    let mut body = buffer[header_end..].to_vec();
    if let Some(length) = lower
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
    {
        while body.len() < length {
            let mut chunk = [0u8; 8192];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
        }
    } else if lower.contains("transfer-encoding: chunked") {
        while !body.windows(5).any(|window| window == b"0\r\n\r\n") {
            let mut chunk = [0u8; 8192];
            let read = stream.read(&mut chunk).await?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..read]);
        }
        body = dechunk(&body);
    }
    let path = headers.split_whitespace().nth(1).unwrap_or_default().to_string();
    recorded.lock().expect("mock lock").push(Captured {
        path,
        headers: headers.clone(),
        body: String::from_utf8_lossy(&body).into_owned(),
    });
    let reply = r#"{"type":"error","error":{"type":"invalid_request_error","code":400,"status":"INVALID_ARGUMENT","message":"refused by the launcher_resume_carry test mock"}}"#;
    let response = format!(
        "HTTP/1.1 400 Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\
         connection: close\r\n\r\n{reply}",
        reply.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

fn dechunk(body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = body;
    while let Some(line_end) = rest.windows(2).position(|window| window == b"\r\n") {
        let size = usize::from_str_radix(
            String::from_utf8_lossy(&rest[..line_end])
                .split(';')
                .next()
                .unwrap_or("0")
                .trim(),
            16,
        )
        .unwrap_or(0);
        rest = &rest[line_end + 2..];
        if size == 0 || rest.len() < size {
            break;
        }
        out.extend_from_slice(&rest[..size]);
        rest = rest.get(size + 2..).unwrap_or_default();
    }
    out
}

/// The forker branches no snapshot here: the brancher hands it the fork's
/// workspace directly, and this provider is never asked for anything.
struct UnusedProvider;

impl FsSnapshotProvider for UnusedProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }
    fn detect_capabilities(&self, _repo: &Path) -> ProviderCapabilities {
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 0,
            supports_cow_overlay: false,
            notes: vec![],
            metadata: HashMap::new(),
        }
    }
    fn prepare_writable_workspace(
        &self,
        _repo: &Path,
        _mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        Err(ah_fs_snapshots_traits::Error::provider("unused"))
    }
    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        _label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        Err(ah_fs_snapshots_traits::Error::provider("unused"))
    }
    fn mount_readonly(&self, _snap: &SnapshotRef) -> ah_fs_snapshots_traits::Result<PathBuf> {
        Err(ah_fs_snapshots_traits::Error::provider("unused"))
    }
    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        _mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        Err(ah_fs_snapshots_traits::Error::provider("unused"))
    }
    fn list_snapshots(
        &self,
        _directory: &Path,
    ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        Ok(Vec::new())
    }
    fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
        Ok(())
    }
}

/// Fork a two-turn conversation for `agent` into `workspace` with the
/// production writers and the queued pending turn.
async fn seed_fork(
    agent: AgentType,
    workspace: &Path,
    model: &str,
    provider: Option<&str>,
    conversation: Conversation,
) -> Result<ah_core::ForkedSession> {
    let exec_path = workspace.to_path_buf();
    let brancher: ah_core::session_forker::SessionWorkspaceBrancher = Arc::new(move |_, _| {
        let exec_path = exec_path.clone();
        Box::pin(async move {
            Ok(PreparedWorkspace {
                exec_path,
                working_copy: WorkingCopyMode::InPlace,
                provider: SnapshotProviderKind::AgentHarborFs,
                cleanup_token: "launcher-resume-carry".to_string(),
            })
        })
    });
    let forker =
        ah_agents::session_writer_registry::production_session_forker(Arc::new(UnusedProvider))
            .with_workspace_brancher(brancher);

    let mut metadata = SessionMetadata::new("parent-session".to_string(), workspace.to_path_buf())
        .with_model(model);
    metadata.provider = provider.map(str::to_string);
    let mut timeline = ObservedEventTimeline::new(agent.clone(), metadata);
    for (index, kind) in [
        ObservedEventKind::UserMessage {
            content: conversation.seed_turn.to_string(),
        },
        ObservedEventKind::AgentMessage {
            content: conversation.seed_answer.to_string(),
            is_thinking: false,
        },
    ]
    .into_iter()
    .enumerate()
    {
        timeline.push_event(ObservedEvent::new(
            format!("evt-{index}"),
            kind,
            1_000 + index as u64,
        ));
    }
    let snapshot = SnapshotRef {
        id: "launcher-resume-carry".to_string(),
        label: None,
        provider: SnapshotProviderKind::AgentHarborFs,
        meta: HashMap::new(),
    };
    let forked = forker
        .fork_session_with_messages(
            &snapshot,
            &timeline,
            timeline.len(),
            &[conversation.pending_turn.to_string()],
            agent,
        )
        .await
        .context("seed the fork")?;
    ensure!(forked.launch_config.resume_mode, "the fork resumes");
    ensure!(
        forked.launch_config.launch_prompt().as_deref() == Some(conversation.pending_turn),
        "the pending turn is the launch prompt"
    );
    Ok(forked)
}

/// What a cell runs.
struct Cell {
    /// `ah` launcher subcommand and the agent binary it needs.
    launcher: &'static str,
    binary: &'static str,
    agent: AgentType,
    model: &'static str,
    provider: Option<&'static str>,
    /// Launcher flags beyond the REST server's in-place ones, given the mock's
    /// base URL.
    flags: fn(&str) -> Vec<String>,
    /// Environment: the fake credential and the endpoint, given the mock's
    /// base URL.
    env: fn(&str) -> Vec<(&'static str, String)>,
    /// The credential the agent must present to the mock.
    credential: &'static str,
    /// The agent's session store in its AH-managed home, for an agent that
    /// keeps every session in one: the priming launch must leave it behind,
    /// so the checked session is imported into a store the agent made.
    store: Option<&'static str>,
    /// Files seeded under the test HOME before the first launch, as
    /// `(path relative to HOME, content)`.
    home_files: &'static [(&'static str, &'static str)],
}

fn skip(cell: &Cell, reason: &str) {
    let test = format!("launcher_resume_carry::{}", cell.launcher);
    tracing::warn!(test = %test, reason, "SKIPPED: the agent binary is not installed");
    ci_skip_tracker::record_skipped_test(&test, reason);
}

/// The environment `ah` runs with: a clean one under `home`, so nothing of the
/// developer's own agent or Agent Harbor state is read or written.
fn launch_env(home: &Path) -> Vec<(String, String)> {
    let mut env = vec![
        ("HOME".to_string(), home.to_string_lossy().into_owned()),
        (
            "USERPROFILE".to_string(),
            home.to_string_lossy().into_owned(),
        ),
        (
            "XDG_CONFIG_HOME".to_string(),
            home.join(".config").to_string_lossy().into_owned(),
        ),
        (
            "XDG_DATA_HOME".to_string(),
            home.join(".local/share").to_string_lossy().into_owned(),
        ),
        (
            "XDG_STATE_HOME".to_string(),
            home.join(".local/state").to_string_lossy().into_owned(),
        ),
        (
            "XDG_CACHE_HOME".to_string(),
            home.join(".cache").to_string_lossy().into_owned(),
        ),
        // The host-home path resolves the real user home through this
        // override, so even a misrouted host-home launch stays in the test.
        (
            "_AH_TEST_HOME".to_string(),
            home.to_string_lossy().into_owned(),
        ),
        ("NO_COLOR".to_string(), "1".to_string()),
        ("CI".to_string(), "1".to_string()),
    ];
    for key in ["PATH", "TMPDIR", "LANG", "USER", "LOGNAME", "SHELL", "TERM"] {
        if let Ok(value) = std::env::var(key) {
            env.push((key.to_string(), value));
        }
    }
    env
}

async fn run_cell(cell: Cell) -> Result<()> {
    if which::which(cell.binary).is_err() {
        skip(&cell, &format!("`{}` is not installed", cell.binary));
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let home = root.path().join("home");
    std::fs::create_dir_all(&home)?;
    for (relative, content) in cell.home_files {
        let path = home.join(relative);
        std::fs::create_dir_all(path.parent().context("seeded file parent")?)?;
        std::fs::write(path, content)?;
    }
    let mock = RefusingMock::start().await?;
    // Each session is a fork into its own workspace, as two branches are.
    resume_and_check(&cell, &mock, &home, &root.path().join("priming"), PRIMING).await?;
    if let Some(store) = cell.store {
        let store = home.join(".agent-harbor/agents").join(cell.launcher).join(store);
        ensure!(
            store.is_file(),
            "the priming launch left no session store at {}",
            store.display()
        );
    }
    resume_and_check(&cell, &mock, &home, &root.path().join("workspace"), RESUMED).await
}

/// Seed a fork of `conversation` in `workspace`, resume it through `ah` under
/// `home`, and check what the agent sent.
async fn resume_and_check(
    cell: &Cell,
    mock: &RefusingMock,
    home: &Path,
    workspace: &Path,
    conversation: Conversation,
) -> Result<()> {
    std::fs::create_dir_all(workspace)?;
    let git = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(workspace)
        .status()?;
    ensure!(git.success(), "git init");

    let forked = seed_fork(
        cell.agent.clone(),
        workspace,
        cell.model,
        cell.provider,
        conversation,
    )
    .await?;
    let config = &forked.launch_config;

    // The REST server's resumed launch (`AgentExecutor::get_agent_command` for
    // an in-place launcher, then `resumed_agent_cli_args`).
    let mut args: Vec<String> = vec![
        cell.launcher.to_string(),
        "--no-record".to_string(),
        "--no-sandbox".to_string(),
        "--working-copy".to_string(),
        "in-place".to_string(),
        conversation.pending_turn.to_string(),
        "--cwd".to_string(),
        workspace.to_string_lossy().into_owned(),
        "--non-interactive".to_string(),
    ];
    args.extend((cell.flags)(&mock.base_url));
    args.push("--resume-session-file".to_string());
    args.push(forked.session_file_path.to_string_lossy().into_owned());
    args.push("--".to_string());
    let mut native = config.to_cli_args().expect("the resume renders").into_iter();
    while let Some(arg) = native.next() {
        if arg == "--cwd" {
            let _ = native.next();
            continue;
        }
        args.push(arg);
    }

    let mut command = tokio::process::Command::new(resolve_ah_bin());
    command
        .args(&args)
        .env_clear()
        .envs(launch_env(home))
        .envs((cell.env)(&mock.base_url))
        .current_dir(workspace)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(240), command.output())
        .await
        .with_context(|| format!("`ah {}` did not finish: {args:?}", cell.launcher))??;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let requests = mock.requests();
    let diagnostics = || {
        format!(
            "args: {args:?}\nexit: {}\nstdout:\n{stdout}\nstderr:\n{stderr}\nrequests: {:#?}",
            output.status,
            requests
                .iter()
                .map(|request| (&request.path, request.body.len()))
                .collect::<Vec<_>>()
        )
    };

    ensure!(
        !stderr.contains("No Claude authentication found")
            && !stderr.contains("cannot resume the seeded session"),
        "the launch was refused before the agent ran\n{}",
        diagnostics()
    );
    let Some(resumed) =
        requests.iter().find(|request| request.body.contains(conversation.pending_turn))
    else {
        bail!(
            "the agent sent no model request with the pending turn\n{}",
            diagnostics()
        );
    };
    ensure!(
        resumed.headers.contains(cell.credential),
        "the model request does not carry the credential from the test HOME's environment\n{}",
        diagnostics()
    );
    let seed_turn = resumed.body.find(conversation.seed_turn);
    let seed_answer = resumed.body.find(conversation.seed_answer);
    let pending = resumed.body.find(conversation.pending_turn);
    ensure!(
        matches!((seed_turn, seed_answer, pending), (Some(a), Some(b), Some(c)) if a < b && b < c),
        "the resumed request does not carry the seeded history and then the pending turn \
         (positions {seed_turn:?} {seed_answer:?} {pending:?})\nbody: {}\n{}",
        resumed.body,
        diagnostics()
    );
    for other in [PRIMING, RESUMED] {
        if other.seed_turn != conversation.seed_turn {
            ensure!(
                !resumed.body.contains(other.seed_turn),
                "the resumed request carries another session's history\n{}",
                diagnostics()
            );
        }
    }
    let host_home = args.windows(2).any(|pair| pair == ["--home-isolation", "host"]);
    let agent_home = home.join(".agent-harbor").join("agents");
    ensure!(
        host_home != agent_home.is_dir(),
        "the agent did not run in the home its isolation mode gives it (host: {host_home})\n{}",
        diagnostics()
    );
    ensure!(
        !workspace.join(".agent-harbor").exists(),
        "the agent home was put in the workspace\n{}",
        diagnostics()
    );
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "claude",
        binary: "claude",
        agent: AgentType::ClaudeCode,
        model: "claude-sonnet-4-5",
        provider: None,
        flags: |_| Vec::new(),
        env: |base_url| {
            vec![
                ("ANTHROPIC_BASE_URL", base_url.to_string()),
                (
                    "ANTHROPIC_API_KEY",
                    "sk-ant-launcher-resume-carry".to_string(),
                ),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
                ("DISABLE_AUTOUPDATER", "1".to_string()),
            ]
        },
        credential: "sk-ant-launcher-resume-carry",
        store: None,
        home_files: &[],
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "codex",
        binary: "codex",
        agent: AgentType::Codex,
        model: "gpt-5.1-codex",
        provider: None,
        flags: |base_url| vec!["--llm-api".to_string(), format!("{base_url}/v1")],
        env: |_| vec![("OPENAI_API_KEY", "sk-launcher-resume-carry".to_string())],
        credential: "sk-launcher-resume-carry",
        store: None,
        home_files: &[],
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "gemini",
        binary: "gemini",
        agent: AgentType::Gemini,
        model: "gemini-2.5-pro",
        provider: None,
        flags: |_| Vec::new(),
        env: |base_url| {
            vec![
                ("GOOGLE_GEMINI_BASE_URL", base_url.to_string()),
                ("GEMINI_API_KEY", "gemini-launcher-resume-carry".to_string()),
            ]
        },
        credential: "gemini-launcher-resume-carry",
        store: None,
        home_files: &[],
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn opencode_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "opencode",
        binary: "opencode",
        agent: AgentType::OpenCode,
        model: "local-default",
        provider: Some("local"),
        flags: |base_url| vec!["--llm-api".to_string(), format!("{base_url}/v1")],
        env: |_| vec![("OPENAI_API_KEY", "sk-launcher-resume-carry".to_string())],
        credential: "sk-launcher-resume-carry",
        store: Some(".local/share/opencode/opencode.db"),
        home_files: &[],
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn goose_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "goose",
        binary: "goose",
        agent: AgentType::Goose,
        model: "gpt-4o-mini",
        provider: Some("openai"),
        flags: |base_url| vec!["--llm-api".to_string(), format!("{base_url}/v1")],
        env: |_| vec![("OPENAI_API_KEY", "sk-launcher-resume-carry".to_string())],
        credential: "sk-launcher-resume-carry",
        store: Some(".local/share/goose/sessions/sessions.db"),
        home_files: &[],
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn qwen_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "qwen",
        binary: "qwen",
        agent: AgentType::Qwen,
        model: "qwen3-coder-plus",
        provider: None,
        flags: |base_url| vec!["--llm-api".to_string(), format!("{base_url}/v1")],
        env: |_| vec![("OPENAI_API_KEY", "sk-launcher-resume-carry".to_string())],
        credential: "sk-launcher-resume-carry",
        store: None,
        home_files: &[],
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn grok_resumes_the_seeded_session_through_the_launcher() -> Result<()> {
    run_cell(Cell {
        launcher: "grok",
        binary: "grok",
        agent: AgentType::Grok,
        model: "grok-build",
        provider: None,
        // The session's model, which the launcher registers against the
        // endpoint: Grok refuses a prompt for a model it does not offer.
        flags: |base_url| {
            vec![
                "--llm-api".to_string(),
                format!("{base_url}/v1"),
                "--model".to_string(),
                "grok-build".to_string(),
            ]
        },
        env: |_| vec![("XAI_API_KEY", "xai-launcher-resume-carry".to_string())],
        credential: "xai-launcher-resume-carry",
        store: None,
        // The AH-managed GROK_HOME's configuration, which the launcher
        // extends: Grok must not update its installation from a test.
        home_files: &[(
            ".agent-harbor/agents/grok/.grok/config.toml",
            "[ui]\npermission_mode = \"always-approve\"\nauto_update = false\n\
             auto_update_checks = false\n\n[hints]\nproject_picker_disabled = true\n",
        )],
    })
    .await
}

/// `--home-isolation host`: the agent runs in the caller's own home (the test
/// HOME, which `_AH_TEST_HOME` makes the "real" one), and the seeded session
/// is carried there.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_resumes_the_seeded_session_in_the_host_home() -> Result<()> {
    run_cell(Cell {
        launcher: "claude",
        binary: "claude",
        agent: AgentType::ClaudeCode,
        model: "claude-sonnet-4-5",
        provider: None,
        flags: |_| vec!["--home-isolation".to_string(), "host".to_string()],
        env: |base_url| {
            vec![
                ("ANTHROPIC_BASE_URL", base_url.to_string()),
                (
                    "ANTHROPIC_API_KEY",
                    "sk-ant-launcher-resume-carry".to_string(),
                ),
                ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_string()),
                ("DISABLE_AUTOUPDATER", "1".to_string()),
            ]
        },
        credential: "sk-ant-launcher-resume-carry",
        store: None,
        home_files: &[],
    })
    .await
}

/// `--home-isolation host` for Codex: the rollout is carried into the
/// caller's own CODEX_HOME.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn codex_resumes_the_seeded_session_in_the_host_home() -> Result<()> {
    run_cell(Cell {
        launcher: "codex",
        binary: "codex",
        agent: AgentType::Codex,
        model: "gpt-5.1-codex",
        provider: None,
        flags: |base_url| {
            vec![
                "--home-isolation".to_string(),
                "host".to_string(),
                "--llm-api".to_string(),
                format!("{base_url}/v1"),
            ]
        },
        env: |_| vec![("OPENAI_API_KEY", "sk-launcher-resume-carry".to_string())],
        credential: "sk-launcher-resume-carry",
        store: None,
        home_files: &[],
    })
    .await
}

/// `--resume-session-file` is hidden but reachable by anyone who runs `ah`:
/// the launcher takes only a file inside the directory it launches in (the
/// fork's workspace), so neither a file outside it nor a symlink in it to a
/// file outside is copied into the agent home. The launch is refused before
/// the agent starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_seeded_session_file_outside_the_workspace_is_refused() -> Result<()> {
    if which::which("codex").is_err() {
        let test = "launcher_resume_carry::a_seeded_session_file_outside_the_workspace_is_refused";
        tracing::warn!(test, "SKIPPED: `codex` is not installed");
        ci_skip_tracker::record_skipped_test(test, "`codex` is not installed");
        return Ok(());
    }
    let root = tempfile::tempdir()?;
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    let outside = root.path().join("outside");
    for dir in [&home, &workspace, &outside] {
        std::fs::create_dir_all(dir)?;
    }
    let secret_name = "rollout-2026-10-18T07-05-09-0199f0a0-1111-7222-8333-444455556666.jsonl";
    let secret = outside.join(secret_name);
    std::fs::write(&secret, "{\"type\":\"session_meta\"}\n")?;
    // Only the Unix arm below adds a symlinked candidate.
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut candidates = vec![secret.clone()];
    #[cfg(unix)]
    {
        let link = workspace.join(".codex/sessions").join(secret_name);
        std::fs::create_dir_all(link.parent().context("link parent")?)?;
        std::os::unix::fs::symlink(&secret, &link)?;
        candidates.push(link);
    }

    for candidate in candidates {
        let output = tokio::process::Command::new(resolve_ah_bin())
            .args([
                "codex",
                "--no-record",
                "--no-sandbox",
                "--working-copy",
                "in-place",
                "the pending turn",
                "--cwd",
            ])
            .arg(&workspace)
            .args(["--non-interactive", "--llm-api", "http://127.0.0.1:9/v1"])
            .arg("--resume-session-file")
            .arg(&candidate)
            .args(["--", "resume", "0199f0a0-1111-7222-8333-444455556666"])
            .env_clear()
            .envs(launch_env(&home))
            .env("OPENAI_API_KEY", "sk-launcher-resume-carry")
            .current_dir(&workspace)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(Duration::from_secs(120), output)
            .await
            .context("`ah codex` did not finish")??;
        let stderr = String::from_utf8_lossy(&output.stderr);
        ensure!(
            !output.status.success()
                && stderr.contains("is not inside the launch's working directory"),
            "{} was not refused: exit {}\nstderr:\n{stderr}",
            candidate.display(),
            output.status
        );
        let copied = walk_files(&home)
            .into_iter()
            .find(|path| path.file_name().is_some_and(|name| name == secret_name));
        ensure!(copied.is_none(), "the file was carried to {copied:?}");
    }
    Ok(())
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return files;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => files.extend(walk_files(&path)),
            Ok(_) => files.push(path),
            Err(_) => {}
        }
    }
    files
}
