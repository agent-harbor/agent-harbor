// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resuming an archived session: an Agent Harbor recording (AHR), imported
//! or recorded, continued in an agent (`specs/Fleet-Session-Archive.md` §5,
//! "Archived session on any executor"; the `AhrImportCapability` of
//! `specs/Agent-Session-Supervision.md` §7.3; milestone FSA7).
//!
//! Two commands share this module:
//!
//! * `ah session resume-ahr <AHR> --agent <agent>`, the local form: the AHR is
//!   a file on this machine.
//! * `ah session resume <server-session-id> --agent claude-code|codex`, which
//!   first downloads the session's `events.ahr` from the server
//!   (`GET /api/v1/sessions/{id}/recording?format=ahr`) and afterwards
//!   registers the continuation there.
//!
//! Each runs the same steps:
//!
//! 1. **Read** the AHR into a timeline
//!    ([`crate::session_file_cmd::ahr_events_to_timeline_with_coverage`]),
//!    the reader `ah session export` uses: a tool result joins its call by
//!    `tool_execution_id`, thinking stays thinking and assistant text stays
//!    text. The read reports its coverage (the covered AHR sequence, what was
//!    not imported, whether it is lossless).
//! 2. **Write** a session through the agent's production
//!    [`ah_core::AgentSessionWriter`], in the import mode of its
//!    [`ah_agents::ahr_import::AhrImportCapability`]:
//!    * `native` (Claude Code, Codex, Grok Build): installed in the agent's
//!      own store (`$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`,
//!      `$CODEX_HOME/sessions/…/rollout-…-<thread>.jsonl`,
//!      `$GROK_HOME/sessions/<encoded cwd>/<id>/` with its search-index row)
//!      under a fresh ID, never replacing a session already there;
//!    * `structured_context` (goose, opencode, Gemini CLI, Qwen Code): the
//!      agent's session file written where `--output` says, nothing
//!      installed and nothing launched.
//! 3. **Launch** (Claude Code and Codex, unless `--no-launch`): the agent's
//!    own resume (`claude --resume <id>`, `codex resume <thread>`; `claude
//!    -p` and `codex exec resume` with `--non-interactive`) in the session's
//!    working directory, wrapped in `ah agent record`, so the continuation is
//!    recorded. A Grok Build session is installed and its resume command
//!    printed, not launched: `ah agent record` follows only Claude Code's and
//!    Codex's transcripts ([`launches_under_record`]).
//! 4. **Register** (`ah session resume` only): the continuation becomes a new
//!    session on the server whose `continues_from` is the resumed one
//!    (`POST /api/v1/sessions/{id}/continuations`), and its recording is
//!    uploaded through the standard `recording/append` and
//!    `recording/finalize` routes.
//!
//! `--executor local` (the default) runs the steps on this machine. Any other
//! value names an enrolled executor: the server places the continuation there
//! (`POST /api/v1/sessions/{id}/continuations/launch`) and asks it over the
//! enrollment control channel, and the executor runs these same steps
//! ([`crate::server::archived_resume_executor`]); this command then follows
//! the continuation until it ends (Fleet-Session-Archive.md §5, "Executor
//! targeting").
//!
//! The launch names the installed transcript to the recorder
//! (`--follow-native-session`), which follows that one file from its length
//! at launch: the continuation's recording holds its new turns as
//! conversation events, and not the history it was installed with (§5, "The
//! continuation's recording").

use std::path::{Path, PathBuf};
use std::process::Stdio;

use ah_agents::ahr_import::{
    AhrImportCapability, AhrImportFidelity, ahr_import_capability,
    ahr_import_capability_for_version, ahr_import_unsupported_reason, continuation_target,
};
use ah_agents::claude_code::session_store::{ClaudeSessionStore, claude_resume_command};
use ah_agents::codex_session::session_store::{
    CODEX_HOME_ENV, CodexSessionStore, codex_resume_command,
};
use ah_agents::session_identity::{IdentityOverrides, ResolvedIdentity};
use ah_agents::session_writer_registry::{ToolNameMapping, production_writer_fidelity};
use ah_core::ObservedEventKind;
use ah_domain_types::AhrImportMode;
use ah_recorder::Record;
use ah_rest_api_contract::{
    RecordingAppendResponse, RecordingFinalizeRequest, RecordingFinalizeResponse,
    SESSION_RECORDING_AHR_CONTENT_TYPE, SESSION_RECORDING_FORMAT_AHR, SessionContinuationOutcome,
    SessionContinuationRequest, SessionContinuationResponse,
};
use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Utc};
use clap::Args;
use serde::Serialize;

use crate::rest_cli::{RestTarget, print_json, write_stdout};
use crate::session_file_cmd::{
    AhrReadCoverage, ConvertOutput, SessionFileAgent, SessionIdentityArgs, TargetVersion,
    ahr_events_to_timeline_with_coverage, print_identity_warnings, read_ahr_events,
    read_ahr_records, resolve_target_identity, resolve_target_version, target_output_path,
    write_session_content, writer_for_agent,
};

/// The agents `ah session resume --agent` resumes: those whose import mode
/// is `native` (Fleet-Session-Archive.md §5).
pub const ARCHIVED_RESUME_AGENTS: [&str; 2] = ["claude-code", "codex"];

/// The `--executor` value that names this machine.
pub const LOCAL_EXECUTOR: &str = "local";

/// Frames per `recording/append` request of a continuation's upload.
const UPLOAD_BATCH_FRAMES: usize = 256;

const AHR_FRAMES_CONTENT_TYPE: &str = "application/vnd.ah.ahr-frames";
const HEADER_LAST_EVENT_SEQ: &str = "X-AH-Last-Event-Seq";
const HEADER_FRAME_COUNT: &str = "X-AH-Frame-Count";

/// `ah session resume-ahr <AHR> --agent <AGENT>`.
#[derive(Debug, Clone, Args)]
pub struct ResumeAhrArgs {
    /// The AHR recording to resume (`ah session import` output, a recorded
    /// session's `events.ahr`, or `ah session recording --format ahr`).
    pub ahr_file: PathBuf,
    /// The agent to resume in, which may differ from the one that wrote the
    /// session. claude-code, codex and grok get a native session in their
    /// own store (grok's is not launched: its resume command is printed);
    /// goose, opencode, gemini and qwen get their session file written to
    /// --output (structured context), without launching.
    #[arg(long, value_enum)]
    pub agent: SessionFileAgent,
    #[command(flatten)]
    pub identity: SessionIdentityArgs,
    /// Agent version to stamp in the session. Defaults to the installed
    /// agent's (`claude --version`, `codex --version` of the first on PATH).
    #[arg(long = "target-version", value_name = "VERSION")]
    pub target_version: Option<String>,
    /// The first turn the resumed agent takes.
    #[arg(long)]
    pub prompt: Option<String>,
    /// Where a structured-context session file is written (a file, or a
    /// directory for `<session-id>.<ext>`). Defaults to the AHR's directory.
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,
    /// Write the native session and print its resume command, without
    /// launching the agent.
    #[arg(long = "no-launch")]
    pub no_launch: bool,
    /// Launch the agent non-interactively for one turn (`claude -p`,
    /// `codex exec resume`); needs --prompt.
    #[arg(long = "non-interactive")]
    pub non_interactive: bool,
    /// Where `ah agent record` writes the continuation's recording. Defaults
    /// to `<AHR stem>.continuation-<id>.ahr` beside the AHR.
    #[arg(long = "record-to", value_name = "PATH")]
    pub record_to: Option<PathBuf>,
    /// Arguments passed to the agent after its resume subcommand (after `--`).
    #[arg(last = true)]
    pub agent_args: Vec<String>,
}

/// How the resumed agent is launched.
#[derive(Debug, Clone, Default)]
pub struct LaunchOptions {
    /// The first turn the resumed agent takes.
    pub prompt: Option<String>,
    /// One non-interactive turn.
    pub non_interactive: bool,
    /// Passed to the agent after its resume subcommand.
    pub agent_args: Vec<String>,
}

/// What [`write_resumable_session`] wrote.
#[derive(Debug, Clone, Serialize)]
pub struct AhrResumeResult {
    /// The AHR read.
    pub input: PathBuf,
    /// The agent resumed in.
    pub agent: SessionFileAgent,
    /// The import mode of the agent's capability.
    pub mode: AhrImportMode,
    /// The session is in the agent's own store (`native`).
    pub installed: bool,
    /// Where the session is.
    pub path: PathBuf,
    /// The agent-native session ID the agent resumes (a Codex thread ID, a
    /// Claude Code session ID, the writer's ID otherwise).
    pub native_session_id: String,
    pub cwd: Option<PathBuf>,
    /// The copy-pasteable command that resumes it (`native` only).
    pub resume_command: Option<String>,
    /// What the AHR read kept and left out.
    pub coverage: AhrReadCoverage,
    /// Every agent event of the AHR reached the session.
    pub lossless: bool,
    /// Tool calls keep the source agent's tool names.
    pub keeps_source_tool_names: bool,
    /// The versioned capability the import ran under: the registry revision
    /// and tested versions, the tool-name mapping, the target's context
    /// limit and compaction behaviour (`specs/Agent-Session-Supervision.md`
    /// §7.3).
    pub capability: AhrImportCapability,
    /// `sha256:<hex>` of the session file as written to `path`.
    pub artifact_digest: String,
    pub target_version: Option<TargetVersion>,
    pub identity: ResolvedIdentity,
    /// The command line `ah agent record` runs (`native` only).
    #[serde(skip)]
    pub agent_argv: Option<Vec<String>>,
}

/// The run of a resumed agent under `ah agent record`.
#[derive(Debug, Clone, Serialize)]
pub struct RecordedRun {
    /// The continuation's recording.
    pub recording: PathBuf,
    /// The agent exited successfully.
    pub success: bool,
    /// `ah agent record`'s exit code (`None` when a signal ended it).
    pub exit_code: Option<i32>,
    pub started_at: DateTime<Utc>,
    pub ended_at: DateTime<Utc>,
}

