// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah session new --seed-from <SESSION_ID>`: an ordinary, long-lived session
//! that starts with another session's history
//! (`specs/Persistent-Agents.md` § Seeding a session; `specs/CLI/session.md`,
//! `--seed-from`; `specs/Agent-Session-Supervision.md` §7.3, the second
//! consumer of `AhrImportCapability`).
//!
//! The history is the parent's recording (its AHR) up to its **latest
//! completed turn**, imported into the agent the launch runs through that
//! agent's `AhrImportCapability`: the reader every import uses
//! ([`crate::session_file_cmd::ahr_events_to_timeline_with_coverage`]) and the
//! agent's production session writer
//! ([`crate::session_resume_archived::generate_resumable_session`]), whether
//! or not the agent is the parent's. No process or in-process fork is made,
//! and nothing is written to the parent.
//!
//! A launch runs three steps, split across the processes of a launch:
//!
//! 1. [`plan_seed`], before anything is provisioned or detached: the parent's
//!    recording is downloaded from the server that resolved its handle, cut
//!    at its latest completed turn ([`cut_to_latest_completed_turn`]) and
//!    judged by the import preflight under the default context policy, with
//!    the one waiver the spec grants ([`seed_waives`]). It writes nothing the
//!    launch keeps (the download lives in a temporary directory), so a
//!    refusal leaves no trace. The plan pins the cut for the process that
//!    made it. A detached launch (and a foreground one a terminal views)
//!    re-executes its argv in a child, which plans again, so there a parent
//!    that kept working in between is cut at its newer latest completed turn.
//! 2. [`write_seed`], in the process that starts the recorder: the seeded
//!    session is generated as a fresh native session (a fresh native ID) and
//!    written in a fresh directory inside the launch's working directory
//!    (`<cwd>/.ah-seed-<uuid>/`), which is where the launcher takes a seeded
//!    session from (`specs/Agent-Time-Travel.md`: "a session file inside the
//!    directory it launches in"). The agent is then launched in resume mode
//!    over it (`--resume-session-file`, the registry's resume arguments), and
//!    the launcher removes the directory once it has carried the session into
//!    the agent's home (`AgentStartArgs::seed_dir`).
//! 3. The seeded session's row names the parent as `forkedFrom`
//!    (`forked_from_session_id`) with its import record under
//!    [`SEEDED_FROM_RUNTIME_KEY`] in `runtime_config`, and inherits the
//!    parent's account affinity ([`seed_affinity`]): the launch then re-binds
//!    the parent's account when its repository policy permits it, as a
//!    continuation does.
//!
//! The parent's affinity is its **account handoff** as the recording carries
//! it at the cut ([`recorded_handoff`]; FM2 Spec Changes record 20,
//! `specs/Persistent-Agents.md` § Seeding a session, "A seeded parent's
//! history exposure"): the seed reads nothing else of the parent's server for
//! it, so a parent of this machine's daemon and a parent on another server
//! hand over the same set. A recording that `ah session import` converted
//! carries one too (FM2 Spec Changes record 24: an account-less handoff with
//! the import's workspace facts), so an imported session seeds like any
//! other. A recording whose cut carries no handoff (one written before
//! recordings carried it, or one no handoff writer produced) is refused
//! ([`no_account_handoff`]; FM2 Spec Changes record 22): the exposure is not
//! derived from anything else, such as the parent's row in a daemon database
//! or the account the server's session view names.

use std::path::{Path, PathBuf};

use ah_agents::ahr_import::{AhrImportRefusal, continuation_target};
use ah_agents::session_identity::IdentityOverrides;
use ah_domain_types::{AgentSoftware, AhrImportMode, SessionAccountAffinity};
use ah_recorder::AhrEvent;
use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;

use crate::rest_cli::RestTarget;
use crate::session_file_cmd::{
    AhrReadCoverage, ConvertOutput, SessionFileAgent, latest_completed_turn_cut, read_ahr_events,
    target_output_path, write_session_content,
};
use crate::session_resume_archived::{
    AhrImportPreflight, GeneratedSession, artifact_digest, download_recording,
    fresh_native_session_id, generate_resumable_session, preflight_continuation_events,
};

/// The refusal of a recording with no completed turn (`specs/Persistent-Agents.md`
/// § Seeding a session).
pub const NO_COMPLETED_TURN: &str = "the session has no completed turn to seed from";

/// The `runtime_config` key of a seeded session's import record.
pub const SEEDED_FROM_RUNTIME_KEY: &str = "seededFrom";

/// The name prefix of the directory a seed is written in, inside the launch's
/// working directory.
pub const SEED_DIR_PREFIX: &str = ".ah-seed-";

/// Whether a seed is admitted despite `refusal` of its import preflight: a
/// seed into an agent from a session of the **same** agent is exempt from the
/// refusal of a `structured_context` import whose target's context limit is
/// undeclared, and from nothing else (`specs/Persistent-Agents.md` § Seeding a
/// session, "Another agent, and the context policy"; FM2 Spec Changes record
/// 7). A cross-agent seed, a lossy `structured_context` result and a `replay`
/// result stay refused. That the exemption covers only the context-limit
/// refusal was confirmed by the operator on 2026-11-29; it is this one
/// predicate so that the reading is changed in one place.
#[must_use]
pub fn seed_waives(refusal: &AhrImportRefusal, same_agent: bool) -> bool {
    same_agent && matches!(refusal, AhrImportRefusal::ContextLimitUndeclared { .. })
}

/// The prefix of `events` a seed takes, and its covered sequence: the
/// recording up to its latest completed turn
/// ([`crate::session_file_cmd::latest_completed_turn_cut`]).
///
/// # Errors
///
/// [`NO_COMPLETED_TURN`] for a recording with no completed turn, or a payload
/// the reader cannot decode.
pub fn cut_to_latest_completed_turn(mut events: Vec<AhrEvent>) -> Result<(Vec<AhrEvent>, u64)> {
    let Some((end, covered)) = latest_completed_turn_cut(&events)? else {
        bail!(NO_COMPLETED_TURN);
    };
    events.truncate(end);
    Ok((events, covered))
}

/// The refusal of a seed from `session_id`'s recording when its cut carries
/// no account handoff (`specs/Persistent-Agents.md` § Seeding a session; FM2
/// Spec Changes record 22).
#[must_use]
pub fn no_account_handoff(session_id: &str) -> String {
    format!(
        "the recording of session {session_id} carries no account handoff, so the history \
         exposure a seed inherits is unknown and the session cannot be seeded from"
    )
}

/// The session a seed is taken from, as the server that resolved its handle
/// describes it.
#[derive(Debug, Clone, Default)]
pub struct SeedSource {
    /// The parent's session ID.
    pub session_id: String,
    /// The parent's agent, when it is one an AHR can be imported from or
    /// into; `None` when the server names another or none.
    pub agent: Option<SessionFileAgent>,
}

/// A seed that passed its preflight and is pinned to its cut: what
/// [`plan_seed`] returns and [`write_seed`] writes. Nothing of it is in the
/// launch's working directory or any agent store yet.
pub struct SeedPlan {
    /// The parent.
    pub source: SeedSource,
    /// The agent the seeded session runs.
    pub target: SessionFileAgent,
    /// The parent's recording as downloaded (the reader names the session
    /// from its path, and every message names it).
    pub ahr: PathBuf,
    /// The recording up to its latest completed turn.
    pub events: Vec<AhrEvent>,
    /// The cut's highest `event_idx`.
    pub covered_event_seq: u64,
    /// The parent's account handoff as the recording carries it at the cut
    /// ([`recorded_handoff`]), which the seeded row inherits
    /// ([`seed_affinity`]).
    pub affinity: SessionAccountAffinity,
    /// What the preflight read: the capability and the coverage.
    pub preflight: AhrImportPreflight,
    /// Holds the download; removed with the plan.
    _download: Option<tempfile::TempDir>,
}

