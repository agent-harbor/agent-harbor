// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! EP10 (`milestones/2026-10-06-Enabled-Practices.milestones.org`): a
//! persistent agent answers a question from a **short-lived fork** of itself
//! (`specs/Persistent-Agents.md`, How a fork is made).
//!
//! Every cell drives **real agent binaries** — Claude Code, Codex (its CLI and
//! its app-server), goose, codex-acp, claude-code-acp and opencode — against the
//! scenario LLM mock (`tests/scenarios/agent-fork/agent_fork.yaml`), and reads
//! what the agents actually sent off the proxy's request log. The mechanisms
//! under test are the production ones in `ah_agents::agent_fork` and
//! `ah_core::SessionForker::fork_session_in_place`.
//!
//! ## Mocks
//!
//! Only the LLM is scripted (the scenario mock, as everywhere in this crate).
//! One test double appears, in `e2e_agent_fork_reconstructed_in_parent_directory`:
//! [`RefusingSnapshotProvider`], a filesystem-snapshot provider that refuses
//! and counts every call. It is justified because the property under test is a
//! negative one, "the reconstructed fork restores no snapshot", and the only
//! way to observe that an object was not used is to hand over one that
//! records use. A real provider would need a snapshot-capable filesystem and
//! could only show that nothing *visible* changed.
//!
//! ## Determinism
//!
//! Parent and forks are concurrent conversations, so the scenario routes every
//! request by what it says (`FORK-QUESTION-<n>:`, `PARENT-EVENT`) or by the
//! proxy credential it arrives with, never by arrival order. Where a cell needs
//! two conversations to overlap, the scenario holds one role's responses for a
//! fixed time (`responseDelayMs`) and the cell waits for the *observed* request
//! before starting the other side, rather than sleeping.
//!
//! ## The matrix
//!
//! `e2e_agent_fork_reproduces_parent_prefix` writes the measured capability
//! matrix (JSON and Markdown) to `$AH_AGENT_FORK_MATRIX_OUT` when set, and to
//! the system temp directory otherwise, and logs the path. The expectations it
//! asserts are in [`EXPECTED`]; `specs/3rd-Party-Agents/Prompt-Caching.md`
//! records the same table. When an agent version changes, the cell fails and
//! names the row to re-measure, as that document's "Keeping This Current"
//! requires.

use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use acp_client_runs_scenario::agent_fork_harness::{
    CLAUDE_MODEL, CODEX_MODEL, Captured, ClaudeCli, CodexCli, ForkRun, PARENT_KEY, agent_version,
    first_asking, fork_key, last_asking, require_binary,
};
use acp_client_runs_scenario::agent_types::AgentType as HarnessAgent;
use ah_agents::ClaudeCodeSessionWriter;
use ah_agents::agent_fork::matrix::{
    CapabilityMatrix, CapabilityMatrixRow, PrefixReport, compare_fork_prefix,
};
use ah_agents::agent_fork::process::claude_latest_completed_turn;
use ah_agents::agent_fork::{
    AcpForkHost, AcpForkSupport, CodexAppServerHost, ForkIdentity, ForkMechanism, ParentRuntime,
    ProxySessionKey, SelectionError, ThreadForkOptions, select_fork_mechanism,
};
use ah_core::{
    AgentType, InPlaceForkTarget, ObservedEvent, ObservedEventKind, ObservedEventTimeline,
    SessionForker, SessionMetadata,
};
use ah_fs_snapshots_traits::{
    FsSnapshotProvider, PreparedWorkspace, ProviderCapabilities, SnapshotInfo,
    SnapshotProviderKind, SnapshotRef, WorkingCopyMode,
};
use ah_local_db::fork_sessions::{
    ShortLivedForkDetails, short_lived_fork_details, short_lived_fork_record,
};
use ah_local_db::session_parentage::SpawnParentage;
use ah_local_db::{Database, SessionRecord, SessionStore, TenantContext};
use anyhow::{Context, Result, bail, ensure};
use llm_api_proxy::mitm::codex_request_session_key;
use tracing::info;

/// Which `prompt_cache_key` a fork's first request carries, relative to the
/// parent's last request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CacheKey {
    /// Neither side sends one (Anthropic-format agents).
    NoneSent,
    /// Both send one, and the fork's is its own, not the parent's.
    ForksOwn,
}

impl CacheKey {
    fn of(report: &PrefixReport) -> Option<Self> {
        match (
            &report.parent_prompt_cache_key,
            &report.fork_prompt_cache_key,
        ) {
            (None, None) => Some(Self::NoneSent),
            (Some(parent), Some(fork)) if parent != fork => Some(Self::ForksOwn),
            _ => None,
        }
    }
}

/// One expected row of the fork capability matrix.
struct Expectation {
    agent: &'static str,
    version: &'static str,
    mechanism: &'static str,
    prefix_match: bool,
    cache_key: CacheKey,
}

/// The fork capability matrix this checkout expects, per agent version.
///
/// Measured 2026-10-11 against the dev shell's agents (the opencode row
/// re-measured on 1.17.9 2026-10-18, with the 1.14.31 result), and recorded in
/// `specs/3rd-Party-Agents/Prompt-Caching.md` (Measured Fork Matrix). Every row
/// is asserted as recorded: where `prefix_match` is `true` the fork must
/// reproduce the parent's prefix and then its last answer, where it is
/// `false` the fork must diverge, and the `prompt_cache_key` relation must be
/// `cache_key`. A recorded "diverges" or "fork's own key" is a claim the specs
/// rely on, so it is checked rather than merely logged.
const EXPECTED: &[Expectation] = &[
    Expectation {
        agent: "claude-code",
        version: "2.1.272",
        mechanism: "claude_resume_fork_session",
        prefix_match: true,
        cache_key: CacheKey::NoneSent,
    },
    Expectation {
        agent: "claude-code",
        version: "2.1.272",
        mechanism: "reconstruction",
        prefix_match: false,
        cache_key: CacheKey::NoneSent,
    },
    Expectation {
        agent: "codex",
        version: "0.154.0",
        mechanism: "codex_exec_fork_ephemeral",
        prefix_match: false,
        cache_key: CacheKey::ForksOwn,
    },
    Expectation {
        agent: "codex",
        version: "0.154.0",
        mechanism: "codex_exec_fork",
        prefix_match: true,
        cache_key: CacheKey::ForksOwn,
    },
    Expectation {
        agent: "codex",
        version: "0.154.0",
        mechanism: "codex_app_server_thread_fork_ephemeral",
        prefix_match: false,
        cache_key: CacheKey::ForksOwn,
    },
    Expectation {
        agent: "codex",
        version: "0.154.0",
        mechanism: "codex_app_server_thread_fork",
        prefix_match: true,
        cache_key: CacheKey::ForksOwn,
    },
    Expectation {
        agent: "goose",
        version: "1.50.1",
        mechanism: "acp_session_fork",
        prefix_match: true,
        cache_key: CacheKey::NoneSent,
    },
    Expectation {
        agent: "claude-code-acp",
        version: "0.52.0",
        mechanism: "acp_session_fork",
        prefix_match: true,
        cache_key: CacheKey::NoneSent,
    },
    // codex-acp serves no session/fork; its parent is forked by the Codex CLI
    // from the rollout codex-acp keeps (`fallback_fork_mechanism`). The
    // version is codex-acp's, from `agentInfo`.
    Expectation {
        agent: "codex-acp",
        version: "0.13.0",
        mechanism: "codex_exec_fork_ephemeral",
        prefix_match: false,
        cache_key: CacheKey::ForksOwn,
    },
    Expectation {
        agent: "opencode",
        version: "1.17.9",
        mechanism: "acp_session_fork",
        prefix_match: true,
        cache_key: CacheKey::NoneSent,
    },
];

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .with_test_writer()
        .try_init();
}

/// End a run: delete its directory on success, keep it and name it on failure.
async fn conclude<T>(run: ForkRun, result: Result<T>) -> Result<T> {
    match result {
        Ok(value) => {
            run.finish().await?;
            Ok(value)
        }
        Err(error) => {
            let kept = run.keep().await;
            Err(error.context(format!(
                "run directory (proxy request log, agent stderr) kept at {}",
                kept.display()
            )))
        }
    }
}

/// Wait until the proxy has seen a request matching `predicate`.
async fn await_request(
    run: &ForkRun,
    what: &str,
    predicate: impl Fn(&Captured) -> bool,
) -> Result<Captured> {
    let deadline = Instant::now() + Duration::from_secs(90);
    loop {
        if let Some(found) = run.captured()?.into_iter().find(|request| predicate(request)) {
            return Ok(found);
        }
        ensure!(Instant::now() < deadline, "the proxy never received {what}");
        // Polling a log file the proxy appends to; the condition, not the
        // interval, is what the caller waits for.
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[cfg(unix)]
fn process_is_gone(pid: Option<u32>) -> bool {
    let Some(pid) = pid else { return false };
    // Signal 0 checks for existence; ESRCH means no such process.
    matches!(
        nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid as i32), None),
        Err(nix::errno::Errno::ESRCH)
    )
}

/// Windows: a process that cannot be opened no longer exists; one that can is
/// gone once it has an exit code other than `STILL_ACTIVE`
/// (<https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-getexitcodeprocess>).
#[cfg(windows)]
fn process_is_gone(pid: Option<u32>) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
    use windows_sys::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };
    let Some(pid) = pid else { return false };
    // SAFETY: plain Win32 calls on a handle this function opens and closes.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return true;
        }
        let mut code = 0u32;
        let queried = GetExitCodeProcess(handle, &mut code) != 0;
        CloseHandle(handle);
        queried && code != STILL_ACTIVE as u32
    }
}