/// The continuation as the server stores it.
#[derive(Debug, Clone, Serialize)]
pub struct RegisteredContinuation {
    /// The continuation's session ID.
    pub session_id: String,
    /// The session it continues.
    pub continues_from: String,
    /// Frames of its recording the server acknowledged.
    pub uploaded_frames: u64,
}

/// The result of `ah session resume-ahr` and of `ah session resume --agent`.
#[derive(Debug, Clone, Serialize)]
pub struct ArchivedResumeResult {
    /// The server session resumed (`ah session resume` only).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    /// The executor the agent ran on.
    pub executor: String,
    #[serde(flatten)]
    pub resumed: AhrResumeResult,
    /// `None` with `--no-launch`, and for a structured-context agent.
    pub run: Option<RecordedRun>,
    /// `ah session resume` only, after a launch.
    pub continuation: Option<RegisteredContinuation>,
}

impl ResumeAhrArgs {
    pub async fn run(self, json: bool) -> Result<()> {
        let capability = capability_of(self.agent)?;
        let launches = launches_under_record(self.agent) && !self.no_launch;
        if !launches_under_record(self.agent) {
            refuse_launch_flags(self.agent, capability.mode, &self)?;
        }
        if capability.mode == AhrImportMode::Native && self.output.is_some() {
            bail!(
                "--output names where a structured-context session file goes; {} sessions are \
                 installed in its own store",
                self.agent.as_str()
            );
        }
        let launch = LaunchOptions {
            prompt: self.prompt.clone(),
            non_interactive: self.non_interactive,
            agent_args: self.agent_args.clone(),
        };
        check_launch_options(&launch, launches)?;
        let resumed = write_resumable_session(
            &self.ahr_file,
            self.agent,
            &self.identity.overrides(),
            self.target_version.as_deref(),
            self.output.as_deref(),
            &launch,
        )
        .await?;
        let run = if launches {
            let recording = match &self.record_to {
                Some(path) => path.clone(),
                None => default_continuation_recording(&self.ahr_file, &resumed),
            };
            Some(run_under_record(&resumed, &recording, terminal_output(json)).await?)
        } else {
            None
        };
        let result = ArchivedResumeResult {
            source_session_id: None,
            executor: LOCAL_EXECUTOR.to_string(),
            resumed,
            run,
            continuation: None,
        };
        report(&result, json)?;
        fail_on_agent_failure(&result)
    }
}

/// Whether `ah session resume-ahr` launches `agent` after the import: only
/// the agents whose transcript `ah agent record` follows
/// ([`ARCHIVED_RESUME_AGENTS`], Claude Code and Codex). Grok Build's import
/// is `native` too, but it is installed and its resume command printed.
pub fn launches_under_record(agent: SessionFileAgent) -> bool {
    ARCHIVED_RESUME_AGENTS.contains(&agent.as_str())
}

/// The flags that only mean something when the agent is launched.
fn refuse_launch_flags(
    agent: SessionFileAgent,
    mode: AhrImportMode,
    args: &ResumeAhrArgs,
) -> Result<()> {
    let given = [
        ("--prompt", args.prompt.is_some()),
        ("--non-interactive", args.non_interactive),
        ("--record-to", args.record_to.is_some()),
        ("-- <agent args>", !args.agent_args.is_empty()),
    ];
    if let Some((flag, _)) = given.iter().find(|(_, given)| *given) {
        if mode == AhrImportMode::Native {
            bail!(
                "{flag} launches the agent, but {} is not launched by `ah session resume-ahr`: \
                 its session is installed in its own store and the command that resumes it is \
                 printed",
                agent.as_str()
            );
        }
        bail!(
            "{flag} launches the agent, but {} is resumed through structured_context: its \
             session file is written and nothing is launched",
            agent.as_str()
        );
    }
    Ok(())
}

fn check_launch_options(launch: &LaunchOptions, launches: bool) -> Result<()> {
    if launches && launch.non_interactive && launch.prompt.is_none() {
        bail!("--non-interactive runs one turn and needs the prompt it takes");
    }
    Ok(())
}

/// The AHR import capability of `agent`, or an error naming why it has none
/// and which agents do.
pub fn capability_of(agent: SessionFileAgent) -> Result<AhrImportCapability> {
    let agent_type = agent.to_agent_type();
    ahr_import_capability(&agent_type).ok_or_else(|| {
        anyhow!(
            "{} cannot resume an AHR recording: {}. Resume it in claude-code, codex or grok \
             (a native session), or in goose, opencode, gemini or qwen (structured context)",
            agent.as_str(),
            ahr_import_unsupported_reason(&agent_type)
        )
    })
}

/// Read `ahr` and write the session `agent` continues (steps 1 and 2 of the
/// module documentation). Nothing is launched.
///
/// The session ID is `overrides.session_id`, else a fresh UUID for a native
/// agent (a resumed session is a new session of the agent, so it never takes
/// the ID the original has in some store), else the source's own for a
/// structured-context file. The working directory is `overrides.cwd`, else the
/// one the recording names, and must exist unless
/// `overrides.allow_missing_cwd`.
pub async fn write_resumable_session(
    ahr: &Path,
    agent: SessionFileAgent,
    overrides: &IdentityOverrides,
    target_version: Option<&str>,
    output: Option<&Path>,
    launch: &LaunchOptions,
) -> Result<AhrResumeResult> {
    let events = read_ahr_events(ahr)?;
    let GeneratedSession {
        capability,
        coverage,
        identity,
        target_version,
        content,
    } = generate_resumable_session(ahr, &events, agent, overrides, target_version).await?;
    let program = |name: &str| {
        target_version
            .as_ref()
            .and_then(|version| version.binary.as_ref())
            .map(|binary| binary.to_string_lossy().into_owned())
            .unwrap_or_else(|| name.to_string())
    };
    let (path, native_session_id, resume_command, agent_argv) = match agent {
        SessionFileAgent::ClaudeCode => {
            let cwd = required_cwd(&identity)?;
            let store = ClaudeSessionStore::from_env()?;
            let path = store.install(cwd, &identity.session_id, &content.bytes)?;
            let argv = resume_argv(agent, program("claude"), &identity.session_id, launch)?;
            let command =
                claude_resume_command(cwd, &identity.session_id, launch.prompt.as_deref())
                    .map_err(|error| anyhow!("cannot print the resume command: {error}"))?;
            (path, identity.session_id.clone(), Some(command), Some(argv))
        }
        SessionFileAgent::Codex => {
            let cwd = required_cwd(&identity)?;
            // The writer stores the thread under the session ID when it is a
            // UUID, else under a fresh one, and reports which.
            let thread =
                content.native_session_id.clone().unwrap_or_else(|| identity.session_id.clone());
            let store = CodexSessionStore::from_env()?;
            let path = store.install(&thread, Utc::now(), &content.bytes)?;
            let argv = resume_argv(agent, program("codex"), &thread, launch)?;
            let command = codex_resume_command(cwd, &thread, launch.prompt.as_deref())
                .map_err(|error| anyhow!("cannot print the resume command: {error}"))?;
            (path, thread, Some(command), Some(argv))
        }
        SessionFileAgent::Grok => {
            let cwd = required_cwd(&identity)?;
            let store = ah_agents::grok_session::GrokSessionStore::from_env()?;
            let installed = store.install(cwd, &identity.session_id, &content.bytes, || {
                grok_index_schema(target_version.as_ref())
            })?;
            let command = grok_resume_command(&store, cwd, &identity.session_id)
                .map_err(|error| anyhow!("cannot print the resume command: {error}"))?;
            (
                installed.chat_history,
                identity.session_id.clone(),
                Some(command),
                None,
            )
        }
        _ => {
            let output = match output {
                Some(path) if path.is_dir() => ConvertOutput::Directory(path.to_path_buf()),
                Some(path) => ConvertOutput::File(path.to_path_buf()),
                None => ConvertOutput::Directory(
                    ahr.parent().map(Path::to_path_buf).unwrap_or_default(),
                ),
            };
            let path = target_output_path(output, &identity.session_id, agent)?;
            write_session_content(&path, &content, false)?;
            let native_session_id =
                content.native_session_id.clone().unwrap_or_else(|| identity.session_id.clone());
            (path, native_session_id, None, None)
        }
    };
    let artifact_digest = artifact_digest(&path)?;
    Ok(AhrResumeResult {
        input: ahr.to_path_buf(),
        agent,
        mode: capability.mode,
        installed: capability.installs_in_native_store,
        path,
        native_session_id,
        cwd: identity.cwd.clone(),
        resume_command,
        lossless: coverage.lossless(),
        coverage,
        keeps_source_tool_names: capability.keeps_source_tool_names,
        capability,
        artifact_digest,
        target_version,
        identity,
        agent_argv,
    })
}

/// A session generated from an AHR prefix for `agent`, not yet written
/// anywhere: what [`generate_resumable_session`] returns, for the caller to
/// install in the agent's store (an archived resume) or write where a launch
/// carries it from (a seed, `crate::session_seed`).
pub struct GeneratedSession {
    /// The versioned capability the import runs under.
    pub capability: AhrImportCapability,
    /// What the read kept and what the target's writer loses.
    pub coverage: AhrReadCoverage,
    /// The session's identity (its fresh native ID, its working directory).
    pub identity: ResolvedIdentity,
    /// The agent version the session is stamped for.
    pub target_version: Option<TargetVersion>,
    /// The session file the production writer generated.
    pub content: ah_core::SessionFileContent,
}