impl std::fmt::Debug for SeedPlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SeedPlan")
            .field("parent", &self.source.session_id)
            .field("target", &self.target)
            .field("covered_event_seq", &self.covered_event_seq)
            .finish_non_exhaustive()
    }
}

impl SeedPlan {
    /// Whether the seed comes from a session of the agent it runs.
    #[must_use]
    pub fn same_agent(&self) -> bool {
        self.source.agent == Some(self.target)
    }

    /// The import record of this seed, before its artifact is written.
    #[must_use]
    pub fn record(&self) -> SeededFrom {
        SeededFrom {
            parent_session_id: self.source.session_id.clone(),
            mode: self.preflight.capability.mode,
            source_agent: self.source.agent.map(|agent| agent.as_str().to_string()),
            target_agent: self.target.as_str().to_string(),
            covered_event_seq: self.covered_event_seq,
            capability_revision: self.preflight.capability.registry_revision.clone(),
            artifact_digest: None,
            lossless: self.preflight.coverage.lossless(),
            native_session_id: None,
        }
    }

    /// The fields a seeded launch adds to the one JSON object its `--json`
    /// prints: `seededFrom`, the import record ([`Self::record`]), and
    /// `coverage`, the import's coverage (`specs/Persistent-Agents.md`
    /// § Seeding a session; FM2 Spec Changes record 18, approved 2026-12-01).
    /// They are folded into the launcher's own object, never printed as a
    /// line of their own, so a `--json` caller reads one document.
    ///
    /// # Errors
    ///
    /// The record or the coverage cannot be serialized.
    pub fn launch_json_fields(&self) -> Result<serde_json::Map<String, serde_json::Value>> {
        let mut fields = serde_json::Map::new();
        fields.insert(
            SEEDED_FROM_RUNTIME_KEY.to_string(),
            serde_json::to_value(self.record()).context("serializing the seed's import record")?,
        );
        fields.insert(
            "coverage".to_string(),
            serde_json::to_value(&self.preflight.coverage)
                .context("serializing the seed's import coverage")?,
        );
        Ok(fields)
    }

    /// The stderr line a lossy seed prints, or `None` for a lossless one
    /// (`note: seeded from <id> (<source agent> → <target agent>) is lossy:
    /// <losses>`).
    #[must_use]
    pub fn loss_note(&self) -> Option<String> {
        let coverage = &self.preflight.coverage;
        if coverage.lossless() {
            return None;
        }
        Some(format!(
            "note: seeded from {} ({} → {}) is lossy: {}",
            self.source.session_id,
            self.source.agent.map_or("an unknown agent", SessionFileAgent::as_str),
            self.target.as_str(),
            describe_losses(coverage)
        ))
    }
}

/// The losses of an import, as the loss notice lists them: the events the
/// read left out (raw native records, event types with no timeline form) and
/// those the target's writer loses, each with its count.
#[must_use]
pub fn describe_losses(coverage: &AhrReadCoverage) -> String {
    let mut losses = Vec::new();
    if coverage.raw_native_records > 0 {
        losses.push(format!(
            "{} raw native records",
            coverage.raw_native_records
        ));
    }
    for (event_type, count) in &coverage.not_imported {
        losses.push(format!("{count} `{event_type}` events not imported"));
    }
    for (loss, count) in &coverage.writer_losses {
        losses.push(format!("{count} `{loss}` events the writer loses"));
    }
    if losses.is_empty() {
        "part of the recording does not reach the session".to_string()
    } else {
        losses.join(", ")
    }
}

/// A seeded session's import record, stored on its row under
/// [`SEEDED_FROM_RUNTIME_KEY`] (`specs/Persistent-Agents.md` § Seeding a
/// session, "Where it runs and what is recorded": the import's mode, agents,
/// covered sequence, capability revision and artifact digest).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SeededFrom {
    /// The parent, which the row also names as `forkedFrom`.
    pub parent_session_id: String,
    /// The import mode of the target's capability.
    pub mode: AhrImportMode,
    /// The parent's agent (`claude-code`, `codex`, …), when known.
    pub source_agent: Option<String>,
    /// The agent the seeded session runs.
    pub target_agent: String,
    /// The highest AHR `event_idx` the seed covers.
    pub covered_event_seq: u64,
    /// The registry revision the capability was read from.
    pub capability_revision: String,
    /// `sha256:<hex>` of the seed's session file as written.
    pub artifact_digest: Option<String>,
    /// Every agent event of the cut reached the seeded session.
    pub lossless: bool,
    /// The seeded session's agent-native ID.
    pub native_session_id: Option<String>,
}

/// The import-capable agent `software` names, if any.
#[must_use]
pub fn session_file_agent_of(software: AgentSoftware) -> Option<SessionFileAgent> {
    ah_core::AgentType::from_software(software)
        .as_ref()
        .and_then(SessionFileAgent::from_agent_type)
}

/// Preflight a seed from the recording at `ahr` into `target`: the target's
/// capability first (an agent that is no continuation target is refused
/// before the recording is read), then the cut, then the import preflight
/// under the default context policy with [`seed_waives`]. Writes nothing.
/// The cut must carry the parent's account handoff, which the plan takes as
/// the parent's affinity.
///
/// # Errors
///
/// The refusal, [`NO_COMPLETED_TURN`], [`no_account_handoff`] for a cut that
/// carries no account handoff, or a recording that cannot be read.
pub fn plan_seed_from_file(
    ahr: &Path,
    source: SeedSource,
    target: SessionFileAgent,
) -> Result<SeedPlan> {
    let capability = continuation_target(&target.to_agent_type())?;
    let events = read_ahr_events(ahr)?;
    let (events, covered_event_seq) = cut_to_latest_completed_turn(events)?;
    let Some(affinity) = recorded_handoff(&events) else {
        bail!(no_account_handoff(&source.session_id));
    };
    // The handoff goes to the seeded row, not to the agent's history, so its
    // events are consumed here rather than counted as import losses.
    let events = without_account_handoffs(events);
    let same_agent = source.agent == Some(target);
    let preflight = preflight_continuation_events(ahr, &events, target, capability, |refusal| {
        seed_waives(refusal, same_agent)
    })
    .with_context(|| {
        format!(
            "cannot seed a {} session from {}",
            target.as_str(),
            source.session_id
        )
    })?;
    Ok(SeedPlan {
        source,
        target,
        ahr: ahr.to_path_buf(),
        events,
        covered_event_seq,
        affinity,
        preflight,
        _download: None,
    })
}

/// Step 1 of the module documentation: describe the parent `session_id` on
/// `server`, download its recording into a temporary directory and preflight
/// the seed into `target`.
///
/// # Errors
///
/// `target` is no continuation target (refused before the server is asked),
/// the parent is not on `server` or has no recording, its recording carries
/// no account handoff, or the preflight refuses the seed.
pub async fn plan_seed(
    server: &RestTarget,
    session_id: &str,
    target: AgentSoftware,
) -> Result<SeedPlan> {
    let target_agent = match session_file_agent_of(target) {
        Some(agent) => agent,
        None => {
            let agent_type = ah_core::AgentType::from_software(target)
                .ok_or_else(|| anyhow!("{} cannot be seeded", target.display_name()))?;
            continuation_target(&agent_type)?;
            bail!("{} cannot be seeded", target.display_name());
        }
    };
    continuation_target(&target_agent.to_agent_type())?;
    let source = describe_parent(server, session_id).await?;
    let download = tempfile::Builder::new()
        .prefix("ah-seed-download-")
        .tempdir()
        .context("creating a temporary directory for the parent's recording")?;
    let ahr = download.path().join(format!("{session_id}.ahr"));
    download_recording(server, session_id, &ahr).await?;
    let mut plan = plan_seed_from_file(&ahr, source, target_agent)?;
    plan._download = Some(download);
    Ok(plan)
}

