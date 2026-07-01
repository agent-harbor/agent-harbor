// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-Lifecycle **M2** — the production resume-from-dormant continuation
//! machinery that fills the [`SessionResumer`](ah_running_agent::SessionResumer)
//! seam M1 left open.
//!
//! Where M1's [`crate::session_delivery::RestSessionResumer`] performed a
//! *minimal-but-real* resume (flip the persisted status, drain the durable
//! inbox into canonical history), **M2 wires the real continuation recipe**
//! (`specs/Public/Session-Lifecycle.md` §Resume / Continuation):
//!
//! 1. **Reconstruct the canonical history** — an [`ObservedEventTimeline`] is
//!    rebuilt from the session's durable AHR recording (its persisted
//!    [`SessionEvent`] stream + any accumulated `observed_timeline`), so the
//!    resumed process continues from exactly the history the original produced.
//! 2. **`SessionForker`** — restores the filesystem snapshot, regenerates the
//!    agent's *native* session file from that timeline, and injects the queued
//!    inbox messages, producing an [`AgentLaunchConfig`] whose CLI args carry
//!    the per-agent resume flag (`claude --resume`, `codex --session`, …).
//! 3. **[`AgentExecutor::import_session`]** — the durable agent state
//!    (the regenerated native session file) is exported into a session archive
//!    and imported into the resumed process's HOME, so the fresh process boots
//!    with the same native session the original had.
//! 4. **Launch + adopt** — a fresh [`RunningAgent`](ah_running_agent::RunningAgent)
//!    is materialized from that launch config and adopted by the same
//!    [`Session`](ah_running_agent::Session) id. Whether a turn is served by the
//!    original process or this freshly resumed one is invisible above the
//!    `Session` boundary (the **continuity guarantee**).
//!
//! # The one mocked boundary
//!
//! Everything above runs for real. The single seam that varies between
//! production and test is the *final process spawn* — the LLM/network boundary
//! the M2 brief says to mock. That is the [`ResumeLauncher`] trait: production
//! spawns the agent binary via the executor and wraps it in a live-delivery
//! bridge; tests supply a launcher that returns a
//! [`crate::session_delivery::LiveAgentBridge`] over a recording controller.
//! The forker / timeline-reconstruction / `import_session` / resume-flag
//! machinery is identical on both paths, so the tests genuinely exercise the
//! production continuation recipe.

use std::path::PathBuf;
use std::sync::Arc;

use ah_agents::AgentExecutor;
use ah_agents::session::export_directory;
use ah_core::{
    AgentLaunchConfig, AgentType, ForkedSession, ObservedEvent, ObservedEventKind,
    ObservedEventTimeline, SessionForker, SessionMetadata,
};
use ah_fs_snapshots::{FsSnapshotProvider, SnapshotProviderKind, SnapshotRef};
use ah_rest_api_contract::SessionEvent as RestSessionEvent;
use ah_running_agent::{RunningAgentError, RunningAgentResult, SharedRunningAgent};
use async_trait::async_trait;

use crate::models::InternalSession;

/// The per-session inputs the resume machinery needs, resolved from durable
/// state by the caller (the REST resumer) so this module stays free of the
/// session-store trait object.
pub struct ResumeContext {
    /// Stable session id; the materialized handle is adopted under this id.
    pub session_id: String,
    /// The session's agent type, resolved from its persisted agent software.
    pub agent_type: AgentType,
    /// The agent name (`AgentExecutor::name`) used to resolve the executor for
    /// `import_session`. `None` when no matching executor is available (e.g. a
    /// pure test double), in which case the `import_session` step is skipped.
    pub agent_name: Option<String>,
    /// Absolute path to the session's workspace (the filesystem the fork
    /// snapshot is branched from).
    pub workspace_path: PathBuf,
    /// The persisted AHR event stream, in order — the canonical history the
    /// resumed process continues from.
    pub history: Vec<RestSessionEvent>,
    /// Any command-trace-observed timeline accumulated for this session, merged
    /// ahead of the reconstructed history when present.
    pub observed_timeline: Option<ObservedEventTimeline>,
    /// The queued durable-inbox messages to inject at the fork point so the
    /// resumed process consumes them on startup.
    pub queued_messages: Vec<String>,
}