/// Steps 1 and 2 of the module documentation, without writing anything:
/// read `events` (the AHR at `ahr`, or a prefix of it) with the reader every
/// import uses and generate `agent`'s session through its production
/// [`ah_core::AgentSessionWriter`].
///
/// The session ID is `overrides.session_id`, else a fresh UUID for a native
/// agent (a resumed session is a new session of the agent, so it never takes
/// the ID the original has in some store), else the source's own for a
/// structured-context file. The working directory is `overrides.cwd`, else the
/// one the recording names, and must exist unless
/// `overrides.allow_missing_cwd`.
///
/// # Errors
///
/// `agent` has no capability, the prefix holds no conversation, the identity
/// cannot be resolved, or the writer fails.
pub async fn generate_resumable_session(
    ahr: &Path,
    events: &[ah_recorder::AhrEvent],
    agent: SessionFileAgent,
    overrides: &IdentityOverrides,
    target_version: Option<&str>,
) -> Result<GeneratedSession> {
    let capability = capability_of(agent)?;
    let agent_type = agent.to_agent_type();
    let (mut timeline, source_identity, mut coverage) =
        ahr_events_to_timeline_with_coverage(ahr, agent_type.clone(), events)?;
    record_writer_fidelity(&mut coverage, &capability, &agent_type, &timeline);
    let has_conversation = timeline.events.iter().any(|event| {
        matches!(
            event.kind,
            ObservedEventKind::UserMessage { .. }
                | ObservedEventKind::AgentMessage { .. }
                | ObservedEventKind::ToolExecution { .. }
        )
    });
    if !has_conversation {
        bail!(
            "{} holds no conversation to resume ({} agent events, {} raw native records); \
             inspect it with `ah session-file inspect-ahr {}`",
            ahr.display(),
            coverage.agent_events,
            coverage.raw_native_records,
            ahr.display()
        );
    }
    let native = capability.mode == AhrImportMode::Native;
    let mut overrides = overrides.clone();
    if native && overrides.session_id.is_none() {
        overrides.session_id = Some(fresh_native_session_id(agent));
    }
    let identity = resolve_target_identity(&source_identity, &overrides, agent)?;
    let target_version = resolve_target_version(agent, target_version).await?;
    // The import runs under the registry entry of the version it writes for
    // (§7.3: the capability is versioned), when one holds that version.
    let capability = ahr_import_capability_for_version(
        &agent_type,
        target_version.as_ref().map(|version| version.version.as_str()),
    )
    .unwrap_or(capability);
    let writer = resumable_session_writer(agent, target_version.as_ref())?;
    timeline.session.session_id = identity.session_id.clone();
    timeline.session.cwd = identity.cwd_or_empty();
    let content = writer
        .generate_session_file(&timeline, timeline.len(), &timeline.session)
        .with_context(|| {
            format!(
                "writing a {} session from {}",
                agent.as_str(),
                ahr.display()
            )
        })?;
    print_identity_warnings(&identity);
    Ok(GeneratedSession {
        capability,
        coverage,
        identity,
        target_version,
        content,
    })
}

/// A fresh agent-native session ID for a new session of `agent`: a UUIDv7
/// for Grok Build, which names its sessions by time-ordered UUIDv7s
/// (`specs/3rd-Party-Agents/Grok-Build.md`, "Session ID format"), a UUIDv4
/// otherwise.
pub fn fresh_native_session_id(agent: SessionFileAgent) -> String {
    match agent {
        SessionFileAgent::Grok => uuid::Uuid::now_v7().to_string(),
        _ => uuid::Uuid::new_v4().to_string(),
    }
}

/// The production writer of a session `agent` resumes. It is
/// [`writer_for_agent`]'s, except for OpenCode: its store's schema differs
/// between releases, so the session is written into the empty store the
/// installed `opencode` (the binary an `ah opencode` launch runs) migrates
/// itself (`ah_agents::opencode_session::schema_template_from_binary`).
/// Without an installed binary the writer's minimal schema is used, which
/// the release that resumes it may not read; that is reported.
///
/// # Errors
///
/// The installed binary does not produce a template, or the agent has no
/// writer.
fn resumable_session_writer(
    agent: SessionFileAgent,
    target_version: Option<&TargetVersion>,
) -> Result<Box<dyn ah_core::AgentSessionWriter>> {
    if agent != SessionFileAgent::Opencode {
        return writer_for_agent(agent, target_version);
    }
    let binary = PathBuf::from(ah_agents::opencode::OpenCode::new().binary_path());
    let installed = binary.is_absolute() || which::which(&binary).is_ok();
    if !installed {
        tracing::warn!(
            binary = %binary.display(),
            "no installed opencode: the session is written with the minimal schema, which an \
             opencode release may not resume"
        );
        return writer_for_agent(agent, target_version);
    }
    let template = ah_agents::opencode_session::schema_template_from_binary(
        &binary,
        ah_agents::opencode_session::SCHEMA_TEMPLATE_TIMEOUT,
    )
    .with_context(|| {
        format!(
            "reading the store schema of the installed opencode ({})",
            binary.display()
        )
    })?;
    Ok(Box::new(
        ah_agents::OpenCodeSessionWriter::with_schema_template(template),
    ))
}

/// The schema of Grok's search index as the grok that will resume the
/// session creates it: the binary `--target-version` resolution found, else
/// the first `grok` on `PATH`
/// ([`ah_agents::grok_session::GrokIndexSchema::from_binary`]). Asked only
/// when the store already has an index.
fn grok_index_schema(
    target_version: Option<&TargetVersion>,
) -> Result<ah_agents::grok_session::GrokIndexSchema> {
    let binary = match target_version.and_then(|version| version.binary.clone()) {
        Some(binary) => binary,
        None => which::which("grok").context(
            "no installed grok to read the schema of its search index from; install grok, or \
             import into a GROK_HOME that has no search index yet",
        )?,
    };
    ah_agents::grok_session::GrokIndexSchema::from_binary(
        &binary,
        ah_agents::grok_session::INDEX_SCHEMA_TIMEOUT,
    )
}

/// The copy-pasteable command that resumes the installed Grok Build session
/// `session_id` in `cwd`: the registry's direct resume
/// ([`ah_agents::claude_code::session_store::resume_display_command`]), with
/// `GROK_HOME` named when the store is not grok's default, so the command
/// finds the session where it was installed.
fn grok_resume_command(
    store: &ah_agents::grok_session::GrokSessionStore,
    cwd: &Path,
    session_id: &str,
) -> std::result::Result<String, String> {
    let cwd = ah_agents::grok_session::canonical_working_directory(cwd);
    let command = ah_agents::claude_code::session_store::resume_display_command(
        ah_domain_types::AgentSoftware::Grok,
        &cwd,
        session_id,
        None,
    )?;
    let default_home = dirs::home_dir().map(|home| home.join(".grok"));
    if default_home.as_deref() == Some(store.grok_home.as_path()) {
        return Ok(command);
    }
    let home = ah_agents::claude_code::session_store::posix_single_quote(
        &store.grok_home.to_string_lossy(),
    );
    Ok(match command.split_once(" && ") {
        Some((cd, resume)) => format!(
            "{cd} && {}={home} {resume}",
            ah_agents::grok_session::GROK_HOME_ENV
        ),
        None => command,
    })
}

/// `sha256:<hex>` of the file at `path`: the digest of an import's written
/// artifact, read back from where it was written.
pub fn artifact_digest(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path)
        .with_context(|| format!("reading the written session {}", path.display()))?;
    Ok(format!("sha256:{}", hex::encode(Sha256::digest(&bytes))))
}

/// What the preflight of a continuation import into `agent` read: the
/// capability it would run under and the coverage of the AHR. Nothing was
/// written.
#[derive(Debug, Clone, Serialize)]
pub struct AhrImportPreflight {
    /// The target agent.
    pub agent: SessionFileAgent,
    /// The capability the import would run under.
    pub capability: AhrImportCapability,
    /// What reading the AHR kept and left out.
    pub coverage: AhrReadCoverage,
}

/// Record in `coverage` what the production writer of `agent_type` loses
/// of `timeline` and which tool names it renames.
fn record_writer_fidelity(
    coverage: &mut AhrReadCoverage,
    capability: &AhrImportCapability,
    agent_type: &ah_core::AgentType,
    timeline: &ah_core::ObservedEventTimeline,
) {
    coverage.record_writer_losses(&capability.losses_in(timeline));
    if let Some(writer) = production_writer_fidelity(agent_type) {
        coverage.record_tool_renames(writer.renamed_tools(timeline));
        coverage.record_dangling_tool_call_handling(writer.dangling_tool_calls);
    }
}

/// The fail-closed preflight of an AHR continuation import into `agent`
/// (`specs/Agent-Session-Supervision.md` §7.3): an agent that is no
/// continuation target is refused before the AHR is read; otherwise the AHR
/// is read with the reader every import uses, and the import is judged under
/// the default context policy. Nothing is written and nothing is allocated,
/// so a refusal leaves no trace. The error of a refusal is an
/// [`ah_agents::ahr_import::AhrImportRefusal`].
///
/// # Errors
///
/// The refusal, or a failure to read the AHR.
pub fn preflight_continuation_import(
    ahr: &Path,
    agent: SessionFileAgent,
) -> Result<AhrImportPreflight> {
    let agent_type = agent.to_agent_type();
    let capability = continuation_target(&agent_type)?;
    let events = read_ahr_events(ahr)?;
    preflight_continuation_events(ahr, &events, agent, capability, |_| false)
}

/// [`preflight_continuation_import`] over `events` (the AHR at `ahr`, or a
/// prefix of it), for a target whose `capability` the caller has already
/// looked up with [`continuation_target`]. A refusal for which `exempt`
/// answers `true` is admitted instead: the waiver of a consumer whose spec
/// grants one (a same-agent seed, `crate::session_seed`). Nothing is
/// written.
///
/// # Errors
///
/// The refusal that is not exempt, or a failure to read the events.
pub fn preflight_continuation_events(
    ahr: &Path,
    events: &[ah_recorder::AhrEvent],
    agent: SessionFileAgent,
    capability: AhrImportCapability,
    exempt: impl Fn(&ah_agents::ahr_import::AhrImportRefusal) -> bool,
) -> Result<AhrImportPreflight> {
    let agent_type = agent.to_agent_type();
    let (timeline, _, mut coverage) =
        ahr_events_to_timeline_with_coverage(ahr, agent_type.clone(), events)?;
    record_writer_fidelity(&mut coverage, &capability, &agent_type, &timeline);
    match capability.admit_under_default_context_policy(
        &agent_type,
        &AhrImportFidelity {
            lossless: coverage.lossless(),
            // Nothing measures a history in the target model's tokens yet.
            history_tokens: None,
        },
    ) {
        Ok(()) => {}
        Err(refusal) if exempt(&refusal) => {
            tracing::info!(agent = agent.as_str(), %refusal, "admitted under a waiver");
        }
        Err(refusal) => return Err(refusal.into()),
    }
    Ok(AhrImportPreflight {
        agent,
        capability,
        coverage,
    })
}