/// The parent as `server` describes it: its agent. Its account affinity
/// comes from its recording ([`plan_seed_from_file`]), not from the view.
async fn describe_parent(server: &RestTarget, session_id: &str) -> Result<SeedSource> {
    let route = format!(
        "/api/v1/sessions/{}",
        crate::rest_cli::encode_path_segment_path(session_id)
    );
    let base = server.base_url().as_str().trim_end_matches('/').to_string();
    let document = server
        .get_raw_with_status(&route)
        .await
        .with_context(|| format!("cannot reach the server {base} to read session {session_id}"))?;
    match document.status.as_u16() {
        200 => {}
        404 => {
            bail!("session {session_id} was not found on {base}, so there is nothing to seed from")
        }
        status => bail!(
            "reading session {session_id} from {base} failed with HTTP {status}: {}",
            String::from_utf8_lossy(&document.bytes)
        ),
    }
    let view: serde_json::Value = serde_json::from_slice(&document.bytes)
        .with_context(|| format!("{base} answered session {session_id} with no JSON"))?;
    let agent = view
        .pointer("/agent/agent/software")
        .or_else(|| view.pointer("/agent/software"))
        .cloned()
        .and_then(|value| serde_json::from_value::<AgentSoftware>(value).ok())
        .and_then(session_file_agent_of);
    Ok(SeedSource {
        session_id: session_id.to_string(),
        agent,
    })
}

/// The parent's account handoff as `events` (its recording up to the cut)
/// carry it, as the affinity a seed inherits: the last
/// `SessionAccountHandoff` with the account of any `SessionAccountSwitched`
/// after it ([`ah_rest_api_contract::replay_account_handoff`]). `None` for a
/// recording that carries no handoff.
#[must_use]
pub fn recorded_handoff(events: &[AhrEvent]) -> Option<SessionAccountAffinity> {
    let decoded: Vec<ah_rest_api_contract::SessionEvent> =
        events.iter().filter_map(account_session_event).collect();
    ah_rest_api_contract::replay_account_handoff(&decoded).map(|handoff| handoff.policy())
}

/// The `SessionEvent` an AHR agent event carries, when its payload is one and
/// may be account-bearing: only payloads that name a `session_account_*`
/// type are decoded, so the conversation's events are not parsed twice.
fn account_session_event(event: &AhrEvent) -> Option<ah_rest_api_contract::SessionEvent> {
    const MARKER: &[u8] = b"session_account_";
    let AhrEvent::AgentEvent { payload, .. } = event else {
        return None;
    };
    if !payload.windows(MARKER.len()).any(|window| window == MARKER) {
        return None;
    }
    serde_json::from_slice(payload).ok()
}

/// `events` without the account-handoff events, which the seed consumes
/// ([`recorded_handoff`]) and does not import.
fn without_account_handoffs(mut events: Vec<AhrEvent>) -> Vec<AhrEvent> {
    events.retain(|event| {
        !matches!(
            account_session_event(event),
            Some(ah_rest_api_contract::SessionEvent::SessionAccountHandoff(_))
        )
    });
    events
}

/// The account affinity a seeded session starts with: the parent's, as a
/// fork inherits it (`specs/Credentials-Management.md` § Durable Persistence
/// and Lifecycle Preservation, item 1; `ah_core::resolve_fork_account_affinity`
/// without a child view): its history exposure and allow-lists, and its
/// account bound as `fork_inherited`. The launch then re-binds that account
/// only when its own repository policy permits it, as a continuation's
/// launch does, and fails closed when nothing the combined policy permits is
/// available.
#[must_use]
pub fn seed_affinity(parent: &SessionAccountAffinity, at_ms: u64) -> SessionAccountAffinity {
    let request = ah_core::ForkAccountAffinityRequest {
        parent: parent.clone(),
        child: None,
        unavailable_accounts: Vec::new(),
        at_ms,
    };
    // Without a child view the resolution only copies; it cannot fail.
    ah_core::resolve_fork_account_affinity(&request)
        .unwrap_or_else(|_| parent.inherited_by_fork(at_ms))
}

/// A seed written in the launch's working directory, for the launcher to
/// carry.
#[derive(Debug, Clone)]
pub struct WrittenSeed {
    /// `<cwd>/.ah-seed-<uuid>/`, which the launcher removes after the carry.
    pub dir: PathBuf,
    /// The seed's session file, inside [`Self::dir`].
    pub file: PathBuf,
    /// The agent-native ID the agent resumes.
    pub native_session_id: String,
    /// The agent-native resume arguments (after the launcher's `--`), from
    /// the recovery capability registry.
    pub resume_args: Vec<String>,
    /// The completed import record.
    pub record: SeededFrom,
}

/// Removes a seed directory unless it is disarmed.
struct SeedDirGuard(Option<PathBuf>);

impl Drop for SeedDirGuard {
    fn drop(&mut self) {
        if let Some(dir) = self.0.take() {
            if let Err(error) = std::fs::remove_dir_all(&dir) {
                tracing::warn!(dir = %dir.display(), "could not remove the seed: {error}");
            }
        }
    }
}

/// Step 2 of the module documentation: generate the seeded session from the
/// plan's cut as a fresh native session in `cwd` and write it in a fresh
/// `<cwd>/.ah-seed-<uuid>/` directory. Nothing is written to the parent, to
/// the parent's store or to any agent home.
///
/// # Errors
///
/// The writer fails, or the directory or file cannot be written (the
/// directory is then removed).
pub async fn write_seed(plan: &SeedPlan, cwd: &Path) -> Result<WrittenSeed> {
    write_seed_for_version(plan, cwd, None).await
}

/// [`write_seed`] for the agent version `target_version` names (else the
/// installed agent's, `--target-version` of `ah session resume-ahr`).
///
/// # Errors
///
/// As [`write_seed`].
pub async fn write_seed_for_version(
    plan: &SeedPlan,
    cwd: &Path,
    target_version: Option<&str>,
) -> Result<WrittenSeed> {
    let target = plan.target;
    let overrides = IdentityOverrides {
        // A seed is a new session of its agent: never the parent's native ID.
        session_id: Some(fresh_native_session_id(target)),
        cwd: Some(cwd.to_path_buf()),
        allow_missing_cwd: false,
    };
    let GeneratedSession {
        identity, content, ..
    } = generate_resumable_session(&plan.ahr, &plan.events, target, &overrides, target_version)
        .await?;
    let dir = cwd.join(format!("{SEED_DIR_PREFIX}{}", uuid::Uuid::new_v4()));
    std::fs::create_dir(&dir)
        .with_context(|| format!("creating the seed directory {}", dir.display()))?;
    let mut guard = SeedDirGuard(Some(dir.clone()));
    let session_id = identity.session_id.clone();
    let (file, native_session_id) = match target {
        SessionFileAgent::ClaudeCode => {
            let file = dir.join(format!("{session_id}.jsonl"));
            std::fs::write(&file, &content.bytes)
                .with_context(|| format!("writing the seed {}", file.display()))?;
            (file, session_id)
        }
        SessionFileAgent::Codex => {
            // The writer stores the thread under the session ID when it is a
            // UUID, else under a fresh one, and reports which. The rollout
            // keeps Codex's `sessions/YYYY/MM/DD/` layout, which the carry
            // reproduces under `CODEX_HOME`.
            let thread = content.native_session_id.clone().unwrap_or(session_id);
            let file = ah_agents::codex_session::session_store::CodexSessionStore::new(&dir)
                .install(&thread, chrono::Utc::now(), &content.bytes)
                .map_err(|error| anyhow!("writing the seed rollout: {error}"))?;
            (file, thread)
        }
        SessionFileAgent::Grok => {
            // `<id>/chat_history.jsonl`: the carry names the session by its
            // directory.
            let session_dir = dir.join(&session_id);
            std::fs::create_dir(&session_dir)
                .with_context(|| format!("creating {}", session_dir.display()))?;
            let file = session_dir.join("chat_history.jsonl");
            std::fs::write(&file, &content.bytes)
                .with_context(|| format!("writing the seed {}", file.display()))?;
            (file, session_id)
        }
        _ => {
            let file =
                target_output_path(ConvertOutput::Directory(dir.clone()), &session_id, target)?;
            write_session_content(&file, &content, false)?;
            let native = content.native_session_id.clone().unwrap_or(session_id);
            (file, native)
        }
    };
    let digest = artifact_digest(&file)?;
    let resume_args = ah_core::AgentLaunchConfig::for_resumed_fork(
        target.to_agent_type(),
        cwd.to_path_buf(),
        file.clone(),
        Some(native_session_id.clone()),
    )
    .resume_args()
    .map_err(|error| anyhow!("cannot resume the seeded session: {error}"))?;
    let mut record = plan.record();
    record.artifact_digest = Some(digest);
    record.native_session_id = Some(native_session_id.clone());
    guard.0 = None;
    Ok(WrittenSeed {
        dir,
        file,
        native_session_id,
        resume_args,
        record,
    })
}