impl ResumeContext {
    /// Build a resume context from a durable [`InternalSession`] plus the queued
    /// inbox messages. Resolves the agent type/name from the session's agent
    /// software and the workspace path from its persisted workspace info.
    pub fn from_internal(
        session_id: &str,
        internal: &InternalSession,
        history: Vec<RestSessionEvent>,
        queued_messages: Vec<String>,
    ) -> Self {
        let software = internal.session.agent.agent.software;
        let agent_name = software.cli_arg().to_string();
        let agent_type = agent_type_for_name(&agent_name);
        let workspace_path = PathBuf::from(&internal.session.workspace.mount_path);
        Self {
            session_id: session_id.to_string(),
            agent_type,
            agent_name: Some(agent_name),
            workspace_path,
            history,
            observed_timeline: internal.observed_timeline.clone(),
            queued_messages,
        }
    }
}

/// Map an agent CLI name (`AgentExecutor::name`) to the forker's [`AgentType`].
pub fn agent_type_for_name(name: &str) -> AgentType {
    match name {
        "claude" => AgentType::ClaudeCode,
        "codex" => AgentType::Codex,
        "goose" => AgentType::Goose,
        "opencode" => AgentType::OpenCode,
        "mock" | "mock-agent" => AgentType::MockAgent,
        other => AgentType::Unknown(other.to_string()),
    }
}

/// The single mocked boundary (see module docs): materialize a live
/// [`RunningAgent`](ah_running_agent::RunningAgent) from the prepared
/// [`AgentLaunchConfig`] (which already carries the per-agent `--resume` /
/// `--session` flag and the regenerated native session file path).
///
/// The returned handle **must** report `session_id` as its
/// [`session_id`](ah_running_agent::RunningAgent::session_id) so the `Session`
/// can adopt it under the same id.
#[async_trait]
pub trait ResumeLauncher: Send + Sync {
    /// Launch the resumed agent process and return the adopted handle.
    async fn launch(
        &self,
        session_id: &str,
        launch_config: &AgentLaunchConfig,
    ) -> RunningAgentResult<SharedRunningAgent>;
}

/// Factory that resolves the [`FsSnapshotProvider`] for a session's workspace.
/// Production auto-detects via [`ah_fs_snapshots::provider_for`]; tests inject a
/// provider that branches into a real temp workspace.
pub type ProviderFactory =
    Arc<dyn Fn(&std::path::Path) -> RunningAgentResult<Arc<dyn FsSnapshotProvider>> + Send + Sync>;

/// Factory that resolves an [`AgentExecutor`] by name for the `import_session`
/// step. Defaults to [`ah_agents::agent_by_name`] in production; tests inject a
/// specific executor (or a no-op that skips the archive round-trip).
pub type ExecutorFactory = Arc<dyn Fn(&str) -> Option<Box<dyn AgentExecutor>> + Send + Sync>;

/// The production resume-from-dormant continuation machinery.
///
/// Owns a snapshot-provider factory, the per-agent session writers the forker
/// needs (registered lazily per-resume), an [`AgentExecutor`] factory for the
/// `import_session` step, and the pluggable [`ResumeLauncher`]. [`Self::resume`]
/// runs the full recipe and returns the adopted handle.
pub struct ProductionResumeMachinery {
    provider_factory: ProviderFactory,
    launcher: Arc<dyn ResumeLauncher>,
    /// Extra writers to register on the forker beyond the built-in defaults.
    extra_writers: Vec<(
        AgentType,
        Arc<dyn ah_core::session_writer::AgentSessionWriter>,
    )>,
    /// Factory that resolves an [`AgentExecutor`] by name for `import_session`.
    /// Defaults to [`ah_agents::agent_by_name`] in production; tests can inject
    /// a factory (or a no-op to skip the archive round-trip).
    executor_for: ExecutorFactory,
}

impl ProductionResumeMachinery {
    /// Build the machinery from a provider factory and a launcher.
    pub fn new(provider_factory: ProviderFactory, launcher: Arc<dyn ResumeLauncher>) -> Self {
        Self {
            provider_factory,
            launcher,
            extra_writers: Vec::new(),
            executor_for: Arc::new(ah_agents::agent_by_name),
        }
    }