/// The command line of `agent`'s own resume of its native session
/// `native_session_id`, run as `program`: `program`, the one-turn mode when
/// `launch.non_interactive` (`-p` for Claude Code, `exec` for Codex), the
/// caller's `launch.agent_args`, then the recovery capability registry's
/// direct resume (`claude --resume <id> -- [prompt]`, `codex resume <thread>
/// [prompt]`; `ah_recovery_capability::LaunchRecipe::direct_argv`). The
/// agent's options go before the registry's words, where its recipe places
/// options.
///
/// # Errors
///
/// `agent` has no native resume recipe in the registry, or the recipe
/// refuses the id or the prompt (a non-UUID Claude Code id, a NUL byte).
pub fn resume_argv(
    agent: SessionFileAgent,
    program: String,
    native_session_id: &str,
    launch: &LaunchOptions,
) -> Result<Vec<String>> {
    let recipe = ah_core::resume_recipe(&agent.to_agent_type())
        .map_err(|reason| anyhow!("{} cannot be resumed: {reason}", agent.as_str()))?;
    let mut argv = vec![program];
    if launch.non_interactive {
        // The one-turn mode of the two `native` agents.
        argv.push(match agent {
            SessionFileAgent::Codex => "exec".to_string(),
            _ => "-p".to_string(),
        });
    }
    argv.extend(launch.agent_args.iter().cloned());
    argv.extend(
        recipe
            .direct_argv(native_session_id, launch.prompt.as_deref())
            .map_err(|error| anyhow!("cannot resume {}: {error}", agent.as_str()))?,
    );
    Ok(argv)
}

/// The working directory a resume of `ahr` in `agent` runs in:
/// `overrides.cwd`, else the one the recording names (`None` when neither
/// names one). Whether it exists is not checked here: an executor checks it
/// against the roots it serves first, and [`write_resumable_session`] checks
/// that it exists.
pub fn resume_cwd(
    ahr: &Path,
    agent: SessionFileAgent,
    overrides: &IdentityOverrides,
) -> Result<Option<PathBuf>> {
    let events = read_ahr_events(ahr)?;
    let (_, source_identity, _) =
        ahr_events_to_timeline_with_coverage(ahr, agent.to_agent_type(), &events)?;
    let overrides = IdentityOverrides {
        // The resumed session always gets a fresh native id; one is named so
        // that the source's own id format is not judged here.
        session_id: Some(uuid::Uuid::new_v4().to_string()),
        cwd: overrides.cwd.clone(),
        allow_missing_cwd: true,
    };
    match resolve_target_identity(&source_identity, &overrides, agent) {
        Ok(identity) => Ok(identity.cwd),
        Err(error) if source_identity.metadata_cwds.is_empty() && overrides.cwd.is_none() => {
            tracing::debug!(error = %format!("{error:#}"), "the recording names no cwd");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// The resolved cwd. Claude Code keys its store by it and both agents resume
/// in it, so identity resolution has refused a session without one; this
/// guards that invariant.
fn required_cwd(identity: &ResolvedIdentity) -> Result<&Path> {
    identity.cwd.as_deref().context(
        "the recording names no working directory to resume the session in; pass --cwd <dir>",
    )
}

fn default_continuation_recording(ahr: &Path, resumed: &AhrResumeResult) -> PathBuf {
    let stem = ahr
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_else(|| "session".to_string());
    ahr.with_file_name(format!(
        "{stem}.continuation-{}.ahr",
        resumed.native_session_id
    ))
}

/// Where the output of the agent run by [`run_under_record`] goes.
#[derive(Debug, Clone)]
pub enum RecordOutput {
    /// The caller's terminal: standard input, output and error inherited.
    Terminal,
    /// The caller's terminal, with the agent's standard output sent to
    /// standard error, so the command's own standard output carries its JSON
    /// result alone (`--json`).
    TerminalToStderr,
    /// No terminal (an executor's daemon): standard input is empty, and the
    /// agent's standard output and error are written to this file.
    File(PathBuf),
}

/// Run the resumed agent under `ah agent record` (step 3): this executable's
/// `agent record --headless`, which records the agent's terminal into
/// `recording`, in the session's working directory. The agent's own store
/// variable (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`) is named to the recorder too
/// (`--env`), so its session-file watcher looks where the agent writes, and so
/// is the native transcript that was installed (`--follow-native-session`):
/// the recorder follows that one file from its length now, so the turns the
/// resumed agent appends become the continuation's conversation events and
/// the history it was installed with is not recorded again
/// (`specs/AHR-Event-Fusion.md`, "Native Session Ownership Invariant").
pub async fn run_under_record(
    resumed: &AhrResumeResult,
    recording: &Path,
    output: RecordOutput,
) -> Result<RecordedRun> {
    run_under_record_with_env(resumed, recording, output, &[]).await
}

/// [`run_under_record`] with `env` added to the environment `ah agent record`
/// and the resumed agent run with: an executor's resume of a Manager session
/// gives it the credentials the hub sent (`ResumeAgent.credential_env`, FM23
/// step 5). The values go into the process environment, never onto a command
/// line, where any process could read them.
pub async fn run_under_record_with_env(
    resumed: &AhrResumeResult,
    recording: &Path,
    output: RecordOutput,
    env: &[(String, String)],
) -> Result<RecordedRun> {
    let argv = resumed.agent_argv.as_ref().context("only a native session is launched")?;
    let cwd = required_cwd(&resumed.identity)?;
    let launch = RecordLaunch {
        agent: resumed.agent,
        argv,
        cwd,
        follow_native_session: resumed.installed.then_some(resumed.path.as_path()),
        // Installed from the archived recording, whose server copy holds all
        // of it: the recorder lists it (Fleet-Session-Archive.md §3
        // "Exclusions").
        follow_in_place: false,
        env,
    };
    run_launch_under_record(&launch, recording, output).await
}

/// What [`run_launch_under_record`] runs: the agent's resume command line, in
/// the session's working directory, and the native transcript the recorder
/// follows from its current length (the session the agent resumes).
#[derive(Debug, Clone, Copy)]
pub struct RecordLaunch<'a> {
    pub agent: SessionFileAgent,
    pub argv: &'a [String],
    pub cwd: &'a Path,
    pub follow_native_session: Option<&'a Path>,
    /// `follow_native_session` is a native session resumed in place, not one
    /// installed from an archived recording: the recorder does not list it in
    /// the ledger of recorded native sessions, so a later import still
    /// uploads its history (`specs/Fleet-Session-Archive.md` §3
    /// "Exclusions", `--follow-native-session-in-place`).
    pub follow_in_place: bool,
    /// Variables added to the environment `ah agent record` and the agent run
    /// with (a resumed Manager session's credentials; empty otherwise). Passed
    /// through the process environment only, never as arguments.
    pub env: &'a [(String, String)],
}

/// [`run_under_record`] for a launch named directly: the archived resume's
/// installed session, or a native session resumed in place
/// ([`crate::server::native_resume_executor`]).
pub async fn run_launch_under_record(
    launch: &RecordLaunch<'_>,
    recording: &Path,
    output: RecordOutput,
) -> Result<RecordedRun> {
    let RecordLaunch {
        agent,
        argv,
        cwd,
        follow_native_session,
        follow_in_place,
        env,
    } = *launch;
    crate::shield_refusal::refuse_an_agent_without_the_proxy(Some(cwd), "a resume")?;
    if let Some(parent) = recording.parent().filter(|parent| !parent.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating the directory of {}", recording.display()))?;
    }
    if recording.exists() {
        bail!(
            "the continuation's recording {} already exists; name another with --record-to",
            recording.display()
        );
    }
    let ah = std::env::current_exe().context("locating this ah executable")?;
    let mut command = tokio::process::Command::new(&ah);
    command.args(["agent", "record", "--headless", "--agent-software"]);
    command.arg(match agent {
        SessionFileAgent::Codex => "codex",
        _ => "claude",
    });
    command.arg("--session-id").arg(uuid::Uuid::new_v4().to_string());
    command.arg("--out-file").arg(recording);
    let store_env = match agent {
        SessionFileAgent::Codex => CODEX_HOME_ENV,
        _ => ah_agents::claude_code::session_store::CLAUDE_CONFIG_DIR_ENV,
    };
    if let Some(value) = std::env::var_os(store_env).filter(|value| !value.is_empty()) {
        command.arg("--env").arg(format!("{store_env}={}", value.to_string_lossy()));
    }
    if let Some(transcript) = follow_native_session {
        command.arg("--follow-native-session").arg(transcript);
        if follow_in_place {
            command.arg("--follow-native-session-in-place");
        }
    }
    command.arg("--").args(argv).current_dir(cwd);
    command.envs(
        env.iter()
            .filter(|(name, _)| !name.trim().is_empty())
            .map(|(name, value)| (name.as_str(), value.as_str())),
    );
    match &output {
        RecordOutput::Terminal => {
            command.stdin(Stdio::inherit());
        }
        RecordOutput::TerminalToStderr => {
            command.stdin(Stdio::inherit()).stdout(Stdio::from(std::io::stderr()));
        }
        RecordOutput::File(path) => {
            let log = std::fs::File::create(path)
                .with_context(|| format!("creating the agent's output log {}", path.display()))?;
            let log_err = log
                .try_clone()
                .with_context(|| format!("opening the agent's output log {}", path.display()))?;
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(log))
                .stderr(Stdio::from(log_err));
        }
    }
    let started_at = Utc::now();
    let status = command
        .status()
        .await
        .with_context(|| format!("running `{} agent record`", ah.display()))?;
    let ended_at = Utc::now();
    if !recording.is_file() {
        bail!(
            "`ah agent record` ({status}) wrote no recording at {}",
            recording.display()
        );
    }
    Ok(RecordedRun {
        recording: recording.to_path_buf(),
        success: status.success(),
        exit_code: status.code(),
        started_at,
        ended_at,
    })
}

/// `ah session resume <server-session-id> --agent claude-code|codex`.
#[derive(Debug, Clone)]
pub struct ArchivedResumeRequest {
    pub session_id: String,
    pub agent: SessionFileAgent,
    pub executor: Option<String>,
    pub identity: IdentityOverrides,
    pub target_version: Option<String>,
    pub launch: LaunchOptions,
    pub no_launch: bool,
}

/// Where `--executor` says the session resumes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutorTarget {
    /// This machine (`--executor local`, the default).
    Local,
    /// The enrolled executor with this id, which the server asks over the
    /// enrollment control channel.
    Enrolled(String),
}