/// The launch flags `--seed-from` cannot be combined with, and why: the
/// seeded session runs where `ah session new` launches it, on this machine,
/// in resume mode over a native session its launcher carries
/// (`specs/Persistent-Agents.md` § Seeding a session, "Where it runs").
///
/// # Errors
///
/// A server target, an ACP launch, or no task.
pub fn refuse_seed_launch(server_target: Option<&str>, acp: bool, has_task: bool) -> Result<()> {
    if let Some(server) = server_target {
        bail!(
            "--seed-from starts the seeded session on this machine, so it cannot be sent to server \
             {server} (--server / --api-base-url); launch without them"
        );
    }
    if acp {
        bail!(
            "--seed-from resumes the seeded session through the agent's own resume, which an ACP \
             launch (--acp) does not take; launch without --acp"
        );
    }
    if !has_task {
        bail!(
            "--seed-from needs a task (PROMPT or --prompt-file): a seeded session's task arrives \
             as its first prompt, so an empty start is refused"
        );
    }
    Ok(())
}

/// The `.ah-seed-<uuid>` directory that holds `file`, a seed's session file,
/// when it is in one.
#[must_use]
pub fn seed_dir_of(file: &Path) -> Option<PathBuf> {
    file.ancestors()
        .skip(1)
        .find(|dir| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(SEED_DIR_PREFIX))
        })
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    //! The seed's cut, preflight and writer against real AHR files written
    //! with the recorder's own writer, the production reader and the
    //! production session writers. Nothing is mocked; no agent is launched
    //! and no network is used.

    use super::*;
    use ah_recorder::format::{RecAgentEvent, session_event_kind_tag};
    use ah_recorder::{AhrWriter, Record, WriterConfig};
    use ah_rest_api_contract::{
        SessionEvent, SessionStatus, SessionStatusEvent, SessionThoughtEvent,
        SessionToolResultEvent, SessionToolStatus, SessionToolUseEvent, SessionUserInputEvent,
    };
    use sha2::{Digest, Sha256};

    const FIRST_TURN: &str = "SEED-FIRST-TURN-31a7";
    const FIRST_ANSWER: &str = "SEED-FIRST-ANSWER-5c02";
    const TOOL_OUTPUT: &str = "SEED-TOOL-OUTPUT-8d4e";
    const SECOND_TURN: &str = "SEED-SECOND-TURN-0f9b";
    const SECOND_ANSWER: &str = "SEED-SECOND-ANSWER-77e1";
    const IN_FLIGHT: &str = "SEED-IN-FLIGHT-TURN-a4d6";
    const IN_FLIGHT_TEXT: &str = "SEED-IN-FLIGHT-TEXT-2e83";
    const PARENT_NATIVE: &str = "99999999-8888-4777-8666-555555555555";

    fn user(text: &str) -> SessionEvent {
        SessionEvent::UserInput(SessionUserInputEvent {
            content: text.as_bytes().to_vec(),
            input_type: b"text".to_vec(),
            user_id: None,
            user_name: None,
            timestamp: 1,
        })
    }

    fn says(text: &str) -> SessionEvent {
        SessionEvent::Thought(SessionThoughtEvent {
            thought: text.as_bytes().to_vec(),
            reasoning: None,
            timestamp: 1,
        })
    }

    fn call(id: &str) -> SessionEvent {
        SessionEvent::ToolUse(SessionToolUseEvent {
            tool_name: b"Bash".to_vec(),
            tool_args: br#"{"command":"ls"}"#.to_vec(),
            tool_execution_id: id.as_bytes().to_vec(),
            status: SessionToolStatus::Started,
            timestamp: 1,
        })
    }

    fn result(id: &str) -> SessionEvent {
        SessionEvent::ToolResult(SessionToolResultEvent {
            tool_name: b"Bash".to_vec(),
            tool_output: TOOL_OUTPUT.as_bytes().to_vec(),
            tool_execution_id: id.as_bytes().to_vec(),
            status: SessionToolStatus::Completed,
            exit_code: 0,
            output_metrics_json: None,
            pipeline_stages_json: None,
            timestamp: 1,
        })
    }

    fn status() -> SessionEvent {
        SessionEvent::Status(SessionStatusEvent {
            status: SessionStatus::Running,
            timestamp: 1,
        })
    }

    /// The parent's session information, as `ah session import` records it
    /// (`session_import::SESSION_INFO_RECORD`): its native id and cwd.
    fn session_info(cwd: &Path) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "type": "status",
            "status": "running",
            "timestamp": 1,
            (crate::session_import::IMPORT_EXTENSION_FIELD): {
                "record": crate::session_import::SESSION_INFO_RECORD,
                "native_session_id": PARENT_NATIVE,
                "cwd": cwd.to_string_lossy(),
            },
        }))
        .expect("info JSON")
    }

    /// Two completed turns (the first with a paired tool call), then a turn
    /// in flight: a user input, an answer and a call no result completes.
    fn two_turns_then_in_flight() -> Vec<SessionEvent> {
        vec![
            user(FIRST_TURN),
            says("looking"),
            call("call-1"),
            result("call-1"),
            says(FIRST_ANSWER),
            user(SECOND_TURN),
            says(SECOND_ANSWER),
            user(IN_FLIGHT),
            says(IN_FLIGHT_TEXT),
            call("call-dangling"),
        ]
    }

    /// The account handoff the server writes into the recording of a session
    /// that has no account (no associated account, unrestricted, no
    /// exposure). A seed refuses a recording without a handoff (FM2 Spec
    /// Changes record 22), so every recording a test seeds from carries one.
    fn account_less_handoff() -> SessionEvent {
        SessionEvent::session_account_handoff(
            &ah_rest_api_contract::SwitchOsAccountHandoff::default(),
            1,
        )
    }

    /// `events` as the server records them: the account handoff first.
    fn with_handoff(events: &[SessionEvent]) -> Vec<SessionEvent> {
        let mut recorded = vec![account_less_handoff()];
        recorded.extend_from_slice(events);
        recorded
    }

    /// An AHR at `path` holding the session information (when `cwd` is
    /// given) and `events`, written with the recorder's writer.
    fn write_ahr(path: &Path, cwd: Option<&Path>, events: &[SessionEvent]) {
        let mut writer = AhrWriter::create(path, WriterConfig::default()).expect("create AHR");
        let mut idx = 0u32;
        if let Some(cwd) = cwd {
            writer
                .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                    1,
                    idx,
                    session_event_kind_tag(&status()),
                    session_info(cwd),
                )))
                .expect("append info");
            idx += 1;
        }
        for event in events {
            writer
                .append_record_sync(Record::AgentEvent(RecAgentEvent::new(
                    u64::from(idx) + 10,
                    idx,
                    session_event_kind_tag(event),
                    serde_json::to_vec(event).expect("event JSON"),
                )))
                .expect("append event");
            idx += 1;
        }
        writer.finalize().expect("finalize AHR");
    }

    fn texts(events: &[AhrEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                AhrEvent::AgentEvent { payload, .. } => {
                    Some(String::from_utf8_lossy(payload).into_owned())
                }
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn events_of(path: &Path) -> Vec<AhrEvent> {
        read_ahr_events(path).expect("read AHR")
    }

    fn sha256(path: &Path) -> String {
        hex::encode(Sha256::digest(std::fs::read(path).expect("read")))
    }

    fn tree(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![dir.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read dir").flatten() {
                let path = entry.path();
                if path.is_dir() {
                    stack.push(path.clone());
                }
                out.push(path);
            }
        }
        out.sort();
        out
    }

    fn source(agent: SessionFileAgent) -> SeedSource {
        SeedSource {
            session_id: "parent-session".to_string(),
            agent: Some(agent),
        }
    }

    /// The cut is the latest completed turn: two finished turns are kept,
    /// and the later user input with its answer and its open call (a turn
    /// in flight) is left out; the covered sequence is the second answer's.
    #[test]
    fn test_seed_cut_is_the_latest_completed_turn() {
        let dir = tempfile::tempdir().expect("dir");
        let ahr = dir.path().join("parent.ahr");
        write_ahr(&ahr, None, &two_turns_then_in_flight());
        let (cut, covered) = cut_to_latest_completed_turn(events_of(&ahr)).expect("a cut");
        let kept = texts(&cut);
        for marker in [
            FIRST_TURN,
            FIRST_ANSWER,
            TOOL_OUTPUT,
            SECOND_TURN,
            SECOND_ANSWER,
        ] {
            assert!(kept.contains(marker), "{marker} is in the cut: {kept}");
        }
        for marker in [IN_FLIGHT, IN_FLIGHT_TEXT, "call-dangling"] {
            assert!(
                !kept.contains(marker),
                "{marker} (in flight) is left out: {kept}"
            );
        }
        assert_eq!(covered, 6, "the second answer's event_idx");
        assert_eq!(cut.len(), 7);

        // A later user input with no answer yet is in flight too.
        let mut unanswered = two_turns_then_in_flight();
        unanswered.truncate(8);
        write_ahr(&ahr, None, &unanswered);
        let (_, covered) = cut_to_latest_completed_turn(events_of(&ahr)).expect("a cut");
        assert_eq!(covered, 6);

        // An answer given while a call is open, whose call is later closed
        // with no answer after it, does not complete its turn.
        write_ahr(
            &ahr,
            None,
            &[
                user(FIRST_TURN),
                says(FIRST_ANSWER),
                user(SECOND_TURN),
                call("c"),
                says("x"),
                result("c"),
            ],
        );
        let (_, covered) = cut_to_latest_completed_turn(events_of(&ahr)).expect("a cut");
        assert_eq!(covered, 1, "only the first turn is complete");

        // Control: with the in-flight turn finished, the cut takes it.
        let mut finished = two_turns_then_in_flight();
        finished.push(result("call-dangling"));
        finished.push(says("finally"));
        write_ahr(&ahr, None, &finished);
        let (cut, covered) = cut_to_latest_completed_turn(events_of(&ahr)).expect("a cut");
        assert_eq!(covered, 11);
        assert!(texts(&cut).contains(IN_FLIGHT));
    }

    /// A recording with no completed turn is refused with the spec's
    /// message: a lone user input, and a turn whose only call is open.
    #[test]
    fn test_seed_refuses_a_recording_with_no_completed_turn() {
        let dir = tempfile::tempdir().expect("dir");
        let ahr = dir.path().join("parent.ahr");
        for events in [
            vec![user(FIRST_TURN)],
            vec![user(FIRST_TURN), says("on it"), call("open")],
            vec![says("an answer before anyone asked")],
        ] {
            write_ahr(&ahr, None, &events);
            let error = cut_to_latest_completed_turn(events_of(&ahr)).expect_err("refused");
            assert_eq!(error.to_string(), NO_COMPLETED_TURN);
            let error = plan_seed_from_file(
                &ahr,
                source(SessionFileAgent::ClaudeCode),
                SessionFileAgent::ClaudeCode,
            )
            .expect_err("refused");
            assert_eq!(format!("{error:#}"), NO_COMPLETED_TURN);
        }
    }

    /// The exemption is one predicate: only a same-agent seed, and only the
    /// context-limit refusal.
    #[test]
    fn test_seed_waiver_covers_only_the_same_agent_context_limit_refusal() {
        let limit = AhrImportRefusal::ContextLimitUndeclared {
            agent: "Gemini CLI".to_string(),
            reason: "undeclared".to_string(),
        };
        let lossy = AhrImportRefusal::LossyWithoutApproval {
            agent: "Gemini CLI".to_string(),
        };
        let replay = AhrImportRefusal::ReplayWithoutApproval {
            agent: "x".to_string(),
        };
        assert!(seed_waives(&limit, true));
        assert!(!seed_waives(&limit, false));
        assert!(!seed_waives(&lossy, true));
        assert!(!seed_waives(&replay, true));
    }

    /// The preflight refuses before anything is written: a cross-agent seed
    /// from a Claude Code session into Gemini CLI, whose context limit is
    /// undeclared, is refused naming the reason, the parent's recording is
    /// byte-identical and nothing is added beside it.
    #[test]
    fn test_seed_preflight_refuses_cross_agent_into_gemini_and_writes_nothing() {
        let dir = tempfile::tempdir().expect("dir");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let ahr = dir.path().join("parent.ahr");
        write_ahr(
            &ahr,
            Some(&cwd),
            &with_handoff(&[user(FIRST_TURN), says(FIRST_ANSWER)]),
        );
        let before = (sha256(&ahr), tree(dir.path()));
        for target in [
            SessionFileAgent::Gemini,
            SessionFileAgent::Qwen,
            SessionFileAgent::Goose,
            SessionFileAgent::Opencode,
        ] {
            let error = plan_seed_from_file(&ahr, source(SessionFileAgent::ClaudeCode), target)
                .expect_err("a cross-agent structured_context seed is refused");
            let text = format!("{error:#}");
            assert!(
                text.contains("its context limit is not declared"),
                "{}: {text}",
                target.as_str()
            );
        }
        let error = plan_seed_from_file(
            &ahr,
            source(SessionFileAgent::ClaudeCode),
            SessionFileAgent::Copilot,
        )
        .expect_err("no continuation target");
        assert!(format!("{error:#}").contains("is not an AHR continuation target"));
        assert_eq!((sha256(&ahr), tree(dir.path())), before);
    }

    /// Same-agent seeds into Gemini CLI, Qwen Code, goose and opencode pass
    /// the context-limit refusal; a lossy same-agent one is still refused;
    /// native targets are admitted from any agent.
    #[test]
    fn test_same_agent_structured_context_seeds_are_admitted_unless_lossy() {
        let dir = tempfile::tempdir().expect("dir");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let ahr = dir.path().join("parent.ahr");
        write_ahr(
            &ahr,
            Some(&cwd),
            &with_handoff(&[
                user(FIRST_TURN),
                says(FIRST_ANSWER),
                user(SECOND_TURN),
                says(SECOND_ANSWER),
            ]),
        );
        for target in [
            SessionFileAgent::Gemini,
            SessionFileAgent::Qwen,
            SessionFileAgent::Goose,
            SessionFileAgent::Opencode,
        ] {
            let plan = plan_seed_from_file(&ahr, source(target), target)
                .unwrap_or_else(|error| panic!("{} same-agent: {error:#}", target.as_str()));
            assert!(plan.same_agent());
            assert!(plan.preflight.coverage.lossless(), "{}", target.as_str());
            assert_eq!(
                plan.preflight.capability.mode,
                AhrImportMode::StructuredContext
            );
        }
        for target in [
            SessionFileAgent::ClaudeCode,
            SessionFileAgent::Codex,
            SessionFileAgent::Grok,
        ] {
            let plan = plan_seed_from_file(&ahr, source(SessionFileAgent::Gemini), target)
                .unwrap_or_else(|error| panic!("{}: {error:#}", target.as_str()));
            assert_eq!(plan.preflight.capability.mode, AhrImportMode::Native);
        }
        // A `status` event has no timeline form, so the import is lossy.
        let lossy = dir.path().join("lossy.ahr");
        write_ahr(
            &lossy,
            Some(&cwd),
            &with_handoff(&[user(FIRST_TURN), status(), says(FIRST_ANSWER)]),
        );
        let error = plan_seed_from_file(
            &lossy,
            source(SessionFileAgent::Gemini),
            SessionFileAgent::Gemini,
        )
        .expect_err("a lossy same-agent structured_context seed is refused");
        assert!(format!("{error:#}").contains("is lossy"), "{error:#}");
        // A lossy native seed is admitted and reports what it loses.
        let plan = plan_seed_from_file(
            &lossy,
            source(SessionFileAgent::Gemini),
            SessionFileAgent::Codex,
        )
        .expect("native is admitted");
        let note = plan.loss_note().expect("lossy");
        assert!(
            note.starts_with("note: seeded from parent-session (gemini → codex) is lossy: "),
            "{note}"
        );
        assert!(note.contains("`status` events not imported"), "{note}");
        assert!(!plan.record().lossless);
    }

    /// A seed is a fresh native session written inside the launch's working
    /// directory, in a `.ah-seed-<uuid>` directory: for Claude Code and
    /// Codex it parses back through the production reader to the parent's
    /// conversation up to the cut, under a fresh id, and the parent's
    /// recording is unchanged.
    #[tokio::test]
    async fn test_seed_is_a_fresh_native_session_inside_the_launch_cwd() {
        let dir = tempfile::tempdir().expect("dir");
        let parent_cwd = dir.path().join("parent-work");
        let cwd = dir.path().join("seed-work");
        std::fs::create_dir_all(&parent_cwd).expect("cwd");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let ahr = dir.path().join("parent.ahr");
        write_ahr(
            &ahr,
            Some(&parent_cwd),
            &with_handoff(&two_turns_then_in_flight()),
        );
        let parent_digest = sha256(&ahr);
        for (target, version) in [
            (SessionFileAgent::ClaudeCode, "2.1.300"),
            (SessionFileAgent::Codex, "0.154.0"),
        ] {
            let plan = plan_seed_from_file(&ahr, source(SessionFileAgent::ClaudeCode), target)
                .expect("admitted");
            let written =
                write_seed_for_version(&plan, &cwd, Some(version)).await.expect("written");
            assert!(written.file.starts_with(&written.dir));
            assert_eq!(written.dir.parent(), Some(cwd.as_path()));
            assert!(
                written.dir.file_name().unwrap().to_string_lossy().starts_with(SEED_DIR_PREFIX)
            );
            assert_ne!(written.native_session_id, PARENT_NATIVE);
            assert!(uuid::Uuid::parse_str(&written.native_session_id).is_ok());
            assert_eq!(
                written.record.artifact_digest.as_deref(),
                Some(artifact_digest(&written.file).unwrap().as_str())
            );
            // The second answer's `event_idx`: the session information, the
            // handoff and the first seven events precede it.
            assert_eq!(written.record.covered_event_seq, 8);
            assert!(
                written.resume_args.contains(&written.native_session_id),
                "{:?}",
                written.resume_args
            );
            // The file is one the launcher takes: inside the cwd.
            ah_agents::resumed_session::check_seeded_session_file(&written.file, &cwd)
                .expect("inside the launch cwd");
            let read = crate::session_file_cmd::read_native_session(
                &written.file,
                crate::session_file_cmd::NativeReadOptions {
                    source_agent: Some(target),
                    agy_data_dirs: &[],
                    agy_database: None,
                    sqlite_session_id: None,
                },
            )
            .await
            .expect("the production reader parses the seed");
            assert_eq!(read.timeline.session.session_id, written.native_session_id);
            let conversation: String =
                read.timeline.events.iter().map(|event| format!("{:?}", event.kind)).collect();
            for marker in [
                FIRST_TURN,
                FIRST_ANSWER,
                TOOL_OUTPUT,
                SECOND_TURN,
                SECOND_ANSWER,
            ] {
                assert!(
                    conversation.contains(marker),
                    "{}: {marker}",
                    target.as_str()
                );
            }
            for marker in [IN_FLIGHT, IN_FLIGHT_TEXT] {
                assert!(
                    !conversation.contains(marker),
                    "{}: {marker}",
                    target.as_str()
                );
            }
            assert!(
                read.timeline.session.cwd == cwd
                    || read.timeline.session.cwd.as_os_str().is_empty(),
                "the seed's cwd is the launch's: {}",
                read.timeline.session.cwd.display()
            );
            std::fs::remove_dir_all(&written.dir).expect("clean");
        }
        assert_eq!(
            sha256(&ahr),
            parent_digest,
            "the parent's recording is unchanged"
        );
        assert!(
            tree(&parent_cwd).is_empty(),
            "nothing is written in the parent's cwd"
        );
    }

    /// A seeded session inherits its parent's account affinity as a fork
    /// does: history exposure, allow-lists, and the account bound as
    /// `fork_inherited`.
    #[test]
    fn test_seed_affinity_inherits_the_parents_account_and_history() {
        let mut parent = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["work".to_string()]),
            history_exposed_repositories: vec!["repo-a".to_string()],
            ..SessionAccountAffinity::default()
        };
        parent.bind(
            "work".to_string(),
            None,
            ah_domain_types::AccountLineageReason::Initial,
            1,
        );
        let child = seed_affinity(&parent, 42);
        assert_eq!(child.associated_account.as_deref(), Some("work"));
        assert_eq!(
            child.history_exposed_repositories,
            vec!["repo-a".to_string()]
        );
        assert_eq!(
            child.effective_allowed_accounts,
            parent.effective_allowed_accounts
        );
        assert_eq!(child.account_lineage.len(), 1);
        assert_eq!(
            child.account_lineage[0].reason,
            ah_domain_types::AccountLineageReason::ForkInherited
        );
    }

    fn handoff_event(
        account: &str,
        repositories: &[&str],
        sources: &[&str],
    ) -> (SessionEvent, SessionAccountAffinity) {
        let handoff = ah_rest_api_contract::SwitchOsAccountHandoff {
            associated_account: Some(account.to_string()),
            associated_provider: Some("anthropic".to_string()),
            effective_allowed_providers: None,
            effective_allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
            history_exposed_repositories: repositories.iter().map(|r| r.to_string()).collect(),
            workspace_facts: None,
            governing_data_sources: sources
                .iter()
                .map(|source| ah_domain_types::DataSourceGovernance::unrestricted(*source))
                .collect(),
        };
        (
            SessionEvent::session_account_handoff(&handoff, 1),
            handoff.policy(),
        )
    }

    /// FM2 Spec Changes record 20: a seed takes its parent's account handoff
    /// from the recording it imports, as of the cut, with no other read of
    /// the parent's server. The parent here is described only by its AHR
    /// (no daemon record, no server): its handoff grows during the first
    /// turn, and a later change in the turn in flight (left out of the cut)
    /// is not handed over. The
    /// handoff is consumed by the seeded row, not lost from the import, so a
    /// same-agent structured-context seed stays lossless. A recording that
    /// carries no handoff is refused (FM2 Spec Changes record 22).
    #[test]
    fn test_a_seed_takes_the_parents_handoff_from_its_recording_as_of_the_cut() {
        let dir = tempfile::tempdir().expect("dir");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let ahr = dir.path().join("parent.ahr");
        let (at_start, _) = handoff_event("corp-a", &["api"], &[]);
        let (grown, grown_affinity) =
            handoff_event("corp-a", &["api", "billing"], &["directory:finance"]);
        let (later, _) = handoff_event("corp-a", &["api", "billing", "payroll"], &[]);
        write_ahr(
            &ahr,
            Some(&cwd),
            &[
                at_start,
                user(FIRST_TURN),
                says(FIRST_ANSWER),
                grown,
                user(SECOND_TURN),
                says(SECOND_ANSWER),
                user(IN_FLIGHT),
                later,
                says(IN_FLIGHT_TEXT),
                call("call-dangling"),
            ],
        );
        let plan = plan_seed_from_file(
            &ahr,
            source(SessionFileAgent::Gemini),
            SessionFileAgent::Gemini,
        )
        .unwrap_or_else(|error| panic!("the seed is planned: {error:#}"));
        assert_eq!(
            plan.affinity, grown_affinity,
            "the handoff as of the cut, exposure and data sources included"
        );
        assert!(
            plan.preflight.coverage.lossless(),
            "the handoff is not an import loss: {:?}",
            plan.preflight.coverage
        );
        let child = seed_affinity(&plan.affinity, 7);
        assert_eq!(
            child.history_exposed_repositories,
            vec!["api".to_string(), "billing".to_string()]
        );
        assert_eq!(child.governing_source_names(), vec!["directory:finance"]);

        // FM2 Spec Changes record 22: a recording that carries no account
        // handoff is refused, naming the parent, and no plan is made.
        let old = dir.path().join("old.ahr");
        write_ahr(&old, Some(&cwd), &[user(FIRST_TURN), says(FIRST_ANSWER)]);
        let error = plan_seed_from_file(
            &old,
            source(SessionFileAgent::Gemini),
            SessionFileAgent::Gemini,
        )
        .expect_err("a recording without an account handoff is refused");
        let text = format!("{error:#}");
        assert_eq!(text, no_account_handoff("parent-session"));
        assert!(
            text.contains("parent-session") && text.contains("carries no account handoff"),
            "the refusal names the parent and the missing handoff: {text}"
        );
    }

    /// A session imported with `ah session import` (a native transcript
    /// recorded outside Agent Harbor) has a recording that carries an account
    /// handoff, so a seed from it proceeds like any other (FM2 Spec Changes
    /// record 24; `specs/Persistent-Agents.md` § Seeding a session): the
    /// handoff of a session with no account (no account, no allow-list, an
    /// empty exposure set) with the import's workspace facts (a Claude Code
    /// transcript names no repository; the view is the whole workspace). The
    /// recording is made by the production importer (`convert_native_session`
    /// and `write_frames_to_ahr`) from a Claude Code transcript with a
    /// completed turn. Record 22's refusal of every other recording without a
    /// handoff is pinned by
    /// `test_a_seed_takes_the_parents_handoff_from_its_recording_as_of_the_cut`.
    #[tokio::test]
    async fn test_a_seed_from_an_imported_recording_takes_its_handoff() {
        let dir = tempfile::tempdir().expect("dir");
        let native = dir.path().join(format!("{PARENT_NATIVE}.jsonl"));
        let line = |fields: serde_json::Value| {
            let mut record = serde_json::json!({
                "parentUuid": null, "isSidechain": false, "userType": "external",
                "cwd": dir.path(), "sessionId": PARENT_NATIVE, "version": "2.1.300",
            });
            for (key, value) in fields.as_object().expect("object") {
                record[key] = value.clone();
            }
            record.to_string()
        };
        let transcript = [
            line(serde_json::json!({
                "type": "user", "uuid": "u1", "timestamp": "2026-01-02T03:04:05.000Z",
                "message": {"role": "user", "content": FIRST_TURN},
            })),
            line(serde_json::json!({
                "type": "assistant", "uuid": "a1", "parentUuid": "u1",
                "timestamp": "2026-01-02T03:04:06.000Z",
                "message": {"role": "assistant", "model": "claude-synthetic-1",
                            "content": [{"type": "text", "text": FIRST_ANSWER}]},
            })),
        ]
        .join("\n");
        std::fs::write(&native, transcript + "\n").expect("transcript");
        let converted = crate::session_import::convert_native_session(
            &native,
            &crate::session_import::ImportOptions {
                source_agent: Some(SessionFileAgent::ClaudeCode),
                origin_host: Some("elsewhere".to_string()),
            },
        )
        .await
        .expect("the transcript imports");
        let ahr = dir.path().join("imported.ahr");
        crate::session_import::write_frames_to_ahr(&converted.frames, &ahr).expect("written");
        let events = events_of(&ahr);
        assert!(
            cut_to_latest_completed_turn(events.clone()).is_ok(),
            "the import has a completed turn"
        );
        let imported = SessionAccountAffinity {
            workspace_facts: Some(ah_domain_types::WorkspaceFacts::default()),
            ..SessionAccountAffinity::default()
        };
        assert_eq!(
            recorded_handoff(&events),
            Some(imported.clone()),
            "the import carries the account-less handoff with its workspace facts"
        );

        let plan = plan_seed_from_file(
            &ahr,
            source(SessionFileAgent::ClaudeCode),
            SessionFileAgent::ClaudeCode,
        )
        .unwrap_or_else(|error| panic!("a seed from an imported recording is planned: {error:#}"));
        assert_eq!(
            plan.affinity, imported,
            "the seed takes the imported handoff"
        );
        let child = seed_affinity(&plan.affinity, 7);
        assert_eq!(
            child,
            SessionAccountAffinity::default(),
            "no account, no exposure, and the child's own launch records its facts"
        );
    }

    /// Record `events` for `session_id` through the daemon's real recording
    /// aggregator, over its task-manager socket, with the production producer
    /// client numbering the session's account handoff into the stream from
    /// the row in the daemon database at `daemon_db`
    /// (`ah_server::producer_account_handoff`), as the producer of a launch on
    /// this machine does.
    async fn record_through_the_daemon(
        daemon_db: &Path,
        recordings: &Path,
        socket: &Path,
        session_id: &str,
        events: Vec<SessionEvent>,
    ) -> PathBuf {
        let aggregator = ah_server::recorder::RecordingAggregator::new(recordings.to_path_buf());
        let _ = std::fs::remove_file(socket);
        let mut listener = ah_ipc::IpcListener::bind(socket).expect("bind the task-manager socket");
        let server = tokio::spawn({
            let aggregator = aggregator.clone();
            async move {
                let (stream, peer) = listener.accept_with_peer().await?;
                aggregator.handle_connection_from(stream, peer).await
            }
        });
        let mut client = ah_server::recorder::DaemonSessionClient::connected_to_for_tests(
            session_id.to_string(),
            socket.to_path_buf(),
        );
        let mut account_handoff =
            ah_server::producer_account_handoff::ProducerAccountHandoff::for_daemon_database(
                session_id,
                Some(daemon_db.to_path_buf()),
            );
        for event in events {
            client
                .send_with_account_handoff(&mut account_handoff, event)
                .await
                .expect("send");
        }
        client.close().await.expect("close");
        server.await.expect("join").expect("served");
        ah_rest_server::ahr_events::events_ahr_path(recordings, session_id)
    }

    /// FM2 Spec Changes records 20 and 22, for a session launched on this
    /// machine: its producer numbers the account handoff of the session's row
    /// in the daemon database into the event stream the daemon's recording
    /// aggregator writes, and a seed (and a migration) requires it. A row
    /// bound to an account with an exposure, and a row with no account (the
    /// empty handoff), each give a recording whose handoff is the row's, and a
    /// seed plan from it inherits that exposure.
    ///
    /// No mocks: a real SQLite daemon database, the production aggregator,
    /// producer client and producer account handoff over a real IPC socket,
    /// and the production seed plan. The full recorder's own projection is
    /// covered by `ah-tui`'s
    /// `the_full_recorders_stream_carries_the_rows_account_handoff`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_a_daemon_recorded_session_carries_its_rows_handoff_and_seeds() {
        use ah_local_db::{SessionRecord, SessionStore, TenantContext};
        let dir = tempfile::tempdir().expect("dir");
        let db_path = dir.path().join("daemon.sqlite");
        let db =
            ah_local_db::Database::open_sqlite_path(&db_path, &ah_local_db::PoolConfig::default())
                .await
                .expect("the daemon database");
        let store = SessionStore::for_database(&db, &TenantContext::default());
        let mut bound = SessionAccountAffinity {
            effective_allowed_accounts: Some(vec!["corp-a".to_string(), "corp-b".to_string()]),
            history_exposed_repositories: vec!["api".to_string(), "billing".to_string()],
            governing_data_sources: vec![ah_domain_types::DataSourceGovernance::unrestricted(
                "directory:finance",
            )],
            ..SessionAccountAffinity::default()
        };
        bound.bind(
            "corp-a",
            Some("anthropic".to_string()),
            ah_domain_types::AccountLineageReason::Initial,
            1,
        );
        for (id, affinity) in [
            ("daemon-bound", Some(&bound)),
            ("daemon-account-less", None),
        ] {
            store
                .insert(&SessionRecord::new(id, "running", "2026-12-05T08:00:00Z"))
                .await
                .expect("insert the session row");
            if let Some(affinity) = affinity {
                assert!(
                    store.record_account_affinity(id, affinity).await.expect("record the affinity")
                );
            }
        }

        let recordings = dir.path().join("recordings");
        for id in ["daemon-bound", "daemon-account-less"] {
            let row = store.account_affinity(id).await.unwrap().expect("the row");
            let expected =
                ah_rest_api_contract::SwitchOsAccountHandoff::from_affinity(&row).policy();
            let ahr = record_through_the_daemon(
                &db_path,
                &recordings,
                &dir.path().join(format!("{id}.sock")),
                id,
                vec![
                    SessionEvent::session_started(1),
                    user(FIRST_TURN),
                    says(FIRST_ANSWER),
                ],
            )
            .await;
            let events = events_of(&ahr);
            assert_eq!(
                recorded_handoff(&events),
                Some(expected.clone()),
                "{id}: the recording carries the row's handoff"
            );
            let plan = plan_seed_from_file(
                &ahr,
                SeedSource {
                    session_id: id.to_string(),
                    agent: Some(SessionFileAgent::ClaudeCode),
                },
                SessionFileAgent::ClaudeCode,
            )
            .unwrap_or_else(|error| panic!("{id}: the seed is planned: {error:#}"));
            assert_eq!(plan.affinity, expected, "{id}: the seed inherits it");
        }
    }

    /// `--seed-from` is refused with a server target, an ACP launch, or no
    /// task.
    #[test]
    fn test_seed_launch_refusals() {
        assert!(refuse_seed_launch(None, false, true).is_ok());
        let server = refuse_seed_launch(Some("https://hub"), false, true).unwrap_err();
        assert!(server.to_string().contains("--server / --api-base-url"));
        let acp = refuse_seed_launch(None, true, true).unwrap_err();
        assert!(acp.to_string().contains("--acp"));
        let empty = refuse_seed_launch(None, false, false).unwrap_err();
        assert!(empty.to_string().contains("--seed-from needs a task"));
    }

    /// FM2 Spec Changes record 18 (approved 2026-12-01): a seeded launch's
    /// `--json` output is the launcher's one JSON object, which gains
    /// `seededFrom` (the import record) and `coverage` (the import's
    /// coverage). The plan gives exactly those two fields; the launch's
    /// `DetachableWork` carries them from the plan it made; and the object a
    /// `--detach --json` launch prints is still one document holding the
    /// detach coordinates and them. A lossy cross-agent seed is used, so the
    /// coverage has losses to report.
    #[test]
    fn test_a_seeded_launch_folds_its_record_and_coverage_into_its_json_object() {
        let dir = tempfile::tempdir().expect("dir");
        let cwd = dir.path().join("work");
        std::fs::create_dir_all(&cwd).expect("cwd");
        let ahr = dir.path().join("lossy.ahr");
        write_ahr(
            &ahr,
            Some(&cwd),
            &with_handoff(&[user(FIRST_TURN), status(), says(FIRST_ANSWER)]),
        );
        let plan = plan_seed_from_file(
            &ahr,
            source(SessionFileAgent::ClaudeCode),
            SessionFileAgent::Codex,
        )
        .expect("a native seed is admitted");
        let record = serde_json::to_value(plan.record()).expect("record");
        let coverage = serde_json::to_value(&plan.preflight.coverage).expect("coverage");
        assert_eq!(record["lossless"], false, "{record}");

        let fields = plan.launch_json_fields().expect("fields");
        let mut keys: Vec<&String> = fields.keys().collect();
        keys.sort();
        assert_eq!(keys, vec!["coverage", "seededFrom"], "{fields:?}");
        assert_eq!(fields["seededFrom"], record);
        assert_eq!(fields["coverage"], coverage);

        let command = <crate::common_agent_flags::CommonAgentFlags as clap::Args>::augment_args(
            clap::Command::new("probe"),
        );
        let matches = command.try_get_matches_from(["probe"]).expect("no flags parse");
        let common =
            <crate::common_agent_flags::CommonAgentFlags as clap::FromArgMatches>::from_arg_matches(
                &matches,
            )
            .expect("the launcher flags");
        let launch = crate::agent_launchers::AgentLaunch {
            agent: AgentSoftware::Codex,
            prompt: Some("SEED-TASK".to_string()),
            prompt_file: None,
            common,
            detach: crate::common_agent_flags::DetachFlags::default(),
            extra_args: Vec::new(),
            seed_from: Some("parent-session".to_string()),
            seed_plan: Some(Box::new(plan)),
            subcommand_words: 2,
        };
        let work = launch
            .detachable_work(
                false,
                true,
                ah_domain_types::SessionPriority::default(),
                None,
            )
            .expect("work");
        assert_eq!(
            work.payload_fields, fields,
            "the detach payload carries the plan's fields"
        );

        let printed =
            crate::common_agent_flags::detach_coordinates_json("ses-seeded", &work.payload_fields);
        assert_eq!(printed.lines().count(), 1, "one line: {printed}");
        let payload: serde_json::Value = serde_json::from_str(&printed).expect("one document");
        assert_eq!(payload["detached"], true, "{payload}");
        assert_eq!(payload["session_id"], "ses-seeded", "{payload}");
        assert_eq!(payload["seededFrom"], record, "{payload}");
        assert_eq!(payload["coverage"], coverage, "{payload}");
    }

    #[test]
    fn test_seed_dir_of_finds_the_seed_directory() {
        let file = Path::new("/w/.ah-seed-1234/sessions/2026/11/29/rollout-x.jsonl");
        assert_eq!(seed_dir_of(file), Some(PathBuf::from("/w/.ah-seed-1234")));
        assert_eq!(seed_dir_of(Path::new("/w/session.jsonl")), None);
    }
}