fn system_time(captured: &Captured) -> Result<SystemTime> {
    let at = captured.requested_at.context("request has no timestamp")?;
    Ok(SystemTime::from(at))
}

// ---------------------------------------------------------------------------
// Parents
// ---------------------------------------------------------------------------

/// A Claude Code CLI parent of two completed turns.
async fn claude_parent(run: &ForkRun) -> Result<(ClaudeCli, String)> {
    let claude = run.claude_cli()?;
    let session = uuid::Uuid::new_v4().to_string();
    ensure!(claude.turn(&session, true, "PARENT-TURN-1").await? == "PARENT-ANSWER-1");
    ensure!(claude.turn(&session, false, "PARENT-TURN-2").await? == "PARENT-ANSWER-2");
    Ok((claude, session))
}

/// A Codex CLI parent of two completed turns.
async fn codex_parent(run: &ForkRun) -> Result<(CodexCli, String)> {
    let codex = run.codex_cli()?;
    let (thread, answer) = codex.turn(None, "PARENT-TURN-1").await?;
    ensure!(answer == "PARENT-ANSWER-1", "{answer}");
    let (resumed, answer) = codex.turn(Some(&thread), "PARENT-TURN-2").await?;
    ensure!(
        answer == "PARENT-ANSWER-2" && resumed == thread,
        "{answer} {resumed}"
    );
    Ok((codex, thread))
}

/// A Codex app-server holding a parent thread of two completed turns.
async fn app_server_parent(run: &ForkRun) -> Result<(Arc<CodexAppServerHost>, String)> {
    let host = Arc::new(CodexAppServerHost::start(run.codex_app_server()?).await?);
    let thread = host.start_thread(&run.work).await?;
    ensure!(host.turn(&thread, "PARENT-TURN-1").await?.text == "PARENT-ANSWER-1");
    ensure!(host.turn(&thread, "PARENT-TURN-2").await?.text == "PARENT-ANSWER-2");
    Ok((host, thread))
}

/// An ACP host holding a parent session of two completed turns.
async fn acp_parent(
    run: &ForkRun,
    config: ah_agents::agent_fork::AcpHostConfig,
) -> Result<(Arc<AcpForkHost>, String)> {
    let host = Arc::new(AcpForkHost::start(config).await?);
    let session = host.new_session(&run.work).await?;
    for n in 1..=2 {
        let answer = host.prompt(&session, &format!("PARENT-TURN-{n}")).await?;
        ensure!(
            without_codex_model_warning(&answer.text) == format!("PARENT-ANSWER-{n}"),
            "parent turn {n}: {answer:?}"
        );
    }
    Ok((host, session))
}

/// `text` without the warning codex-acp 0.13.0 streams as message text at the
/// start of each turn because [`CODEX_MODEL`] is not in its bundled model
/// catalog.
///
/// Why it is stripped rather than prevented: Codex asks a custom API-key
/// provider for no model metadata (its `/models` discovery is off for one), so
/// the scenario mock has nothing to serve; the only remedy is a
/// `model_catalog_json`, which would replace the fallback metadata every Codex
/// cell here runs on (the Codex CLI 0.154.0 does not bundle the model either)
/// and so change the tools the codex-acp row compares. The Codex CLI reports
/// the same condition as a separate warning event, not as answer text.
///
/// Only that exact sentence, naming exactly [`CODEX_MODEL`], is removed, and
/// only as a prefix; any other text still fails the comparison.
fn without_codex_model_warning(text: &str) -> &str {
    let warning = format!(
        "Model metadata for `{CODEX_MODEL}` not found. Defaulting to fallback metadata; \
         this can degrade performance and cause issues."
    );
    text.strip_prefix(warning.as_str()).unwrap_or(text)
}

/// The parent's observed timeline, as Agent Harbor records it, for
/// reconstruction.
fn observed_parent_timeline(
    parent_session: &str,
    run: &ForkRun,
    version: &str,
) -> ObservedEventTimeline {
    let metadata = SessionMetadata::new(parent_session.to_string(), run.work.clone())
        .with_model(CLAUDE_MODEL)
        .with_agent_version(version);
    let mut timeline = ObservedEventTimeline::new(AgentType::ClaudeCode, metadata);
    let turns = [
        ObservedEventKind::UserMessage {
            content: "PARENT-TURN-1".into(),
        },
        ObservedEventKind::AgentMessage {
            content: "PARENT-ANSWER-1".into(),
            is_thinking: false,
        },
        ObservedEventKind::UserMessage {
            content: "PARENT-TURN-2".into(),
        },
        ObservedEventKind::AgentMessage {
            content: "PARENT-ANSWER-2".into(),
            is_thinking: false,
        },
    ];
    for (index, kind) in turns.into_iter().enumerate() {
        timeline.push_event(ObservedEvent::new(
            format!("evt-{index}"),
            kind,
            index as u64,
        ));
    }
    timeline
}

/// A snapshot provider that refuses, and counts, every call. See the module
/// header for why a test double is used here.
#[derive(Default)]
struct RefusingSnapshotProvider {
    calls: std::sync::atomic::AtomicUsize,
}

impl RefusingSnapshotProvider {
    fn refuse<T>(&self, what: &str) -> ah_fs_snapshots_traits::Result<T> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Err(ah_fs_snapshots_traits::Error::provider(format!(
            "an in-place fork must not {what}"
        )))
    }
}

impl FsSnapshotProvider for RefusingSnapshotProvider {
    fn kind(&self) -> SnapshotProviderKind {
        SnapshotProviderKind::AgentHarborFs
    }
    fn detect_capabilities(&self, _repo: &std::path::Path) -> ProviderCapabilities {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        ProviderCapabilities {
            kind: SnapshotProviderKind::AgentHarborFs,
            score: 0,
            supports_cow_overlay: false,
            notes: vec![],
            metadata: Default::default(),
        }
    }
    fn prepare_writable_workspace(
        &self,
        _repo: &std::path::Path,
        _mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        self.refuse("prepare a workspace")
    }
    fn snapshot_now(
        &self,
        _ws: &PreparedWorkspace,
        _label: Option<&str>,
    ) -> ah_fs_snapshots_traits::Result<SnapshotRef> {
        self.refuse("take a snapshot")
    }
    fn mount_readonly(
        &self,
        _snap: &SnapshotRef,
    ) -> ah_fs_snapshots_traits::Result<std::path::PathBuf> {
        self.refuse("mount a snapshot")
    }
    fn branch_from_snapshot(
        &self,
        _snap: &SnapshotRef,
        _mode: WorkingCopyMode,
    ) -> ah_fs_snapshots_traits::Result<PreparedWorkspace> {
        self.refuse("restore a snapshot")
    }
    fn list_snapshots(
        &self,
        _directory: &std::path::Path,
    ) -> ah_fs_snapshots_traits::Result<Vec<SnapshotInfo>> {
        self.refuse("list snapshots")
    }
    fn cleanup(&self, _token: &str) -> ah_fs_snapshots_traits::Result<()> {
        self.refuse("clean up a workspace")
    }
}

/// Reconstruct a fork of a Claude Code parent in its own directory and run it.
/// Returns (fork session ID, answer, snapshot-provider calls).
async fn reconstructed_claude_fork(
    run: &ForkRun,
    claude: &ClaudeCli,
    parent_session: &str,
    version: &str,
    question: &str,
) -> Result<(ah_core::ReconstructedFork, String, usize)> {
    let provider = Arc::new(RefusingSnapshotProvider::default());
    let mut forker = SessionForker::new(provider.clone());
    forker.register_writer(
        AgentType::ClaudeCode,
        Arc::new(ClaudeCodeSessionWriter::new(version.to_string())),
    );
    let timeline = observed_parent_timeline(parent_session, run, version);
    let fork = forker
        .fork_session_in_place(
            &timeline,
            timeline.len(),
            &[],
            AgentType::ClaudeCode,
            &InPlaceForkTarget {
                working_dir: run.work.clone(),
                agent_home: run.home.clone(),
            },
        )
        .context("reconstruct the fork in place")?;
    let answer = claude
        .resume_as(
            &fork.fork_session_id,
            &fork_key("reconstructed_fork"),
            question,
        )
        .await
        .context("run the reconstructed fork")?;
    let calls = provider.calls.load(std::sync::atomic::Ordering::SeqCst);
    Ok((fork, answer, calls))
}

/// Compare the parent's `PARENT-TURN-2` request with the fork's first request.
fn measure(
    captured: &[Captured],
    parent_answer: &str,
    question: &str,
    fork_matches: impl Fn(&Captured) -> bool,
) -> Result<PrefixReport> {
    let parent = last_asking(captured, "PARENT-TURN-2")?;
    let fork = captured
        .iter()
        .find(|request| request.asks(question) && fork_matches(request))
        .with_context(|| format!("no fork request asks {question:?}"))?;
    Ok(compare_fork_prefix(
        parent.format(),
        &parent.body,
        parent_answer,
        question,
        &fork.body,
    ))
}