impl ExecutorTarget {
    /// The target `--executor` names.
    pub fn from_flag(executor: Option<&str>) -> Result<Self> {
        match executor.map(str::trim) {
            None | Some(LOCAL_EXECUTOR) => Ok(Self::Local),
            Some("") => bail!("--executor needs an executor id, or `{LOCAL_EXECUTOR}`"),
            Some(other) => Ok(Self::Enrolled(other.to_string())),
        }
    }
}

/// Resume the server session `request.session_id` (the four steps of the
/// module documentation): on this machine, or on the enrolled executor
/// `--executor` names.
pub async fn resume_archived_session(
    target: &RestTarget,
    request: ArchivedResumeRequest,
    json: bool,
) -> Result<()> {
    let executor = ExecutorTarget::from_flag(request.executor.as_deref())?;
    capability_of(request.agent)?;
    if !launches_under_record(request.agent) {
        bail!(
            "`ah session resume --agent` resumes in {}; {} is not launched under `ah agent \
             record`, so use `ah session resume-ahr --agent {}` on the downloaded recording",
            ARCHIVED_RESUME_AGENTS.join(" or "),
            request.agent.as_str(),
            request.agent.as_str()
        );
    }
    if let ExecutorTarget::Enrolled(executor_id) = &executor {
        return launch_on_executor(target, &request, executor_id, json).await;
    }
    check_launch_options(&request.launch, !request.no_launch)?;
    let workdir = tempfile::Builder::new()
        .prefix("ah-session-resume-")
        .tempdir()
        .context("creating a temporary directory for the downloaded recording")?;
    let ahr = workdir.path().join(format!("session-{}.ahr", request.session_id));
    download_recording(target, &request.session_id, &ahr).await?;
    let resumed = write_resumable_session(
        &ahr,
        request.agent,
        &request.identity,
        request.target_version.as_deref(),
        None,
        &request.launch,
    )
    .await?;
    if request.no_launch {
        let result = ArchivedResumeResult {
            source_session_id: Some(request.session_id.clone()),
            executor: LOCAL_EXECUTOR.to_string(),
            resumed,
            run: None,
            continuation: None,
        };
        return report(&result, json);
    }
    let recording = workdir.path().join("continuation.ahr");
    let run = run_under_record(&resumed, &recording, terminal_output(json)).await?;
    let continuation = match register_and_upload(target, &request.session_id, &resumed, &run).await
    {
        Ok(continuation) => continuation,
        Err(error) => {
            // The run happened; its recording must outlive this failure.
            let kept = workdir.keep();
            return Err(error.context(format!(
                "the continuation was recorded at {} but not registered on the server",
                kept.join("continuation.ahr").display()
            )));
        }
    };
    let result = ArchivedResumeResult {
        source_session_id: Some(request.session_id.clone()),
        executor: LOCAL_EXECUTOR.to_string(),
        resumed,
        run: Some(run),
        continuation: Some(continuation),
    };
    report(&result, json)?;
    fail_on_agent_failure(&result)
}

/// The terminal mode of a launch from this command.
fn terminal_output(json: bool) -> RecordOutput {
    if json {
        RecordOutput::TerminalToStderr
    } else {
        RecordOutput::Terminal
    }
}

/// Why a recording download failed.
#[derive(Debug)]
pub enum DownloadFailure {
    /// The server answered that the caller may not read the session, or that
    /// it is not there for the caller (`403`, `404`): from an executor's
    /// credential that is the same refusal.
    Refused(anyhow::Error),
    /// Anything else: no answer, another status, not an AHR file, a local
    /// write.
    Failed(anyhow::Error),
}

impl DownloadFailure {
    fn into_error(self) -> anyhow::Error {
        match self {
            Self::Refused(error) | Self::Failed(error) => error,
        }
    }
}

/// Download the session's `events.ahr` into `path`.
pub async fn download_recording(target: &RestTarget, session_id: &str, path: &Path) -> Result<()> {
    download_recording_classified(target, session_id, path)
        .await
        .map_err(DownloadFailure::into_error)
}

/// [`download_recording`], telling a refusal apart from a failure.
pub async fn download_recording_classified(
    target: &RestTarget,
    session_id: &str,
    path: &Path,
) -> std::result::Result<(), DownloadFailure> {
    let server = target.base_url().as_str().trim_end_matches('/').to_string();
    let route = format!(
        "/api/v1/sessions/{}/recording?format={SESSION_RECORDING_FORMAT_AHR}",
        crate::rest_cli::encode_path_segment_path(session_id)
    );
    let document = target.get_raw_with_status(&route).await.map_err(|error| {
        DownloadFailure::Failed(anyhow!(
            "cannot reach the server {server} to download session {session_id}: {error:#}"
        ))
    })?;
    let body = String::from_utf8_lossy(&document.bytes);
    match document.status.as_u16() {
        200 => {}
        404 if body.contains("has no recording") => {
            return Err(DownloadFailure::Failed(anyhow!(
                "session {session_id} has no recording on {server}, so there is nothing to resume"
            )));
        }
        404 => {
            return Err(DownloadFailure::Refused(anyhow!(
                "session {session_id} was not found on {server}"
            )));
        }
        401 | 403 => {
            return Err(DownloadFailure::Refused(anyhow!(
                "{server} refused the download of session {session_id} (HTTP {}): {body}",
                document.status.as_u16()
            )));
        }
        status => {
            return Err(DownloadFailure::Failed(anyhow!(
                "downloading the recording of session {session_id} from {server} failed with \
                 HTTP {status}: {body}"
            )));
        }
    }
    if document.content_type.as_deref() != Some(SESSION_RECORDING_AHR_CONTENT_TYPE) {
        return Err(DownloadFailure::Failed(anyhow!(
            "{server} answered the recording download of session {session_id} with {}, not an \
             AHR file ({SESSION_RECORDING_AHR_CONTENT_TYPE}); the server predates `?format=ahr`",
            document.content_type.as_deref().unwrap_or("no content type")
        )));
    }
    std::fs::write(path, &document.bytes)
        .with_context(|| format!("writing the downloaded recording to {}", path.display()))
        .map_err(DownloadFailure::Failed)
}

// ---------------------------------------------------------------------------
// Resuming on another executor
// ---------------------------------------------------------------------------

/// How often the continuation's status is read while its executor runs it.
const CONTINUATION_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);

/// The longest a launched continuation is waited for: the server's own bound
/// on an executor's agent run (`EXECUTE_AGENT_TIMEOUT`, 24 hours).
const CONTINUATION_WAIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// How long a continuation whose status is already terminal is read again for
/// the outcome the hub records when the executor's answer reaches it.
const CONTINUATION_OUTCOME_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// The result of `ah session resume <id> --agent <a> --executor <e>` when
/// `<e>` is an enrolled executor.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteResumeResult {
    /// The server session resumed (an archived resume).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_session_id: Option<String>,
    /// The native session resumed in place, `<agent>:<native-id>` (a native
    /// resume, `--native`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_session: Option<String>,
    /// The executor the agent ran on.
    pub executor: String,
    pub agent: SessionFileAgent,
    /// The continuation the server placed on the executor.
    pub continuation: RemoteContinuation,
}

/// The continuation of a remote resume, as the server reports it.
#[derive(Debug, Clone, Serialize)]
pub struct RemoteContinuation {
    pub session_id: String,
    /// The server session it continues; none for a native session resumed
    /// in place, which the server never held.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub continues_from: Option<String>,
    /// The native session it resumed in place (`<agent>:<native-id>`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_source: Option<String>,
    /// Its terminal status (`completed`, `failed`, …).
    pub status: String,
    /// `ah agent record`'s exit code on the executor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// The agent-native session the executor resumed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Recording frames the executor uploaded.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub uploaded_frames: Option<u64>,
    /// The executor's (or the server's) refusal code when it did not run.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
}

/// The flags a resume on another executor cannot honour, each with why.
fn check_remote_options(request: &ArchivedResumeRequest, executor_id: &str) -> Result<()> {
    let refuse = |flag: &str, why: &str| -> Result<()> {
        bail!("{flag} cannot be used with --executor {executor_id}: {why}")
    };
    if request.no_launch {
        refuse(
            "--no-launch",
            "an enrolled executor installs the session in order to resume it; run `ah session \
             resume <id> --agent <agent> --no-launch` on that machine to install it only",
        )?;
    }
    if !request.launch.non_interactive || request.launch.prompt.is_none() {
        bail!(
            "--executor {executor_id} runs the resumed agent for one non-interactive turn, since \
             no terminal is attached to an executor's agent; pass --non-interactive and the turn \
             it takes with --message"
        );
    }
    if !request.launch.agent_args.is_empty() {
        refuse(
            "-- <agent args>",
            "the executor runs the agent's own resume command only",
        )?;
    }
    if request.target_version.is_some() {
        refuse(
            "--target-version",
            "the executor stamps the version of the agent it has installed",
        )?;
    }
    if request.identity.allow_missing_cwd {
        refuse(
            "--allow-missing-cwd",
            "the executor resumes only in a working directory that exists there",
        )?;
    }
    if request.identity.session_id.is_some() {
        refuse("a native session id", "the executor chooses a fresh one")?;
    }
    Ok(())
}