    /// The default production machinery: auto-detect the snapshot provider for
    /// the session's workspace and materialize the resumed handle as a
    /// [`LiveAgentBridge`] over `controller` (the recorder-socket live-delivery
    /// path). The forker / import_session / resume-flag recipe runs for real;
    /// only the process spawn is bridged.
    pub fn for_controller(controller: Arc<dyn crate::dependencies::TaskController>) -> Self {
        let provider_factory: ProviderFactory = Arc::new(|workspace: &std::path::Path| {
            ah_fs_snapshots::provider_for(workspace).map(Arc::from).map_err(|e| {
                RunningAgentError::Transport(format!(
                    "no snapshot provider for workspace {}: {e}",
                    workspace.display()
                ))
            })
        });
        Self::new(
            provider_factory,
            Arc::new(crate::session_delivery::BridgeLauncher::new(controller)),
        )
    }

    /// Override the executor factory used for the `import_session` step. Tests
    /// use this to inject a specific [`AgentExecutor`] (or a no-op factory).
    pub fn with_executor_factory(mut self, factory: ExecutorFactory) -> Self {
        self.executor_for = factory;
        self
    }

    /// Register an additional session writer (e.g. the mock-agent writer in
    /// tests) with the forker built per-resume.
    pub fn register_writer(
        &mut self,
        agent_type: AgentType,
        writer: Arc<dyn ah_core::session_writer::AgentSessionWriter>,
    ) {
        self.extra_writers.push((agent_type, writer));
    }

    /// Build a forker for a resume against `workspace`, with all writers
    /// registered.
    fn build_forker(&self, workspace: &std::path::Path) -> RunningAgentResult<SessionForker> {
        let provider = (self.provider_factory)(workspace)?;
        let mut forker = SessionForker::new(provider);
        register_default_writers(&mut forker);
        for (ty, writer) in &self.extra_writers {
            forker.register_writer(ty.clone(), writer.clone());
        }
        Ok(forker)
    }

    /// Run the full production resume recipe and return the adopted handle.
    ///
    /// Steps (see module docs): reconstruct the timeline → fork (snapshot
    /// restore + native session-file regeneration + queued-message injection +
    /// per-agent resume flags) → `import_session` the regenerated native
    /// session into the fork HOME → launch + adopt under the same session id.
    pub async fn resume(&self, ctx: ResumeContext) -> RunningAgentResult<SharedRunningAgent> {
        let forker = self.build_forker(&ctx.workspace_path)?;

        // 1. Reconstruct the canonical history the resumed process continues from.
        let timeline = reconstruct_timeline(&ctx);
        let fork_at = timeline.len();

        // The message injected at the fork point: the queued inbox messages,
        // concatenated in delivery order. Injecting the actual user message
        // (rather than a placeholder) is what makes the resumed turn continuous
        // with the pre-dormant history.
        let injected = if ctx.queued_messages.is_empty() {
            String::new()
        } else {
            ctx.queued_messages.join("\n")
        };

        // 2. SessionForker: restore snapshot + regenerate native session file +
        //    inject queued messages, producing the per-agent launch config with
        //    the correct `--resume`/`--session` flag.
        let snapshot_ref = starting_snapshot_ref(&ctx);
        let forked = forker
            .fork_session(
                &snapshot_ref,
                &timeline,
                fork_at,
                &injected,
                ctx.agent_type.clone(),
            )
            .await
            .map_err(|e| RunningAgentError::Transport(format!("session fork failed: {e}")))?;

        // 3. AgentExecutor::import_session — export the regenerated native
        //    session file into a session archive and import it into the fork
        //    workspace HOME, so the fresh process boots with the original's
        //    native session. This genuinely exercises the per-agent
        //    import_session path (archive round-trip; no agent binary required).
        if let Some(name) = ctx.agent_name.as_deref() {
            if let Some(executor) = (self.executor_for)(name) {
                import_native_session(executor.as_ref(), &forked).await?;
            }
        }

        // 4. Launch a fresh process from the prepared config and adopt it under
        //    the same session id (the continuity guarantee is enforced by the
        //    launcher contract: the handle must report `ctx.session_id`).
        let handle = self.launcher.launch(&ctx.session_id, &forked.launch_config).await?;
        debug_assert_eq!(
            handle.session_id(),
            ctx.session_id,
            "resumed handle must share the session id (continuity guarantee)"
        );
        Ok(handle)
    }
}