fn row(
    agent: &str,
    version: &str,
    mechanism: ForkMechanism,
    report: PrefixReport,
) -> Result<CapabilityMatrixRow> {
    let mechanism = mechanism.stable_name();
    let expectation = EXPECTED
        .iter()
        .find(|expected| expected.agent == agent && expected.mechanism == mechanism)
        .with_context(|| format!("no expectation for {agent} / {mechanism}"))?;
    ensure!(
        expectation.version == version,
        "{agent} is now {version}, but the matrix row for {mechanism} was measured on {}. \
         Re-measure the row, record the result in specs/3rd-Party-Agents/Prompt-Caching.md, \
         then update EXPECTED",
        expectation.version
    );
    Ok(CapabilityMatrixRow {
        agent: agent.to_string(),
        agent_version: version.to_string(),
        mechanism: mechanism.to_string(),
        expected_prefix_match: expectation.prefix_match,
        report,
    })
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_reproduces_parent_prefix
// ---------------------------------------------------------------------------

/// Per agent and mechanism, the fork's first request is compared with the
/// parent's last request, then the parent's last answer, then the question;
/// the mechanism, match or first divergent byte, and `prompt_cache_key` are
/// recorded in the capability matrix, and equality is asserted where the
/// matrix expects it.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agent_fork_reproduces_parent_prefix() -> Result<()> {
    init_logging();
    let mut matrix = CapabilityMatrix::default();

    // Claude Code: a process fork, then a reconstruction, of one parent.
    let run = ForkRun::start("prefix-claude", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, parent) = claude_parent(&run).await?;
        let version = agent_version(&claude.program).await?;
        let question = "FORK-QUESTION-p1: what do you hold?";
        let fork = claude
            .fork_spec(&parent, &fork_key("proc_fork_1"), question, None)
            .run()
            .await?;
        ensure!(fork.answer == "PROC-FORK-ANSWER-1", "{}", fork.answer);
        let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |r| {
            r.under(&fork_key("proc_fork_1"))
        })?;
        matrix.push(row(
            "claude-code",
            &version,
            ForkMechanism::ClaudeResumeForkSession,
            report,
        )?);

        let question = "FORK-QUESTION-r1: what do you hold?";
        let (_, answer, _) =
            reconstructed_claude_fork(&run, &claude, &parent, &version, question).await?;
        ensure!(answer == "RECONSTRUCTED-FORK-ANSWER", "{answer}");
        let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |r| {
            r.under(&fork_key("reconstructed_fork"))
        })?;
        matrix.push(row(
            "claude-code",
            &version,
            ForkMechanism::Reconstruction,
            report,
        )?);
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Codex CLI: an ephemeral and a durable process fork of one parent.
    let run = ForkRun::start("prefix-codex-cli", HarnessAgent::Codex).await?;
    let result = async {
        let (codex, parent) = codex_parent(&run).await?;
        let version = agent_version(&codex.program).await?;
        for (ephemeral, role, question, mechanism) in [
            (
                true,
                "proc_fork_1",
                "FORK-QUESTION-e1: what do you hold?",
                ForkMechanism::CodexExecForkEphemeral,
            ),
            (
                false,
                "proc_fork_2",
                "FORK-QUESTION-d1: what do you hold?",
                ForkMechanism::CodexExecFork,
            ),
        ] {
            let fork = codex.fork_spec(&parent, ephemeral, &fork_key(role), question).run().await?;
            ensure!(
                fork.answer.starts_with("PROC-FORK-ANSWER"),
                "{}",
                fork.answer
            );
            let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |r| {
                r.under(&fork_key(role))
            })?;
            matrix.push(row("codex", &version, mechanism, report)?);
        }
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Codex app-server: ephemeral and durable in-process forks.
    let run = ForkRun::start("prefix-codex-app-server", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent) = app_server_parent(&run).await?;
        let version = agent_version(&run.codex_cli()?.program).await?;
        for (ephemeral, question) in [
            (true, "FORK-QUESTION-a1: what do you hold?"),
            (false, "FORK-QUESTION-a2: what do you hold?"),
        ] {
            let fork = host
                .fork_thread(
                    &parent,
                    ThreadForkOptions {
                        ephemeral,
                        prediction_mode: false,
                    },
                )
                .await?;
            let answer = host.turn(&fork, question).await?;
            ensure!(answer.text.starts_with("FORK-ANSWER-a"), "{}", answer.text);
            let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |_| true)?;
            matrix.push(row(
                "codex",
                &version,
                ForkMechanism::CodexAppServerThreadFork { ephemeral },
                report,
            )?);
        }
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // ACP session/fork: goose (unadvertised) and claude-code-acp (advertised).
    for (agent, label, harness_agent) in [
        ("goose", "prefix-goose", HarnessAgent::Goose),
        (
            "claude-code-acp",
            "prefix-claude-acp",
            HarnessAgent::ClaudeCode,
        ),
    ] {
        let run = ForkRun::start(label, harness_agent).await?;
        let result = async {
            let config = if agent == "goose" {
                run.goose_acp()?
            } else {
                run.claude_code_acp()?
            };
            let version = agent_version(&config.program).await?;
            let (host, parent) = acp_parent(&run, config).await?;
            let support = host.fork_support().await?;
            ensure!(
                support.is_supported(),
                "{agent} does not serve session/fork: {support:?}"
            );
            let question = "FORK-QUESTION-g1: what do you hold?";
            let fork = host.fork_session(&parent, &run.work).await?;
            let answer = host.prompt(&fork, question).await?;
            ensure!(answer.text == "FORK-ANSWER-g1", "{}", answer.text);
            let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |_| true)?;
            matrix.push(row(agent, &version, ForkMechanism::AcpSessionFork, report)?);
            host.shutdown(Duration::from_secs(10)).await?;
            Ok(())
        }
        .await;
        conclude(run, result).await?;
    }

    // codex-acp: no session/fork, so the selected fallback, a Codex CLI
    // process fork of the thread behind the ACP session.
    let run = ForkRun::start("prefix-codex-acp", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent) = acp_parent(&run, run.codex_acp()?).await?;
        let version = host.agent_version().context("codex-acp reports its version")?.to_string();
        let support = host.fork_support().await?;
        let mechanism = select_fork_mechanism(&ParentRuntime::Acp {
            agent: AgentType::Codex,
            capabilities: Box::new(host.capabilities().clone()),
            probe: Some(support),
        })?;
        let question = "FORK-QUESTION-c1: what do you hold?";
        let fork = run
            .codex_cli()?
            .fork_spec(&parent, true, &fork_key("proc_fork_1"), question)
            .run()
            .await?;
        ensure!(fork.answer == "PROC-FORK-ANSWER-1", "{}", fork.answer);
        let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |r| {
            r.under(&fork_key("proc_fork_1"))
        })?;
        matrix.push(row("codex-acp", &version, mechanism, report)?);
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // opencode: ACP session/fork, advertised.
    let run = ForkRun::start("prefix-opencode", HarnessAgent::OpenCode).await?;
    let result = async {
        let config = run.opencode_acp()?;
        let version = agent_version(&config.program).await?;
        let (host, parent) = acp_parent(&run, config).await?;
        let mechanism = select_fork_mechanism(&ParentRuntime::Acp {
            agent: AgentType::OpenCode,
            capabilities: Box::new(host.capabilities().clone()),
            probe: None,
        })?;
        let question = "FORK-QUESTION-o1: what do you hold?";
        let fork = host.fork_session(&parent, &run.work).await?;
        let answer = host.prompt(&fork, question).await?;
        ensure!(answer.text == "FORK-ANSWER-o1", "{}", answer.text);
        let report = measure(&run.captured()?, "PARENT-ANSWER-2", question, |_| true)?;
        matrix.push(row("opencode", &version, mechanism, report)?);
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Record the matrix before asserting on it, so a failure leaves it behind.
    let out_dir = std::env::var_os("AH_AGENT_FORK_MATRIX_OUT")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join("ah-agent-fork-matrix"));
    std::fs::create_dir_all(&out_dir)?;
    let json_path = out_dir.join("agent-fork-capability-matrix.json");
    std::fs::write(&json_path, serde_json::to_vec_pretty(&matrix)?)?;
    std::fs::write(
        out_dir.join("agent-fork-capability-matrix.md"),
        matrix.to_markdown(),
    )?;
    info!(matrix = %json_path.display(), "fork capability matrix recorded");

    ensure!(
        matrix.rows.len() == EXPECTED.len(),
        "every expected agent and mechanism was exercised ({} of {}); matrix: {}",
        matrix.rows.len(),
        EXPECTED.len(),
        json_path.display()
    );
    for row in &matrix.rows {
        ensure!(
            row.report.ends_with_question,
            "{} / {}: the measured fork request does not end with the question; matrix: {}",
            row.agent,
            row.mechanism,
            json_path.display()
        );
        if row.expected_prefix_match {
            ensure!(
                row.report.parent_prefix_reproduced && row.report.carries_parent_response,
                "{} {} / {}: the fork does not reproduce the parent's prefix and then its last \
                 answer: {:#?}; matrix: {}",
                row.agent,
                row.agent_version,
                row.mechanism,
                row.report,
                json_path.display()
            );
        } else {
            ensure!(
                !row.report.parent_prefix_reproduced,
                "{} {} / {}: the fork now reproduces the parent's prefix, but the matrix records \
                 a divergence. Record the improvement in specs/3rd-Party-Agents/Prompt-Caching.md, \
                 then update EXPECTED; matrix: {}",
                row.agent,
                row.agent_version,
                row.mechanism,
                json_path.display()
            );
        }
        let expected_key = EXPECTED
            .iter()
            .find(|expected| expected.agent == row.agent && expected.mechanism == row.mechanism)
            .map(|expected| expected.cache_key)
            .context("every recorded row has an expectation")?;
        ensure!(
            CacheKey::of(&row.report) == Some(expected_key),
            "{} {} / {}: the matrix records the prompt_cache_key as {expected_key:?}, but the \
             parent sent {:?} and the fork {:?}; matrix: {}",
            row.agent,
            row.agent_version,
            row.mechanism,
            row.report.parent_prompt_cache_key,
            row.report.fork_prompt_cache_key,
            json_path.display()
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_answer_returned_and_released
// ---------------------------------------------------------------------------

/// The fork's answer reaches the asker; a process fork exits, an in-process
/// fork's thread or session is released, and their resources are freed.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agent_fork_answer_returned_and_released() -> Result<()> {
    init_logging();

    // Claude Code process fork: exits, and leaves no transcript of its own.
    let run = ForkRun::start("release-claude", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, parent) = claude_parent(&run).await?;
        let projects = claude
            .transcript(&parent)
            .parent()
            .map(|dir| dir.to_path_buf())
            .context("projects dir")?;
        let before = std::fs::read_dir(&projects)?.count();
        let fork = claude
            .fork_spec(
                &parent,
                &fork_key("proc_fork_1"),
                "FORK-QUESTION-x1: why?",
                None,
            )
            .run()
            .await?;
        ensure!(
            fork.answer == "PROC-FORK-ANSWER-1",
            "answer reaches the asker: {}",
            fork.answer
        );
        ensure!(fork.exit_status.success());
        ensure!(
            process_is_gone(fork.pid),
            "the fork process {:?} has exited",
            fork.pid
        );
        ensure!(
            std::fs::read_dir(&projects)?.count() == before,
            "a process fork leaves no transcript behind (--no-session-persistence)"
        );
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Codex process fork: an ephemeral fork persists nothing; a durable one
    // (the control that shows the check can see a rollout) does.
    let run = ForkRun::start("release-codex-cli", HarnessAgent::Codex).await?;
    let result = async {
        let (codex, parent) = codex_parent(&run).await?;
        let before = codex.rollout_files().len();
        let fork = codex
            .fork_spec(
                &parent,
                true,
                &fork_key("proc_fork_1"),
                "FORK-QUESTION-x2: why?",
            )
            .run()
            .await?;
        ensure!(fork.answer == "PROC-FORK-ANSWER-1", "{}", fork.answer);
        ensure!(
            process_is_gone(fork.pid),
            "the fork process {:?} has exited",
            fork.pid
        );
        ensure!(
            codex.rollout_files().len() == before,
            "an ephemeral fork persists no rollout"
        );
        let durable = codex
            .fork_spec(
                &parent,
                false,
                &fork_key("proc_fork_2"),
                "FORK-QUESTION-x3: why?",
            )
            .run()
            .await?;
        ensure!(durable.answer == "PROC-FORK-ANSWER-2", "{}", durable.answer);
        ensure!(
            codex.rollout_files().len() == before + 1,
            "the durable control fork does persist a rollout, so the check above can fail"
        );
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Codex app-server in-process fork: released and unloaded; parent stays.
    let run = ForkRun::start("release-codex-app-server", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent) = app_server_parent(&run).await?;
        let fork = host.fork_thread(&parent, ThreadForkOptions::default()).await?;
        let answer = host.turn(&fork, "FORK-QUESTION-x4: why?").await?;
        ensure!(answer.text == "FORK-ANSWER-x4", "{}", answer.text);
        ensure!(
            host.loaded_threads().await?.contains(&fork),
            "the fork is loaded before release"
        );
        let release = host.release_thread(&fork, Duration::from_secs(30)).await?;
        ensure!(
            release.unsubscribed && release.unloaded,
            "the fork thread is released: {release:?}"
        );
        let loaded = host.loaded_threads().await?;
        ensure!(
            loaded.contains(&parent) && !loaded.contains(&fork),
            "{loaded:?}"
        );
        ensure!(host.turn(&parent, "PARENT-TURN-3").await?.text == "PARENT-ANSWER-3");
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // goose in-process fork: closed, refused afterwards; parent unaffected.
    let run = ForkRun::start("release-goose", HarnessAgent::Goose).await?;
    let result = async {
        let (host, parent) = acp_parent(&run, run.goose_acp()?).await?;
        let fork = host.fork_session(&parent, &run.work).await?;
        let answer = host.prompt(&fork, "FORK-QUESTION-x5: why?").await?;
        ensure!(answer.text == "FORK-ANSWER-x5", "{}", answer.text);
        ensure!(
            host.close_session(&fork).await?,
            "goose closes the fork session"
        );
        ensure!(
            host.prompt(&fork, "FORK-QUESTION-x6: still there?").await.is_err(),
            "a released fork session is gone from the agent"
        );
        ensure!(host.prompt(&parent, "PARENT-TURN-3").await?.text == "PARENT-ANSWER-3");
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_isolated_from_parent
// ---------------------------------------------------------------------------

/// Assert the parent's `PARENT-TURN-3` request carries nothing of the fork.
fn assert_parent_untouched(captured: &[Captured], question: &str, answer: &str) -> Result<()> {
    let next = last_asking(captured, "PARENT-TURN-3")?;
    let text = next.text();
    ensure!(
        !text.contains(question) && !text.contains(answer),
        "the parent's next request carries the fork's question or answer ({question:?} / \
         {answer:?})"
    );
    // The check is about the fork, not about a parent that forgot its past.
    ensure!(
        text.contains("PARENT-ANSWER-2"),
        "the parent's next request keeps its own history"
    );
    Ok(())
}

/// The parent's next request contains neither the question nor the answer.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agent_fork_isolated_from_parent() -> Result<()> {
    init_logging();

    let run = ForkRun::start("isolated-claude", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, parent) = claude_parent(&run).await?;
        let question = "FORK-QUESTION-i1: secret?";
        let fork = claude
            .fork_spec(&parent, &fork_key("proc_fork_1"), question, None)
            .run()
            .await?;
        ensure!(claude.turn(&parent, false, "PARENT-TURN-3").await? == "PARENT-ANSWER-3");
        assert_parent_untouched(&run.captured()?, question, &fork.answer)
    }
    .await;
    conclude(run, result).await?;

    let run = ForkRun::start("isolated-codex-cli", HarnessAgent::Codex).await?;
    let result = async {
        let (codex, parent) = codex_parent(&run).await?;
        let question = "FORK-QUESTION-i2: secret?";
        let fork = codex.fork_spec(&parent, true, &fork_key("proc_fork_1"), question).run().await?;
        let (_, answer) = codex.turn(Some(&parent), "PARENT-TURN-3").await?;
        ensure!(answer == "PARENT-ANSWER-3", "{answer}");
        assert_parent_untouched(&run.captured()?, question, &fork.answer)
    }
    .await;
    conclude(run, result).await?;

    let run = ForkRun::start("isolated-codex-app-server", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent) = app_server_parent(&run).await?;
        let question = "FORK-QUESTION-i3: secret?";
        let fork = host.fork_thread(&parent, ThreadForkOptions::default()).await?;
        let answer = host.turn(&fork, question).await?;
        ensure!(host.turn(&parent, "PARENT-TURN-3").await?.text == "PARENT-ANSWER-3");
        host.shutdown(Duration::from_secs(10)).await?;
        assert_parent_untouched(&run.captured()?, question, &answer.text)
    }
    .await;
    conclude(run, result).await?;

    let run = ForkRun::start("isolated-goose", HarnessAgent::Goose).await?;
    let result = async {
        let (host, parent) = acp_parent(&run, run.goose_acp()?).await?;
        let question = "FORK-QUESTION-i4: secret?";
        let fork = host.fork_session(&parent, &run.work).await?;
        let answer = host.prompt(&fork, question).await?;
        ensure!(host.prompt(&parent, "PARENT-TURN-3").await?.text == "PARENT-ANSWER-3");
        host.shutdown(Duration::from_secs(10)).await?;
        assert_parent_untouched(&run.captured()?, question, &answer.text)
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_while_parent_busy
// ---------------------------------------------------------------------------

/// The parent processes a delivered event while a fork runs; neither blocks
/// the other.
///
/// Two phases per agent. **A**: a fork is answering (its response held 3 s)
/// when an event is delivered to the parent (held 1.5 s); the parent finishes
/// its turn first, so it did not wait for the fork. **B**: the parent is
/// processing a long event (held 4 s) when a fork is asked a question; the
/// fork answers first, so it did not wait for the parent. Where the mechanism
/// forks a busy parent, phase B also forks *during* the parent's turn, and the
/// fork's request must exclude the turn in flight (the fork is taken at the
/// parent's latest completed turn).
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn e2e_agent_fork_while_parent_busy() -> Result<()> {
    init_logging();

    // Codex app-server: both phases in process; B forks mid-turn (lastTurnId).
    let run = ForkRun::start("busy-codex-app-server", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent) = app_server_parent(&run).await?;

        let fork = host.fork_thread(&parent, ThreadForkOptions::default()).await?;
        let fork_turn = tokio::spawn({
            let host = host.clone();
            let fork = fork.clone();
            async move { host.turn(&fork, "BUSY-FORK-a1: slow question?").await }
        });
        await_request(&run, "the busy fork's request", |r| r.asks("BUSY-FORK-a1")).await?;
        let event = host.turn(&parent, "PARENT-EVENT-1").await?;
        let fork_answer = fork_turn.await??;
        ensure!(event.text == "PARENT-EVENT-ANSWER" && fork_answer.text == "BUSY-FORK-ANSWER-a1");
        ensure!(
            event.finished_at < fork_answer.finished_at,
            "phase A: the parent finished its event while the fork was still answering"
        );

        let long_event = tokio::spawn({
            let host = host.clone();
            let parent = parent.clone();
            async move { host.turn(&parent, "PARENT-LONG-EVENT-1").await }
        });
        let long_request = await_request(&run, "the parent's long event", |r| {
            r.asks("PARENT-LONG-EVENT-1")
        })
        .await?;
        let mid_turn_fork = host.fork_thread(&parent, ThreadForkOptions::default()).await?;
        let answer = host.turn(&mid_turn_fork, "FORK-QUESTION-ab: during the event?").await?;
        let long_event = long_event.await??;
        ensure!(answer.text == "FORK-ANSWER-ab" && long_event.text == "PARENT-LONG-EVENT-ANSWER");
        ensure!(
            answer.finished_at < long_event.finished_at
                && system_time(&long_request)? < answer.started_at,
            "phase B: the fork answered while the parent's event was still running"
        );
        let fork_request = first_asking(&run.captured()?, "FORK-QUESTION-ab")?.text();
        ensure!(
            !fork_request.contains("PARENT-LONG-EVENT-1")
                && fork_request.contains("PARENT-EVENT-ANSWER"),
            "a fork taken mid-turn ends at the parent's latest completed turn"
        );
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // goose: both phases in process. goose can only exclude a turn in flight
    // to the second, so phase B's fork is taken before the long event starts
    // and asked its question while the event runs.
    let run = ForkRun::start("busy-goose", HarnessAgent::Goose).await?;
    let result = async {
        let (host, parent) = acp_parent(&run, run.goose_acp()?).await?;

        let fork = host.fork_session(&parent, &run.work).await?;
        let fork_turn = tokio::spawn({
            let host = host.clone();
            let fork = fork.clone();
            async move { host.prompt(&fork, "BUSY-FORK-g1: slow question?").await }
        });
        await_request(&run, "the busy fork's request", |r| r.asks("BUSY-FORK-g1")).await?;
        let event = host.prompt(&parent, "PARENT-EVENT-1").await?;
        let fork_answer = fork_turn.await??;
        ensure!(event.text == "PARENT-EVENT-ANSWER" && fork_answer.text == "BUSY-FORK-ANSWER-g1");
        ensure!(
            event.finished_at < fork_answer.finished_at,
            "phase A: the parent was not blocked"
        );

        let second_fork = host.fork_session(&parent, &run.work).await?;
        let long_event = tokio::spawn({
            let host = host.clone();
            let parent = parent.clone();
            async move { host.prompt(&parent, "PARENT-LONG-EVENT-1").await }
        });
        let long_request = await_request(&run, "the parent's long event", |r| {
            r.asks("PARENT-LONG-EVENT-1")
        })
        .await?;
        let answer = host.prompt(&second_fork, "FORK-QUESTION-gb: during the event?").await?;
        let long_event = long_event.await??;
        ensure!(answer.text == "FORK-ANSWER-gb" && long_event.text == "PARENT-LONG-EVENT-ANSWER");
        ensure!(
            answer.finished_at < long_event.finished_at
                && system_time(&long_request)? < answer.started_at,
            "phase B: the fork was not blocked by the parent's running turn"
        );
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Claude Code: process forks; B forks mid-turn with --resume-session-at.
    let run = ForkRun::start("busy-claude", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, parent) = claude_parent(&run).await?;

        let fork_spec = claude.fork_spec(
            &parent,
            &fork_key("proc_busy_fork"),
            "BUSY-FORK-c1: slow question?",
            None,
        );
        let fork = tokio::spawn(async move { fork_spec.run().await });
        await_request(&run, "the busy fork's request", |r| r.asks("BUSY-FORK-c1")).await?;
        ensure!(claude.turn(&parent, false, "PARENT-EVENT-1").await? == "PARENT-EVENT-ANSWER");
        let event_done = SystemTime::now();
        let fork = fork.await??;
        ensure!(fork.answer == "PROC-BUSY-FORK-ANSWER", "{}", fork.answer);
        ensure!(
            event_done < fork.finished_at,
            "phase A: the parent was not blocked by the fork"
        );

        let long_event = tokio::spawn({
            let claude = claude.clone();
            let parent = parent.clone();
            async move {
                let answer = claude.turn(&parent, false, "PARENT-LONG-EVENT-1").await;
                (answer, SystemTime::now())
            }
        });
        let long_request = await_request(&run, "the parent's long event", |r| {
            r.asks("PARENT-LONG-EVENT-1")
        })
        .await?;
        // The transcript gains the in-flight prompt before the request is sent.
        let fork_at = claude_latest_completed_turn(&claude.transcript(&parent))?
            .context("the parent transcript shows a turn in flight")?;
        let fork = claude
            .fork_spec(
                &parent,
                &fork_key("proc_fork_1"),
                "FORK-QUESTION-cb: during the event?",
                Some(fork_at),
            )
            .run()
            .await?;
        let (long_answer, long_done) = long_event.await?;
        ensure!(long_answer? == "PARENT-LONG-EVENT-ANSWER");
        ensure!(fork.answer == "PROC-FORK-ANSWER-1", "{}", fork.answer);
        ensure!(
            fork.finished_at < long_done && system_time(&long_request)? < fork.started_at,
            "phase B: the fork answered while the parent's event was still running"
        );
        let fork_request = first_asking(&run.captured()?, "FORK-QUESTION-cb")?.text();
        ensure!(
            !fork_request.contains("PARENT-LONG-EVENT-1")
                && fork_request.contains("PARENT-EVENT-ANSWER"),
            "a fork taken mid-turn ends at the parent's latest completed turn"
        );
        Ok(())
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_reconstructed_in_parent_directory
// ---------------------------------------------------------------------------

/// A reconstructed fork restores no snapshot, runs in the parent's working
/// directory, and its first request carries that directory.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agent_fork_reconstructed_in_parent_directory() -> Result<()> {
    init_logging();
    let run = ForkRun::start("reconstructed-claude", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, parent) = claude_parent(&run).await?;
        let version = agent_version(&claude.program).await?;
        let work_before = std::fs::read_dir(&run.work)?.count();
        let question = "FORK-QUESTION-r2: where are you?";
        let (fork, answer, provider_calls) =
            reconstructed_claude_fork(&run, &claude, &parent, &version, question).await?;
        ensure!(answer == "RECONSTRUCTED-FORK-ANSWER", "{answer}");
        ensure!(
            provider_calls == 0,
            "the snapshot provider was used {provider_calls} times"
        );
        ensure!(fork.working_dir == run.work && fork.launch_config.workspace_path == run.work);
        ensure!(
            fork.session_file_path == claude.transcript(&fork.fork_session_id),
            "the session is written where Claude resumes it from the parent's directory"
        );
        ensure!(fork.fork_session_id != parent);
        ensure!(
            std::fs::read_dir(&run.work)?.count() == work_before,
            "reconstruction writes nothing into the parent's working directory"
        );
        let first = run
            .captured()?
            .into_iter()
            .find(|request| request.under(&fork_key("reconstructed_fork")))
            .context("the reconstructed fork sent no request")?;
        ensure!(
            first.text().contains(&run.work.display().to_string()),
            "the reconstructed fork's first request carries the parent's working directory {}",
            run.work.display()
        );
        ensure!(
            first.asks(question),
            "and it is the request that asks the question"
        );
        Ok(())
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_acp_capability_probe
// ---------------------------------------------------------------------------

/// Real goose over ACP: the client reads the agent's capabilities from
/// `initialize`, finds the unadvertised `session/fork` by probing, and an ACP
/// agent without it falls back to a mechanism that works for that agent:
/// codex-acp's session is a Codex thread, forked by `codex exec fork
/// --ephemeral` from the rollout codex-acp keeps. opencode advertises
/// `session/fork` over ACP and is forked that way; outside ACP it has no
/// mechanism, which selection reports rather than choosing a reconstruction
/// that would be refused.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agent_fork_acp_capability_probe() -> Result<()> {
    init_logging();
    let run = ForkRun::start("probe-goose", HarnessAgent::Goose).await?;
    let result = async {
        // The production ACP client reads the agent capabilities too (the
        // read side of issues/2026-10-11-the-acp-client-advertises-agent-
        // capabilities-as-client-capabilities.org).
        let goose = run.goose_acp()?;
        let mut session_config = ah_agents::acp_session::AcpSessionConfig {
            agent_command: ah_domain_types::AcpLaunchCommand {
                binary: goose.program.clone(),
                args: goose.args.clone(),
            },
            workspace_dir: Some(run.work.clone()),
            session_socket_dir: run.dir().join("sockets"),
            agent_env_vars: goose.env.clone(),
            ..Default::default()
        };
        std::fs::create_dir_all(&session_config.session_socket_dir)?;
        session_config.backlog_size = 0;
        let mut session =
            ah_agents::acp_session::AcpAgentSession::new("ep10-probe".to_string(), session_config)?;
        session
            .start()
            .await
            .context("start the production ACP session against goose")?;
        let capabilities =
            session.agent_capabilities().cloned().context("capabilities were read")?;
        session.stop().await?;
        ensure!(capabilities.load_session, "goose advertises session/load");
        ensure!(
            capabilities.session.close && !capabilities.session.fork,
            "{capabilities:?}"
        );

        let host = AcpForkHost::start(goose).await?;
        ensure!(
            host.capabilities() == &capabilities,
            "both clients read the same capabilities"
        );
        let support = host.fork_support().await?;
        ensure!(support == AcpForkSupport::ServedUnadvertised, "{support:?}");
        let mechanism = select_fork_mechanism(&ParentRuntime::Acp {
            agent: AgentType::Goose,
            capabilities: Box::new(capabilities.clone()),
            probe: Some(support),
        })?;
        ensure!(mechanism == ForkMechanism::AcpSessionFork, "{mechanism:?}");
        // After probing, the method is used for real: a parent and its fork.
        let parent = host.new_session(&run.work).await?;
        ensure!(host.prompt(&parent, "PARENT-TURN-1").await?.text == "PARENT-ANSWER-1");
        let fork = host.fork_session(&parent, &run.work).await?;
        ensure!(host.prompt(&fork, "FORK-QUESTION-pr: probed?").await?.text == "FORK-ANSWER-pr");
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    let run = ForkRun::start("probe-codex-acp", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent) = acp_parent(&run, run.codex_acp()?).await?;
        let capabilities = host.capabilities().clone();
        ensure!(
            !capabilities.session.fork,
            "codex-acp does not advertise session/fork"
        );
        ensure!(
            select_fork_mechanism(&ParentRuntime::Acp {
                agent: AgentType::Codex,
                capabilities: Box::new(capabilities.clone()),
                probe: None,
            }) == Err(SelectionError::ProbeRequired),
            "an unadvertised fork is never assumed absent without a probe"
        );
        let support = host.fork_support().await?;
        ensure!(support == AcpForkSupport::Unsupported, "{support:?}");
        let mechanism = select_fork_mechanism(&ParentRuntime::Acp {
            agent: AgentType::Codex,
            capabilities: Box::new(capabilities),
            probe: Some(support),
        })?;
        ensure!(
            mechanism == ForkMechanism::CodexExecForkEphemeral,
            "{mechanism:?}"
        );

        // The selected mechanism is carried out on the parent codex-acp is
        // still holding: its ACP session ID is the Codex thread ID, and its
        // rollout is in the CODEX_HOME the fork runs with.
        let codex = run.codex_cli()?;
        let rollouts = codex.rollout_files();
        ensure!(
            rollouts.len() == 1
                && rollouts[0].file_name().is_some_and(|name| {
                    name.to_string_lossy().ends_with(&format!("{parent}.jsonl"))
                }),
            "codex-acp persists its session {parent} as one Codex rollout: {rollouts:?}"
        );
        let parent_rollout = std::fs::read(&rollouts[0])?;
        let question = "FORK-QUESTION-ca: what do you hold?";
        let fork = codex.fork_spec(&parent, true, &fork_key("proc_fork_1"), question).run().await?;
        ensure!(fork.answer == "PROC-FORK-ANSWER-1", "{}", fork.answer);
        let captured = run.captured()?;
        let fork_request = captured
            .iter()
            .find(|request| request.asks(question) && request.under(&fork_key("proc_fork_1")))
            .context("the fork sent no request")?;
        let text = fork_request.text();
        ensure!(
            text.contains("PARENT-TURN-1") && text.contains("PARENT-ANSWER-2"),
            "the fork inherits the codex-acp parent's conversation: {text}"
        );
        ensure!(
            codex.rollout_files() == rollouts && std::fs::read(&rollouts[0])? == parent_rollout,
            "the ephemeral fork writes nothing, to the parent's rollout or beside it"
        );
        // The parent is unaffected and keeps running.
        let third = host.prompt(&parent, "PARENT-TURN-3").await?;
        ensure!(
            without_codex_model_warning(&third.text) == "PARENT-ANSWER-3",
            "the parent keeps running: {third:?}"
        );
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    let run = ForkRun::start("probe-opencode", HarnessAgent::OpenCode).await?;
    let result = async {
        ensure!(
            matches!(
                select_fork_mechanism(&ParentRuntime::Other {
                    agent: AgentType::OpenCode
                }),
                Err(SelectionError::NoForkMechanism { .. })
            ),
            "outside ACP, opencode has no fork mechanism, and selection says so"
        );
        let (host, parent) = acp_parent(&run, run.opencode_acp()?).await?;
        let capabilities = host.capabilities().clone();
        ensure!(
            capabilities.session.fork,
            "opencode advertises session/fork: {capabilities:?}"
        );
        let mechanism = select_fork_mechanism(&ParentRuntime::Acp {
            agent: AgentType::OpenCode,
            capabilities: Box::new(capabilities),
            probe: None,
        })?;
        ensure!(mechanism == ForkMechanism::AcpSessionFork, "{mechanism:?}");
        let question = "FORK-QUESTION-oc: what do you hold?";
        let fork = host.fork_session(&parent, &run.work).await?;
        ensure!(fork != parent, "the fork is its own session");
        let answer = host.prompt(&fork, question).await?;
        ensure!(answer.text == "FORK-ANSWER-oc", "{}", answer.text);
        let captured = run.captured()?;
        let fork_request = first_asking(&captured, question)?;
        let text = fork_request.text();
        ensure!(
            text.contains("PARENT-TURN-1") && text.contains("PARENT-ANSWER-2"),
            "the fork inherits the opencode parent's conversation: {text}"
        );
        let third = host.prompt(&parent, "PARENT-TURN-3").await?;
        ensure!(
            third.text == "PARENT-ANSWER-3",
            "the parent keeps running: {third:?}"
        );
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// e2e_agent_fork_session_identity
// ---------------------------------------------------------------------------

fn parent_record(id: &str, work: &std::path::Path) -> SessionRecord {
    let mut record = short_lived_fork_record(
        &SessionRecord {
            id: "unused".into(),
            task_id: None,
            role: Some("coordinator".into()),
            project_id: None,
            repo_id: None,
            workspace_id: None,
            agent_id: None,
            runtime_id: None,
            multiplexer_kind: None,
            mux_session: None,
            mux_window: None,
            pane_left: None,
            pane_right: None,
            pid_agent: None,
            status: "running".into(),
            log_path: None,
            workspace_path: Some(work.display().to_string()),
            started_at: chrono::Utc::now().to_rfc3339(),
            ended_at: None,
            agent_config: None,
            runtime_config: None,
            parent_session_ids: None,
            continues_from: None,
            forked_from_session_id: None,
            forked_from_moment_id: None,
            forked_from_snapshot_id: None,
            agentharborfs_branch_id: None,
            base_snapshot_id: None,
            head_snapshot_id: None,
            starting_point_selection_kind: None,
            starting_point_artifact_identity: None,
            starting_point_fallback_reason: None,
            associated_account: None,
            associated_provider: None,
            account_lineage: Vec::new(),
            effective_allowed_providers: None,
            effective_allowed_accounts: None,
            history_exposed_repositories: Vec::new(),
            priority: Default::default(),
            origin_front_end: Default::default(),
            governing_data_sources: Vec::new(),
            workspace_facts: None,
        },
        id,
        chrono::Utc::now().to_rfc3339(),
        &ShortLivedForkDetails {
            mechanism: "none".into(),
            native_session_id: None,
            proxy_session_key: None,
        },
    );
    // A root session: no fork link, no spawner, no fork details.
    record.forked_from_session_id = None;
    record.runtime_config = None;
    SpawnParentage::Detached.record_on(&mut record);
    record
}

/// Record `identity` in the ledger and read it back.
async fn record_and_check(
    store: &SessionStore,
    parent: &SessionRecord,
    identity: &ForkIdentity,
) -> Result<()> {
    let details = ShortLivedForkDetails {
        mechanism: identity.mechanism.stable_name().to_string(),
        native_session_id: identity.native_session_id.clone(),
        proxy_session_key: Some(identity.proxy_session.value().to_string()),
    };
    let record = short_lived_fork_record(
        parent,
        &identity.fork_session_id,
        chrono::Utc::now().to_rfc3339(),
        &details,
    );
    store.insert(&record).await?;
    let read = store.get(&identity.fork_session_id).await?.context("fork row")?;
    ensure!(read.id != parent.id, "the fork is its own session");
    ensure!(read.forked_from_session_id.as_deref() == Some(parent.id.as_str()));
    ensure!(
        SpawnParentage::decode(read.parent_session_ids.as_deref())
            == SpawnParentage::of_spawner(parent.id.clone())
    );
    ensure!(short_lived_fork_details(&read) == Some(details));
    Ok(())
}

/// Each fork is recorded as its own session linked to its parent, under its
/// own proxy session; a Codex in-process fork's requests carry its own
/// `thread_id`.
///
/// @tag e2e
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_agent_fork_session_identity() -> Result<()> {
    init_logging();
    let db = Database::open_in_memory().await?;
    let tenant = TenantContext::default();
    let store = SessionStore::new(db.pool(), &tenant);

    // Claude Code process fork: its own credential, its own proxy session.
    let run = ForkRun::start("identity-claude", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, native_parent) = claude_parent(&run).await?;
        let parent = parent_record("ah-parent-claude", &run.work);
        store.insert(&parent).await?;
        let credential = fork_key("proc_fork_1");
        let fork = claude
            .fork_spec(&native_parent, &credential, "FORK-QUESTION-id1: who?", None)
            .run()
            .await?;
        let identity = ForkIdentity {
            fork_session_id: "ah-fork-claude-1".into(),
            parent_session_id: parent.id.clone(),
            mechanism: ForkMechanism::ClaudeResumeForkSession,
            native_session_id: fork.fork_native_session_id.clone(),
            proxy_session: ProxySessionKey::Credential(credential.clone()),
        };
        ensure!(identity.native_session_id.as_deref() != Some(native_parent.as_str()));
        record_and_check(&store, &parent, &identity).await?;
        let captured = run.captured()?;
        let fork_requests: Vec<_> =
            captured.iter().filter(|r| r.asks("FORK-QUESTION-id1")).collect();
        ensure!(!fork_requests.is_empty());
        ensure!(
            fork_requests.iter().all(|r| r.under(&credential)),
            "every fork request arrives in the fork's own proxy session"
        );
        ensure!(
            captured
                .iter()
                .filter(|r| r.under(&credential))
                .all(|r| r.asks("FORK-QUESTION-id1")),
            "and that proxy session holds nothing but the fork"
        );
        ensure!(captured.iter().filter(|r| r.asks("PARENT-TURN-2")).all(|r| r.under(PARENT_KEY)));
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // Codex app-server in-process fork: told apart by its own thread_id.
    let run = ForkRun::start("identity-codex-app-server", HarnessAgent::Codex).await?;
    let result = async {
        let (host, parent_thread) = app_server_parent(&run).await?;
        let parent = parent_record("ah-parent-codex", &run.work);
        store.insert(&parent).await?;
        let fork_thread = host.fork_thread(&parent_thread, ThreadForkOptions::default()).await?;
        ensure!(
            host.turn(&fork_thread, "FORK-QUESTION-id2: who?").await?.text == "FORK-ANSWER-id2"
        );
        ensure!(host.turn(&parent_thread, "PARENT-TURN-3").await?.text == "PARENT-ANSWER-3");
        let identity = ForkIdentity {
            fork_session_id: "ah-fork-codex-1".into(),
            parent_session_id: parent.id.clone(),
            mechanism: ForkMechanism::CodexAppServerThreadFork { ephemeral: true },
            native_session_id: Some(fork_thread.clone()),
            proxy_session: ProxySessionKey::CodexThreadId(fork_thread.clone()),
        };
        record_and_check(&store, &parent, &identity).await?;
        let captured = run.captured()?;
        let fork_requests: Vec<_> =
            captured.iter().filter(|r| r.asks("FORK-QUESTION-id2")).collect();
        ensure!(!fork_requests.is_empty());
        for request in &fork_requests {
            ensure!(
                codex_request_session_key(&request.body) == fork_thread,
                "a fork request is keyed by the fork's thread_id"
            );
            ensure!(
                request.under(PARENT_KEY),
                "in process, the credential is the parent's"
            );
        }
        for request in captured.iter().filter(|r| r.asks("PARENT-TURN-")) {
            ensure!(
                codex_request_session_key(&request.body) == parent_thread,
                "the parent's requests, before and after the fork, keep the parent's thread_id"
            );
        }
        ensure!(fork_thread != parent_thread);
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await?;

    // goose in-process fork: its own ACP session.
    let run = ForkRun::start("identity-goose", HarnessAgent::Goose).await?;
    let result = async {
        let (host, native_parent) = acp_parent(&run, run.goose_acp()?).await?;
        let parent = parent_record("ah-parent-goose", &run.work);
        store.insert(&parent).await?;
        let fork = host.fork_session(&native_parent, &run.work).await?;
        ensure!(fork != native_parent, "the fork is a distinct ACP session");
        ensure!(host.prompt(&fork, "FORK-QUESTION-id3: who?").await?.text == "FORK-ANSWER-id3");
        record_and_check(
            &store,
            &parent,
            &ForkIdentity {
                fork_session_id: "ah-fork-goose-1".into(),
                parent_session_id: parent.id.clone(),
                mechanism: ForkMechanism::AcpSessionFork,
                native_session_id: Some(fork.clone()),
                proxy_session: ProxySessionKey::AcpSessionId(fork.clone()),
            },
        )
        .await?;
        host.shutdown(Duration::from_secs(10)).await?;
        Ok(())
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// e2e_fork_inherits_parent_priority_then_diverges
// ---------------------------------------------------------------------------

/// A real REST server on its own database, as `ah server` runs it, with
/// read-only dependencies: it records sessions but executes none, so the only
/// agent in the test is the real Claude Code the scenario proxy serves.
struct PriorityServer {
    base_url: String,
    database_path: std::path::PathBuf,
    http: reqwest::Client,
    handle: tokio::task::JoinHandle<()>,
}

impl PriorityServer {
    async fn start(dir: &std::path::Path) -> Result<Self> {
        let database_path = dir.join("rest.sqlite");
        let config = ah_rest_server::ServerConfig {
            bind_addr: "127.0.0.1:0".parse()?,
            database_path: database_path.to_string_lossy().to_string(),
            recordings_dir: Some(dir.join("recordings")),
            api_key: None,
            enable_cors: true,
            ..ah_rest_server::ServerConfig::default()
        };
        let deps =
            ah_rest_server::dependencies::DefaultServerDependencies::new_read_only(config.clone())
                .await?;
        let (state, _abort_handles) = deps.into_state_with_abort_handles();
        let server = ah_rest_server::Server::with_state(config, state).await?;
        let bound = server.bind().await?;
        let base_url = format!("http://{}", bound.local_addr());
        let handle = tokio::spawn(async move {
            if let Err(error) = bound.serve().await {
                tracing::error!("REST server stopped: {error:#}");
            }
        });
        let http = reqwest::Client::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let healthy = http
                .get(format!("{base_url}/api/v1/healthz"))
                .send()
                .await
                .is_ok_and(|response| response.status().is_success());
            if healthy {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "the REST server never became healthy"
            );
            // Polling a socket that is coming up; readiness, not the
            // interval, is what is waited for.
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Ok(Self {
            base_url,
            database_path,
            http,
            handle,
        })
    }

    fn client(&self) -> Result<ah_rest_client::RestClient> {
        Ok(ah_rest_client::RestClient::from_url(
            &self.base_url,
            ah_rest_client::AuthConfig::default(),
        )?)
    }

    /// Register the agent's session with the server at `priority`, in the
    /// workspace the agent actually ran in.
    async fn create_session(
        &self,
        work: &std::path::Path,
        priority: ah_domain_types::SessionPriority,
    ) -> Result<String> {
        use ah_rest_api_contract::*;
        let request = CreateTaskRequest {
            execution_profile: None,
            budget: None,
            org_id: None,
            project_id: None,
            prompt: "PARENT-TURN-1".to_string(),
            repo: RepoConfig {
                mode: RepoMode::None,
                url: None,
                branch: None,
                commit: None,
            },
            runtime: RuntimeConfig {
                runtime_type: RuntimeType::Local,
                devcontainer_path: None,
                resources: None,
            },
            workspace: None,
            workspace_path: Some(work.to_string_lossy().to_string()),
            working_copy_mode: Some("in_place".to_string()),
            sandbox: None,
            secret_shielding: None,
            sudo: None,
            agents: vec![AgentChoice {
                agent: ah_domain_types::AgentSoftwareBuild {
                    software: ah_domain_types::AgentSoftware::Claude,
                    version: "latest".to_string(),
                },
                model: CLAUDE_MODEL.to_string(),
                count: 1,
                settings: std::collections::HashMap::new(),
                display_name: None,
                acp_stdio_launch_command: None,
                tier: None,
            }],
            llm_provider: None,
            statistics: None,
            delivery: None,
            output: OutputConfig::default(),
            task_executor: None,
            extensions: None,
            manager: None,
            labels: std::collections::HashMap::new(),
            webhooks: Vec::new(),
            fleet: None,
            from_snapshot: None,
            context_files: None,
            task_context_files: None,
            with_desktop: None,
            allow_desktop_sharing: false,
            parent_session_id: None,
            requires: Vec::new(),
            origin: None,
            sub_session_launch: None,
            priority: Some(priority),
            origin_front_end: None,
            allowed_tools: None,
            completion_criteria: None,
        };
        let created = self.client()?.create_task(&request).await?;
        created.session_ids.first().cloned().context("a task has a root session")
    }

    /// `POST /sessions/{id}/branch` from a fresh snapshot of the parent's
    /// workspace: the REST fork path, as `ah session branch` takes it.
    async fn branch(&self, parent: &str) -> Result<String> {
        let snapshot = self
            .client()?
            .create_snapshot(&ah_rest_api_contract::CreateSnapshotRequest {
                workspace_path: None,
                session_id: Some(parent.to_string()),
                branch_id: None,
                name: Some("priority-fork-point".to_string()),
            })
            .await?;
        let response = self
            .http
            .post(format!("{}/api/v1/sessions/{parent}/branch", self.base_url))
            .json(&serde_json::json!({ "snapshotId": snapshot.id, "name": "priority-fork" }))
            .send()
            .await?;
        let status = response.status();
        let body: serde_json::Value = response.json().await?;
        ensure!(status.is_success(), "branch refused {status}: {body}");
        body["id"]
            .as_str()
            .map(str::to_string)
            .context("the branch response names the child")
    }

    async fn priority(&self, session: &str) -> Result<String> {
        let response = self
            .http
            .get(format!("{}/api/v1/sessions/{session}", self.base_url))
            .send()
            .await?;
        let status = response.status();
        let body: serde_json::Value = response.json().await?;
        ensure!(status.is_success(), "GET {session} {status}: {body}");
        body["priority"]
            .as_str()
            .map(str::to_string)
            .context("sessions carry a priority")
    }

    async fn set_priority(&self, session: &str, level: &str) -> Result<()> {
        let response = self
            .http
            .patch(format!("{}/api/v1/sessions/{session}", self.base_url))
            .json(&serde_json::json!({ "priority": level }))
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        ensure!(
            status.is_success(),
            "PATCH {session} -> {level}: {status} {body}"
        );
        Ok(())
    }

    async fn stop(self) {
        self.handle.abort();
        let _ = self.handle.await;
    }
}

/// A real agent session at `high` is forked; the fork starts at `high`;
/// changing either afterwards leaves the other unchanged.
///
/// The parent is a real Claude Code conversation behind the scenario proxy,
/// registered with a real REST server whose workspace is the one the agent ran
/// in. It is forked two ways, both production paths: through the REST fork
/// (`POST /sessions/{id}/branch`), and by the agent's own process fork
/// (`ForkMechanism::ClaudeResumeForkSession`) recorded in the server's ledger
/// with `short_lived_fork_record`, as `e2e_agent_fork_session_identity` records
/// it. Every level is read back over REST.
///
/// @tag e2e
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#lifecycle
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_fork_inherits_parent_priority_then_diverges() -> Result<()> {
    use ah_domain_types::SessionPriority;
    init_logging();
    let run = ForkRun::start("priority", HarnessAgent::ClaudeCode).await?;
    let result = async {
        let (claude, native_parent) = claude_parent(&run).await?;
        let server = PriorityServer::start(run.dir()).await?;
        let outcome = async {
            let parent = server.create_session(&run.work, SessionPriority::High).await?;
            ensure!(
                server.priority(&parent).await? == "high",
                "the parent starts at high"
            );

            // The REST fork inherits the parent's level at creation.
            let branch = server.branch(&parent).await?;
            ensure!(branch != parent, "the fork is its own session");
            ensure!(
                server.priority(&branch).await? == "high",
                "the REST fork starts at high"
            );

            // The agent's own process fork, recorded against the parent's row.
            let database = Database::open_sqlite_path(
                &server.database_path,
                &ah_local_db::PoolConfig::default(),
            )
            .await?;
            let tenant = TenantContext::default();
            let store = SessionStore::new(database.pool(), &tenant);
            let parent_row = store.get(&parent).await?.context("the parent's ledger row")?;
            ensure!(parent_row.priority == SessionPriority::High);
            let credential = fork_key("proc_fork_1");
            let fork = claude
                .fork_spec(&native_parent, &credential, "FORK-QUESTION-id1: who?", None)
                .run()
                .await?;
            ensure!(fork.fork_native_session_id.as_deref() != Some(native_parent.as_str()));
            let identity = ForkIdentity {
                fork_session_id: "ah-fork-priority-1".into(),
                parent_session_id: parent.clone(),
                mechanism: ForkMechanism::ClaudeResumeForkSession,
                native_session_id: fork.fork_native_session_id.clone(),
                proxy_session: ProxySessionKey::Credential(credential.clone()),
            };
            let fork_row = short_lived_fork_record(
                &parent_row,
                &identity.fork_session_id,
                chrono::Utc::now().to_rfc3339(),
                &ShortLivedForkDetails {
                    mechanism: identity.mechanism.stable_name().to_string(),
                    native_session_id: identity.native_session_id.clone(),
                    proxy_session_key: Some(identity.proxy_session.value().to_string()),
                },
            );
            store.insert(&fork_row).await?;
            let agent_fork = identity.fork_session_id.as_str();
            ensure!(
                server.priority(agent_fork).await? == "high",
                "the agent's own fork starts at high"
            );

            // Diverge: changing a fork leaves the parent alone...
            server.set_priority(&branch, "low").await?;
            ensure!(server.priority(&branch).await? == "low");
            ensure!(
                server.priority(&parent).await? == "high",
                "a fork's change stays in the fork"
            );
            ensure!(server.priority(agent_fork).await? == "high");
            // ...and changing the parent leaves both forks alone.
            server.set_priority(&parent, "urgent").await?;
            ensure!(server.priority(&parent).await? == "urgent");
            ensure!(
                server.priority(&branch).await? == "low",
                "the REST fork keeps its own level"
            );
            ensure!(
                server.priority(agent_fork).await? == "high",
                "the agent fork keeps the level it inherited"
            );
            server.set_priority(agent_fork, "normal").await?;
            ensure!(server.priority(agent_fork).await? == "normal");
            ensure!(server.priority(&parent).await? == "urgent");
            Ok(())
        }
        .await;
        server.stop().await;
        outcome
    }
    .await;
    conclude(run, result).await
}

// ---------------------------------------------------------------------------
// live_agent_fork_cache_read
// ---------------------------------------------------------------------------

/// Opt-in, real provider: where the matrix expects a match (Claude Code's
/// process fork), the fork's first response reports cache-read tokens covering
/// the inherited prefix; the Codex rows record whether theirs does.
///
/// Run with real credentials in the environment (Claude Code's own login or
/// `ANTHROPIC_API_KEY`; Codex's login or `OPENAI_API_KEY`):
///
/// ```bash
/// AH_LIVE_AGENT_FORK=1 just test-rust-single live_agent_fork_cache_read -- --run-ignored all
/// ```
///
/// Follows this crate's convention for live provider tests (`live_grok.rs`):
/// ignored by default, and refusing to run without its opt-in variable.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "opt-in live provider test; run with AH_LIVE_AGENT_FORK=1 and real credentials"]
async fn live_agent_fork_cache_read() -> Result<()> {
    init_logging();
    ensure!(
        std::env::var("AH_LIVE_AGENT_FORK").as_deref() == Ok("1"),
        "live_agent_fork_cache_read requires AH_LIVE_AGENT_FORK=1"
    );
    let work = tempfile::tempdir()?;
    let work_path = dunce::canonicalize(work.path())?;

    // Claude Code, against the provider, with the user's own login.
    let claude = require_binary("claude")?;
    // A prefix long enough to be cacheable (Anthropic's minimum is 512-4096
    // tokens depending on the model); Claude Code's own system prompt and
    // tools exceed it on their own.
    let session = uuid::Uuid::new_v4().to_string();
    let print = |args: Vec<String>, prompt: &'static str| {
        let claude = claude.clone();
        let work_path = work_path.clone();
        async move {
            let mut command = tokio::process::Command::new(&claude);
            command
                .args(&args)
                .arg(prompt)
                .current_dir(&work_path)
                .stdin(std::process::Stdio::null());
            let output = command.output().await?;
            ensure!(
                output.status.success(),
                "claude failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            Ok::<serde_json::Value, anyhow::Error>(serde_json::from_slice(&output.stdout)?)
        }
    };
    let base = |extra: &[&str]| {
        let mut args: Vec<String> = ["-p", "--output-format", "json", "--model", CLAUDE_MODEL]
            .iter()
            .map(|s| s.to_string())
            .collect();
        args.extend(extra.iter().map(|s| s.to_string()));
        args
    };
    print(
        base(&["--session-id", &session]),
        "Reply with the single word ONE.",
    )
    .await?;
    let parent_last = print(
        base(&["--resume", &session]),
        "Reply with the single word TWO.",
    )
    .await?;
    let fork = print(
        base(&[
            "--resume",
            &session,
            "--fork-session",
            "--no-session-persistence",
        ]),
        "Reply with the single word FORK.",
    )
    .await?;
    let tokens = |value: &serde_json::Value, key: &str| {
        value
            .pointer(&format!("/usage/{key}"))
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0)
    };
    let inherited = tokens(&parent_last, "cache_read_input_tokens")
        + tokens(&parent_last, "cache_creation_input_tokens");
    let fork_read = tokens(&fork, "cache_read_input_tokens");
    info!(inherited, fork_read, "Claude Code process fork cache read");
    ensure!(
        inherited > 0 && fork_read >= inherited,
        "the fork read the parent's cached prefix: read {fork_read} of {inherited} inherited tokens"
    );

    // Codex: record, do not assert (the matrix does not expect a match).
    if let Ok(codex) = require_binary("codex") {
        let run = |args: Vec<String>| {
            let codex = codex.clone();
            let work_path = work_path.clone();
            async move {
                let output = tokio::process::Command::new(&codex)
                    .args(&args)
                    .current_dir(&work_path)
                    .stdin(std::process::Stdio::null())
                    .output()
                    .await?;
                Ok::<String, anyhow::Error>(String::from_utf8_lossy(&output.stdout).to_string())
            }
        };
        let first = run(vec![
            "exec".into(),
            "--skip-git-repo-check".into(),
            "--json".into(),
            "Reply ONE".into(),
        ])
        .await?;
        let thread = first
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find_map(|event| {
                event.get("thread_id").and_then(serde_json::Value::as_str).map(str::to_string)
            });
        if let Some(thread) = thread {
            for ephemeral in [true, false] {
                let mut args: Vec<String> = vec![
                    "exec".into(),
                    "--skip-git-repo-check".into(),
                    "--json".into(),
                    "fork".into(),
                ];
                if ephemeral {
                    args.push("--ephemeral".into());
                }
                args.extend([thread.clone(), "Reply FORK".into()]);
                let out = run(args).await?;
                let cached = out
                    .lines()
                    .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                    .find_map(|event| {
                        event
                            .pointer("/usage/cached_input_tokens")
                            .and_then(serde_json::Value::as_u64)
                    });
                info!(
                    ephemeral,
                    ?cached,
                    "Codex process fork cached input tokens (recorded, not asserted)"
                );
            }
        } else {
            bail!("codex exec printed no thread id: {first}");
        }
    }
    Ok(())
}