/// Ask the server to resume the session on the enrolled executor
/// `executor_id` (`POST /api/v1/sessions/{id}/continuations/launch`) and
/// follow the continuation it places there until it ends.
///
/// The request names a continuation id chosen here, so a retry after an
/// answer that was lost reaches the same continuation instead of starting a
/// second run.
async fn launch_on_executor(
    target: &RestTarget,
    request: &ArchivedResumeRequest,
    executor_id: &str,
    json: bool,
) -> Result<()> {
    check_remote_options(request, executor_id)?;
    let body = ah_rest_api_contract::SessionContinuationLaunchRequest {
        executor: executor_id.to_string(),
        agent: request.agent.as_str().to_string(),
        prompt: request.launch.prompt.clone().unwrap_or_default(),
        cwd: request.identity.cwd.as_ref().map(|cwd| cwd.to_string_lossy().into_owned()),
        continuation_id: Some(uuid::Uuid::new_v4().to_string()),
    };
    let route = format!(
        "/api/v1/sessions/{}/continuations/launch",
        crate::rest_cli::encode_path_segment_path(&request.session_id)
    );
    let text = post_launch(
        target,
        &route,
        &body,
        &format!("session {}", request.session_id),
        executor_id,
    )
    .await?;
    let launched: ah_rest_api_contract::SessionContinuationLaunchResponse =
        serde_json::from_str(&text).with_context(|| {
            format!("decoding the server's answer to the resume on executor {executor_id}: {text}")
        })?;
    let continuation = follow_continuation(
        target,
        &launched.session_id,
        &launched.executor,
        Some(&launched.continues_from),
    )
    .await?;
    let result = RemoteResumeResult {
        source_session_id: Some(request.session_id.clone()),
        native_session: None,
        executor: launched.executor.clone(),
        agent: request.agent,
        continuation,
    };
    report_remote_result(&result, json)
}

/// Print a remote resume's result, and fail unless its continuation
/// completed: a refusal names the executor and its code, a failed agent its
/// exit code.
fn report_remote_result(result: &RemoteResumeResult, json: bool) -> Result<()> {
    if json {
        print_json(result)?;
    } else {
        write_stdout(format_remote_result(result))?;
    }
    let continuation_ok = result.continuation.status == "completed"
        && result.continuation.error_code.is_none()
        && result.continuation.exit_code.is_none_or(|code| code == 0);
    if !continuation_ok {
        let continuation = &result.continuation;
        bail!(
            "the resume on executor {} did not complete: continuation {} ended {}{}",
            result.executor,
            continuation.session_id,
            continuation.status,
            match (&continuation.error_code, &continuation.error_message) {
                (Some(code), Some(message)) => format!(" ({code}: {message})"),
                (Some(code), None) => format!(" ({code})"),
                _ => continuation
                    .exit_code
                    .map(|code| format!(" (`ah agent record` exit code {code})"))
                    .unwrap_or_default(),
            }
        );
    }
    Ok(())
}

/// `POST` a placed resume (`route`, `body`) and answer the server's JSON
/// body, retrying when no answer came (the body names a continuation id
/// chosen by the caller, so asking again reaches the same continuation). A
/// refusal fails naming `subject`, the executor and the server's detail.
async fn post_launch<B: Serialize>(
    target: &RestTarget,
    route: &str,
    body: &B,
    subject: &str,
    executor_id: &str,
) -> Result<String> {
    let server = target.base_url().as_str().trim_end_matches('/').to_string();
    let mut attempt = 0;
    let (status, text) = loop {
        attempt += 1;
        match target.send_json_status(reqwest::Method::POST, route, Some(body)).await {
            Ok(answer) => break answer,
            // No answer: the same continuation id makes asking again safe.
            Err(error) if attempt < 3 => {
                tracing::warn!(error = %format!("{error:#}"), "asking the server again");
                tokio::time::sleep(std::time::Duration::from_millis(500 * attempt)).await;
            }
            Err(error) => {
                return Err(error.context(format!(
                    "cannot reach the server {server} to resume {subject} on executor \
                     {executor_id}"
                )));
            }
        }
    };
    if !status.is_success() {
        bail!(
            "{server} refused to resume {subject} on executor {executor_id} (HTTP {}): {}",
            status.as_u16(),
            problem_detail(&text)
        );
    }
    Ok(text)
}

// ---------------------------------------------------------------------------
// Resuming a native session in place on an executor (FSA7b)
// ---------------------------------------------------------------------------

/// A native session as `--native` names it: `<agent>:<native-session-id>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeSessionRef {
    /// `claude-code` or `codex`.
    pub agent: SessionFileAgent,
    /// The agent's own session id (a Claude Code session id, a Codex thread
    /// id), a lower-case hyphenated UUID.
    pub native_session_id: String,
}

impl NativeSessionRef {
    /// Parse `<agent>:<native-session-id>`.
    pub fn parse(value: &str) -> Result<Self> {
        let Some((agent, id)) = value.split_once(':') else {
            bail!(
                "--native takes <agent>:<native-session-id> (for example \
                 claude-code:11111111-2222-4333-8444-555555555555), not '{value}'"
            );
        };
        if !ARCHIVED_RESUME_AGENTS.contains(&agent) {
            bail!(
                "--native {value}: a native session is resumed in place in {}, not in '{agent}'",
                ARCHIVED_RESUME_AGENTS.join(" or ")
            );
        }
        let canonical = uuid::Uuid::parse_str(id)
            .ok()
            .filter(|parsed| parsed.hyphenated().to_string() == id);
        if canonical.is_none() {
            bail!(
                "--native {value}: '{id}' is not a native session id; {agent} names its sessions \
                 by lower-case hyphenated UUIDs"
            );
        }
        Ok(Self {
            agent: SessionFileAgent::from_export_format(agent)?,
            native_session_id: id.to_string(),
        })
    }

    /// `<agent>:<native-session-id>`.
    pub fn label(&self) -> String {
        format!("{}:{}", self.agent.as_str(), self.native_session_id)
    }
}

/// `ah session resume --native` is not available in this release: refused
/// before its other flags are read and before a server is asked, in the words
/// the server's route answers with.
pub fn refuse_native_resume_in_this_release() -> Result<()> {
    bail!(
        "{}",
        ah_rest_api_contract::NATIVE_SESSION_RESUME_UNAVAILABLE
    )
}

/// `ah session resume --native <agent>:<native-id> --executor <e>`.
#[derive(Debug, Clone)]
pub struct NativeResumeRequest {
    pub native: NativeSessionRef,
    pub executor: Option<String>,
    /// The flags an archived resume takes, refused here with why.
    pub cwd: Option<PathBuf>,
    pub allow_missing_cwd: bool,
    pub target_version: Option<String>,
    pub no_launch: bool,
    pub launch: LaunchOptions,
}

/// The flags a native resume in place cannot honour, each with why, and the
/// executor it runs on.
fn check_native_options(request: &NativeResumeRequest) -> Result<String> {
    let native = request.native.label();
    let executor_id = match ExecutorTarget::from_flag(request.executor.as_deref())? {
        ExecutorTarget::Enrolled(executor_id) => executor_id,
        ExecutorTarget::Local => bail!(
            "--native {native} resumes the session in place on the enrolled executor whose \
             store holds it: name it with --executor <executor>. Resuming a native session of \
             this machine through the server is not built; run the agent's own resume here \
             instead (`claude --resume <id>`, `codex resume <thread>`)"
        ),
    };
    let refuse = |flag: &str, why: &str| -> Result<()> {
        bail!("{flag} cannot be used with --native {native}: {why}")
    };
    if request.cwd.is_some() {
        refuse(
            "--cwd",
            "the session resumes in place, in the working directory it recorded",
        )?;
    }
    if request.allow_missing_cwd {
        refuse(
            "--allow-missing-cwd",
            "the session resumes only in the working directory it recorded, which must exist",
        )?;
    }
    if request.target_version.is_some() {
        refuse(
            "--target-version",
            "nothing is written; the agent installed on the executor resumes its own session",
        )?;
    }
    if request.no_launch {
        refuse(
            "--no-launch",
            "the session is already installed where it is; resuming it is the launch",
        )?;
    }
    if !request.launch.non_interactive || request.launch.prompt.is_none() {
        bail!(
            "--native {native} runs the resumed agent for one non-interactive turn on executor \
             {executor_id}, since no terminal is attached to an executor's agent; pass \
             --non-interactive and the turn it takes with --message"
        );
    }
    if !request.launch.agent_args.is_empty() {
        refuse(
            "-- <agent args>",
            "the executor runs the agent's own resume command only",
        )?;
    }
    Ok(executor_id)
}

/// Ask the server to resume the native session in place on the enrolled
/// executor whose store holds it (`POST /api/v1/native-sessions/resume`), and
/// follow the continuation it places there until it ends
/// (Fleet-Session-Archive.md §5, "Native session in place").
pub async fn resume_native_session(
    target: &RestTarget,
    request: NativeResumeRequest,
    json: bool,
) -> Result<()> {
    let executor_id = check_native_options(&request)?;
    let native = request.native.label();
    let body = ah_rest_api_contract::NativeSessionResumeRequest {
        executor: executor_id.clone(),
        agent: request.native.agent.as_str().to_string(),
        native_session_id: request.native.native_session_id.clone(),
        prompt: request.launch.prompt.clone().unwrap_or_default(),
        continuation_id: Some(uuid::Uuid::new_v4().to_string()),
    };
    let text = post_launch(
        target,
        "/api/v1/native-sessions/resume",
        &body,
        &format!("native session {native}"),
        &executor_id,
    )
    .await?;
    let launched: ah_rest_api_contract::NativeSessionResumeResponse = serde_json::from_str(&text)
        .with_context(|| {
        format!(
            "decoding the server's answer to the resume of native session {native} on \
                 executor {executor_id}: {text}"
        )
    })?;
    let continuation =
        follow_continuation(target, &launched.session_id, &launched.executor, None).await?;
    let result = RemoteResumeResult {
        source_session_id: None,
        native_session: Some(native),
        executor: launched.executor.clone(),
        agent: request.native.agent,
        continuation,
    };
    report_remote_result(&result, json)
}