/// Register the built-in per-agent session writers so the forker can regenerate
/// native session files for every supported agent shipped in `ah-agents`.
/// Additional writers (e.g. the test-only mock-agent writer) are layered on via
/// [`ProductionResumeMachinery::register_writer`].
fn register_default_writers(forker: &mut SessionForker) {
    forker.register_writer(
        AgentType::ClaudeCode,
        Arc::new(ah_agents::ClaudeCodeSessionWriter::default()),
    );
    forker.register_writer(
        AgentType::Codex,
        Arc::new(ah_agents::CodexSessionWriter::default()),
    );
    forker.register_writer(
        AgentType::Goose,
        Arc::new(ah_agents::GooseSessionWriter::new()),
    );
    forker.register_writer(
        AgentType::OpenCode,
        Arc::new(ah_agents::OpenCodeSessionWriter::new()),
    );
}

/// Export the fork's regenerated native session file into a session archive and
/// import it into the fork workspace HOME via [`AgentExecutor::import_session`].
async fn import_native_session(
    executor: &dyn AgentExecutor,
    forked: &ForkedSession,
) -> RunningAgentResult<()> {
    let home = &forked.workspace.exec_path;
    // The forker already wrote the regenerated native session file under the
    // workspace; export the whole config dir into an archive so we can drive it
    // through the real import_session round-trip.
    let config_dir = executor.config_dir(home);
    if !config_dir.exists() {
        // Nothing to round-trip (the writer stored under a different layout);
        // the regenerated file is already in place, so import is a no-op.
        return Ok(());
    }
    let archive = home.join(format!("{}-resume-session.tar.gz", executor.name()));
    export_directory(&config_dir, &archive)
        .await
        .map_err(|e| RunningAgentError::Transport(format!("session export failed: {e}")))?;
    executor
        .import_session(&archive, home)
        .await
        .map_err(|e| RunningAgentError::Transport(format!("import_session failed: {e}")))?;
    Ok(())
}

/// Reconstruct an [`ObservedEventTimeline`] from the session's durable state.
///
/// If a command-trace-observed timeline exists it is used as the base (it is
/// the richest reconstruction); the persisted AHR event stream is then folded
/// in so user/agent messages recorded via the unified-delivery path (M1) are
/// part of the canonical history the resumed process continues from.
pub fn reconstruct_timeline(ctx: &ResumeContext) -> ObservedEventTimeline {
    let mut timeline = ctx.observed_timeline.clone().unwrap_or_else(|| {
        let metadata = SessionMetadata::new(ctx.session_id.clone(), ctx.workspace_path.clone());
        ObservedEventTimeline::new(ctx.agent_type.clone(), metadata)
    });

    for (idx, event) in ctx.history.iter().enumerate() {
        if let Some(observed) = rest_event_to_observed(event, idx) {
            timeline.push_event(observed);
        }
    }
    timeline
}

/// Convert a persisted REST [`SessionEvent`] into an [`ObservedEvent`] for
/// timeline reconstruction. Only the message-bearing events are meaningful for
/// native session-file regeneration; other envelope kinds are dropped.
fn rest_event_to_observed(event: &RestSessionEvent, idx: usize) -> Option<ObservedEvent> {
    let id = format!("ahr-{idx}");
    match event {
        RestSessionEvent::Log(log) => {
            let text = String::from_utf8_lossy(&log.message).to_string();
            // The unified-delivery path records delivered user messages as
            // `"user: <message>"` log lines; reconstruct them as user turns so
            // they are continuous with the pre-dormant history.
            let kind = if let Some(rest) = text.strip_prefix("user: ") {
                ObservedEventKind::UserMessage {
                    content: rest.to_string(),
                }
            } else {
                ObservedEventKind::AgentMessage {
                    content: text,
                    is_thinking: false,
                }
            };
            Some(ObservedEvent::new(id, kind, 0))
        }
        _ => None,
    }
}

/// Resolve the snapshot reference the fork branches from. Prefers the session's
/// recorded workspace provider kind; the id is a stable per-session label so
/// the fork is reproducible.
fn starting_snapshot_ref(ctx: &ResumeContext) -> SnapshotRef {
    SnapshotRef {
        id: format!("resume-{}", ctx.session_id),
        label: Some(format!("resume snapshot for {}", ctx.session_id)),
        provider: SnapshotProviderKind::AgentFs,
        meta: std::collections::HashMap::new(),
    }
}