/// The `detail` of a problem document, else the body itself.
fn problem_detail(text: &str) -> String {
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|value| {
            value
                .get("detail")
                .or_else(|| value.get("message"))
                .and_then(|detail| detail.as_str())
                .map(str::to_string)
        })
        .unwrap_or_else(|| text.to_string())
}

/// Read the continuation until its status is terminal, and its outcome from
/// the labels the server records on it.
async fn follow_continuation(
    target: &RestTarget,
    session_id: &str,
    executor: &str,
    continues_from: Option<&str>,
) -> Result<RemoteContinuation> {
    let route = format!(
        "/api/v1/sessions/{}",
        crate::rest_cli::encode_path_segment_path(session_id)
    );
    let deadline = tokio::time::Instant::now() + CONTINUATION_WAIT_LIMIT;
    // The status can turn terminal before the outcome is recorded: the
    // executor's uploaded recording carries the run's own status events, and
    // the hub writes the outcome labels only when the executor's answer
    // reaches it. So a terminal status waits, for a bounded grace, for the
    // outcome labels too.
    let mut terminal_since: Option<tokio::time::Instant> = None;
    let session = loop {
        let session: serde_json::Value = target.get_json(&route).await.with_context(|| {
            format!("reading the continuation {session_id} on executor {executor}")
        })?;
        let status = session["status"].as_str().unwrap_or_default().to_string();
        if is_terminal_status(&status) {
            let now = tokio::time::Instant::now();
            let since = *terminal_since.get_or_insert(now);
            if has_continuation_outcome(&session)
                || now.duration_since(since) >= CONTINUATION_OUTCOME_GRACE
            {
                break session;
            }
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "the continuation {session_id} on executor {executor} did not end within {} hours",
                CONTINUATION_WAIT_LIMIT.as_secs() / 3600
            );
        }
        tokio::time::sleep(CONTINUATION_POLL_INTERVAL).await;
    };
    let label = |name: &str| session["task"]["labels"][name].as_str().map(str::to_string);
    Ok(RemoteContinuation {
        session_id: session_id.to_string(),
        continues_from: session["continuesFrom"].as_str().or(continues_from).map(str::to_string),
        native_source: label(ah_rest_api_contract::CONTINUATION_NATIVE_SOURCE_LABEL),
        status: session["status"].as_str().unwrap_or_default().to_string(),
        exit_code: label(ah_rest_api_contract::CONTINUATION_EXIT_CODE_LABEL)
            .and_then(|code| code.parse().ok()),
        native_session_id: label(ah_rest_api_contract::CONTINUATION_NATIVE_SESSION_LABEL),
        uploaded_frames: label(ah_rest_api_contract::CONTINUATION_UPLOADED_FRAMES_LABEL)
            .and_then(|frames| frames.parse().ok()),
        error_code: label(ah_rest_api_contract::CONTINUATION_ERROR_CODE_LABEL),
        error_message: label(ah_rest_api_contract::CONTINUATION_ERROR_MESSAGE_LABEL),
    })
}

/// Whether the hub has recorded the outcome of a launched continuation (its
/// exit code, or the refusal's code).
fn has_continuation_outcome(session: &serde_json::Value) -> bool {
    let labels = &session["task"]["labels"];
    labels[ah_rest_api_contract::CONTINUATION_EXIT_CODE_LABEL].is_string()
        || labels[ah_rest_api_contract::CONTINUATION_ERROR_CODE_LABEL].is_string()
}

/// Whether a session status (as the API spells it) is one it ends in.
fn is_terminal_status(status: &str) -> bool {
    matches!(
        status,
        "completed" | "failed" | "cancelled" | "stopped" | "interrupted" | "merged"
    )
}

/// The text result of a remote resume.
pub fn format_remote_result(result: &RemoteResumeResult) -> String {
    let continuation = &result.continuation;
    let resumed = match (&result.source_session_id, &result.native_session) {
        (_, Some(native)) => format!("native session {native} in place"),
        (Some(source), None) => format!("session {source}"),
        (None, None) => "a session".to_string(),
    };
    let mut out = format!(
        "Resumed {resumed} on executor {} ({})\n",
        result.executor,
        result.agent.as_str()
    );
    out.push_str(&format!(
        "  Continuation: session {}{}, {}\n",
        continuation.session_id,
        continuation
            .continues_from
            .as_deref()
            .map(|source| format!(" (continues {source})"))
            .unwrap_or_default(),
        continuation.status
    ));
    if let Some(native) = &continuation.native_session_id {
        out.push_str(&format!("  Session ID:   {native}\n"));
    }
    if let Some(frames) = continuation.uploaded_frames {
        out.push_str(&format!("  Recorded:     {frames} frames uploaded\n"));
    }
    if let Some(code) = continuation.exit_code {
        out.push_str(&format!("  Exit code:    {code}\n"));
    }
    if let Some(code) = &continuation.error_code {
        out.push_str(&format!(
            "  Refused:      {code}: {}\n",
            continuation.error_message.as_deref().unwrap_or("")
        ));
    }
    out
}

/// Step 4: register the continuation and upload its recording.
async fn register_and_upload(
    target: &RestTarget,
    source_session_id: &str,
    resumed: &AhrResumeResult,
    run: &RecordedRun,
) -> Result<RegisteredContinuation> {
    let request = SessionContinuationRequest {
        agent: resumed.agent.as_str().to_string(),
        agent_version: resumed.target_version.as_ref().map(|version| version.version.clone()),
        cwd: resumed.cwd.as_ref().map(|cwd| cwd.to_string_lossy().into_owned()),
        native_session_id: Some(resumed.native_session_id.clone()),
        origin_host: Some(crate::session_import::local_host_name()),
        started_at: Some(run.started_at),
        ended_at: Some(run.ended_at),
        outcome: if run.success {
            SessionContinuationOutcome::Completed
        } else {
            SessionContinuationOutcome::Failed
        },
    };
    let response: SessionContinuationResponse = target
        .post_json(
            &format!(
                "/api/v1/sessions/{}/continuations",
                crate::rest_cli::encode_path_segment_path(source_session_id)
            ),
            &request,
        )
        .await
        .context("registering the continuation")?;
    let uploaded_frames = upload_recording(target, &response.session_id, &run.recording)
        .await
        .with_context(|| {
            format!(
                "uploading the recording of the continuation {}",
                response.session_id
            )
        })?;
    Ok(RegisteredContinuation {
        session_id: response.session_id,
        continues_from: response.continues_from,
        uploaded_frames,
    })
}

/// Upload every record of `recording` as the frames `1..=N` of `session_id`
/// and finalize at `N`. Returns `N`.
pub async fn upload_recording(
    target: &RestTarget,
    session_id: &str,
    recording: &Path,
) -> Result<u64> {
    let records = read_ahr_records(recording)?;
    let route = |leaf: &str| {
        format!(
            "/api/v1/sessions/{}/recording/{leaf}",
            crate::rest_cli::encode_path_segment_path(session_id)
        )
    };
    let mut seq: u64 = 0;
    for batch in records.chunks(UPLOAD_BATCH_FRAMES) {
        let body = encode_frames(batch, seq + 1)?;
        seq += batch.len() as u64;
        let response: RecordingAppendResponse = target
            .post_bytes_json(
                &route("append"),
                body,
                AHR_FRAMES_CONTENT_TYPE,
                &[
                    (HEADER_LAST_EVENT_SEQ, seq.to_string()),
                    (HEADER_FRAME_COUNT, batch.len().to_string()),
                ],
            )
            .await?;
        if response.acknowledged_seq < seq {
            bail!(
                "the server acknowledged frame {} of {seq}",
                response.acknowledged_seq
            );
        }
    }
    let _: RecordingFinalizeResponse = target
        .post_json(
            &route("finalize"),
            &RecordingFinalizeRequest {
                final_event_seq: seq,
            },
        )
        .await?;
    Ok(seq)
}

/// `u32 little-endian length || record bytes` for each record, the body of
/// `recording/append` (`specs/REST-Service/API.md`, "Session Recording
/// Upstream"), the first record being frame `first_seq`.
///
/// The server numbers a batch's frames from `X-AH-Last-Event-Seq` and
/// requires an agent event's `event_idx` to be its frame's number, as the
/// daemon's uploader numbers the frames it aggregates. A local recording made
/// without a daemon (`ah agent record --out-file`) numbers its agent events
/// otherwise (from 0, or not at all), so each is renumbered to its frame;
/// every other record goes as it is.
fn encode_frames(records: &[Record], first_seq: u64) -> Result<Vec<u8>> {
    let mut body = Vec::new();
    for (index, record) in records.iter().enumerate() {
        let mut record = record.clone();
        if let Record::AgentEvent(event) = &mut record {
            event.event_idx = u32::try_from(first_seq + index as u64)
                .context("a recording of more than 4 billion frames")?;
        }
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).context("encoding an AHR record")?;
        let len = u32::try_from(bytes.len()).context("an AHR record over 4 GiB")?;
        body.extend_from_slice(&len.to_le_bytes());
        body.extend_from_slice(&bytes);
    }
    Ok(body)
}

fn report(result: &ArchivedResumeResult, json: bool) -> Result<()> {
    if json {
        print_json(result)
    } else {
        write_stdout(format_result(result))
    }
}

/// A run whose agent failed is an error after the result is printed: the
/// continuation exists, but the command did not succeed.
fn fail_on_agent_failure(result: &ArchivedResumeResult) -> Result<()> {
    match &result.run {
        Some(run) if !run.success => {
            let recorded = match &result.continuation {
                Some(continuation) => format!("session {}", continuation.session_id),
                None => run.recording.display().to_string(),
            };
            bail!(
                "the resumed agent failed (`ah agent record` exit code {}); its continuation was \
                 recorded as {recorded}",
                run.exit_code.map_or_else(|| "none".to_string(), |code| code.to_string())
            )
        }
        _ => Ok(()),
    }
}

/// The text result.
pub fn format_result(result: &ArchivedResumeResult) -> String {
    let resumed = &result.resumed;
    let mut out = String::new();
    if let Some(source) = &result.source_session_id {
        out.push_str(&format!(
            "Resumed session {source} on executor {}\n",
            result.executor
        ));
    }
    out.push_str(&format!(
        "{} -> {} ({}, {})\n",
        resumed.input.display(),
        resumed.path.display(),
        resumed.agent.as_str(),
        match resumed.mode {
            AhrImportMode::Native => "native session, installed",
            AhrImportMode::StructuredContext => "structured context, not installed",
            AhrImportMode::Replay => "replay",
        }
    ));
    out.push_str(&format!("  Session ID:  {}\n", resumed.native_session_id));
    if let Some(cwd) = &resumed.cwd {
        out.push_str(&format!("  CWD:         {}\n", cwd.display()));
    }
    let coverage = &resumed.coverage;
    out.push_str(&format!(
        "  Coverage:    {} agent events up to sequence {}, {} timeline events, {} tool results \
         paired, {} unpaired; {}\n",
        coverage.agent_events,
        coverage
            .covered_event_seq
            .map_or_else(|| "-".to_string(), |seq| seq.to_string()),
        coverage.timeline_events,
        coverage.paired_tool_results,
        coverage.unpaired_tool_results,
        if resumed.lossless {
            "lossless".to_string()
        } else {
            let mut left_out: Vec<String> = coverage
                .not_imported
                .iter()
                .map(|(kind, count)| format!("{kind} x{count}"))
                .collect();
            if coverage.raw_native_records > 0 {
                left_out.push(format!(
                    "raw native records x{}",
                    coverage.raw_native_records
                ));
            }
            left_out.extend(
                coverage
                    .writer_losses
                    .iter()
                    .map(|(content, count)| format!("{content} x{count} (omitted by the writer)")),
            );
            format!("not imported: {}", left_out.join(", "))
        }
    ));
    match resumed.capability.tool_names {
        ToolNameMapping::Identity => out.push_str(
            "  Tool names:  tool calls keep the source agent's tool names; they are not mapped to \
             the target agent's tools\n",
        ),
        ToolNameMapping::TargetTools => {
            let renamed: Vec<String> = coverage
                .renamed_tools
                .iter()
                .map(|(source, target)| format!("{source} -> {target}"))
                .collect();
            out.push_str(&format!(
                "  Tool names:  known tools are renamed to the target agent's: {}\n",
                if renamed.is_empty() {
                    "none in this session".to_string()
                } else {
                    renamed.join(", ")
                }
            ));
        }
    }
    out.push_str(&format!(
        "  Capability:  {} (tested versions {})\n",
        resumed.capability.registry_revision, resumed.capability.tested_versions
    ));
    out.push_str(&format!("  Artifact:    {}\n", resumed.artifact_digest));
    if let Some(version) = &resumed.target_version {
        out.push_str(&format!("  Version:     {version}\n"));
    }
    if let Some(command) = &resumed.resume_command {
        out.push_str(&format!("  Resume:      {command}\n"));
    }
    if let Some(run) = &result.run {
        out.push_str(&format!(
            "  Recorded:    {} ({})\n",
            run.recording.display(),
            if run.success {
                "agent succeeded"
            } else {
                "agent failed"
            }
        ));
    }
    if let Some(continuation) = &result.continuation {
        out.push_str(&format!(
            "  Continuation: session {} (continues {}), {} frames uploaded\n",
            continuation.session_id, continuation.continues_from, continuation.uploaded_frames
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A continuation whose status turned terminal from its own recording is
    /// followed until the hub records the outcome (exit code or refusal).
    #[test]
    #[serial_test::parallel(env)]
    fn a_terminal_continuation_is_read_until_its_outcome_is_recorded() {
        let ended = serde_json::json!({"status": "completed", "task": {"labels": {}}});
        assert!(!has_continuation_outcome(&ended));
        for label in [
            ah_rest_api_contract::CONTINUATION_EXIT_CODE_LABEL,
            ah_rest_api_contract::CONTINUATION_ERROR_CODE_LABEL,
        ] {
            let recorded =
                serde_json::json!({"status": "completed", "task": {"labels": {label: "0"}}});
            assert!(has_continuation_outcome(&recorded), "{label}");
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn local_is_this_machine_and_any_other_id_an_enrolled_executor() {
        assert_eq!(
            ExecutorTarget::from_flag(None).unwrap(),
            ExecutorTarget::Local
        );
        assert_eq!(
            ExecutorTarget::from_flag(Some("local")).unwrap(),
            ExecutorTarget::Local
        );
        assert_eq!(
            ExecutorTarget::from_flag(Some("gpu-server-002")).unwrap(),
            ExecutorTarget::Enrolled("gpu-server-002".to_string())
        );
        assert!(ExecutorTarget::from_flag(Some(" ")).is_err());
    }

    fn remote_request() -> ArchivedResumeRequest {
        ArchivedResumeRequest {
            session_id: "s".to_string(),
            agent: SessionFileAgent::ClaudeCode,
            executor: Some("e1".to_string()),
            identity: IdentityOverrides::default(),
            target_version: None,
            launch: LaunchOptions {
                prompt: Some("go".to_string()),
                non_interactive: true,
                agent_args: Vec::new(),
            },
            no_launch: false,
        }
    }

    /// A resume on another executor is one non-interactive turn, and every
    /// flag it cannot honour is refused naming the flag and the executor.
    #[test]
    #[serial_test::parallel(env)]
    fn a_remote_resume_refuses_what_an_executor_cannot_honour() {
        assert!(check_remote_options(&remote_request(), "e1").is_ok());
        let interactive = ArchivedResumeRequest {
            launch: LaunchOptions {
                non_interactive: false,
                ..remote_request().launch
            },
            ..remote_request()
        };
        let no_prompt = ArchivedResumeRequest {
            launch: LaunchOptions {
                prompt: None,
                ..remote_request().launch
            },
            ..remote_request()
        };
        for request in [interactive, no_prompt] {
            let error = check_remote_options(&request, "e1").unwrap_err().to_string();
            assert!(error.contains("--non-interactive"), "{error}");
            assert!(error.contains("--executor e1"), "{error}");
        }
        for (request, flag) in [
            (
                ArchivedResumeRequest {
                    no_launch: true,
                    ..remote_request()
                },
                "--no-launch",
            ),
            (
                ArchivedResumeRequest {
                    target_version: Some("1".to_string()),
                    ..remote_request()
                },
                "--target-version",
            ),
            (
                ArchivedResumeRequest {
                    launch: LaunchOptions {
                        agent_args: vec!["--x".to_string()],
                        ..remote_request().launch
                    },
                    ..remote_request()
                },
                "-- <agent args>",
            ),
            (
                ArchivedResumeRequest {
                    identity: IdentityOverrides {
                        allow_missing_cwd: true,
                        ..IdentityOverrides::default()
                    },
                    ..remote_request()
                },
                "--allow-missing-cwd",
            ),
        ] {
            let error = check_remote_options(&request, "e1").unwrap_err().to_string();
            assert!(
                error.contains(flag) && error.contains("--executor e1"),
                "{error}"
            );
        }
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agents_without_a_capability_are_refused_with_the_alternatives() {
        let error = capability_of(SessionFileAgent::AntiGravity).unwrap_err().to_string();
        assert!(
            error.contains("antigravity cannot resume an AHR"),
            "{error}"
        );
        assert!(error.contains("claude-code, codex or grok"), "{error}");
        let error = capability_of(SessionFileAgent::Cursor).unwrap_err().to_string();
        assert!(error.contains("no writer"), "{error}");
        assert_eq!(
            capability_of(SessionFileAgent::Codex).unwrap().mode,
            AhrImportMode::Native
        );
        assert_eq!(
            capability_of(SessionFileAgent::Goose).unwrap().mode,
            AhrImportMode::StructuredContext
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn non_interactive_launch_needs_a_prompt() {
        let launch = LaunchOptions {
            non_interactive: true,
            ..LaunchOptions::default()
        };
        assert!(check_launch_options(&launch, true).is_err());
        assert!(check_launch_options(&launch, false).is_ok());
    }

    /// The frames are what `recording/append` parses: a little-endian length
    /// and the record's own encoding, back to back, an agent event numbered
    /// by its frame.
    #[test]
    #[serial_test::parallel(env)]
    fn frames_are_length_prefixed_records() {
        let record = Record::AgentEvent(ah_recorder::format::RecAgentEvent::new(
            7,
            1,
            0,
            b"{}".to_vec(),
        ));
        let data = Record::Data(ah_recorder::format::RecData::new(5, 0, b"x".to_vec()));
        let body = encode_frames(&[record.clone(), data.clone(), record.clone()], 4).unwrap();
        let mut expected = Vec::new();
        for (seq, record) in [(4, &record), (5, &data), (6, &record)] {
            let mut record = record.clone();
            if let Record::AgentEvent(event) = &mut record {
                event.event_idx = seq;
            }
            let mut one = Vec::new();
            record.write_to(&mut one).unwrap();
            expected.extend_from_slice(&(one.len() as u32).to_le_bytes());
            expected.extend_from_slice(&one);
        }
        assert_eq!(body, expected, "agent events carry their frame number");
    }
}
