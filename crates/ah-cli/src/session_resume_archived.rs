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
//!    * `native` (Claude Code, Codex): installed in the agent's own store
//!      (`$CLAUDE_CONFIG_DIR/projects/<slug>/<id>.jsonl`,
//!      `$CODEX_HOME/sessions/…/rollout-…-<thread>.jsonl`) under a fresh ID,
//!      never replacing a session already there;
//!    * `structured_context` (goose, opencode, Gemini CLI, Qwen Code, Grok
//!      Build): the agent's session file written where `--output` says,
//!      nothing installed and nothing launched.
//! 3. **Launch** (native only, unless `--no-launch`): the agent's own resume
//!    (`claude --resume <id>`, `codex resume <thread>`; `claude -p` and
//!    `codex exec resume` with `--non-interactive`) in the session's working
//!    directory, wrapped in `ah agent record`, so the continuation is
//!    recorded.
//! 4. **Register** (`ah session resume` only): the continuation becomes a new
//!    session on the server whose `continues_from` is the resumed one
//!    (`POST /api/v1/sessions/{id}/continuations`), and its recording is
//!    uploaded through the standard `recording/append` and
//!    `recording/finalize` routes.
//!
//! The executor is this machine. `--executor` names it (`local`); another
//! executor is refused for now, because asking an enrolled executor to do
//! this over the enrollment control channel needs a server-to-executor
//! request that is not built yet (Fleet-Session-Archive.md §5, "Executor
//! targeting").
//!
//! The continuation's recording holds the terminal output and the session
//! metadata of `ah agent record`, but not yet its new turns as conversation
//! events: the recorder does not follow a native transcript that existed
//! before the agent started, and a resumed one always does (§5, "The
//! continuation's recording").

use std::path::{Path, PathBuf};
use std::process::Stdio;

use ah_agents::ahr_import::{
    AhrImportCapability, ahr_import_capability, ahr_import_unsupported_reason,
};
use ah_agents::claude_code::session_store::{ClaudeSessionStore, claude_resume_command};
use ah_agents::codex_session::session_store::{
    CODEX_HOME_ENV, CodexSessionStore, codex_resume_command,
};
use ah_agents::session_identity::{IdentityOverrides, ResolvedIdentity};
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
    /// session. claude-code and codex get a native session in their own
    /// store; goose, opencode, gemini, qwen and grok get their session file
    /// written to --output (structured context), without launching.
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
        let launches = capability.mode == AhrImportMode::Native && !self.no_launch;
        if capability.mode != AhrImportMode::Native {
            refuse_launch_flags(self.agent, &self)?;
        } else if self.output.is_some() {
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
            Some(run_under_record(&resumed, &recording, json).await?)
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

/// The flags that only mean something when the agent is launched.
fn refuse_launch_flags(agent: SessionFileAgent, args: &ResumeAhrArgs) -> Result<()> {
    let given = [
        ("--prompt", args.prompt.is_some()),
        ("--non-interactive", args.non_interactive),
        ("--record-to", args.record_to.is_some()),
        ("-- <agent args>", !args.agent_args.is_empty()),
    ];
    if let Some((flag, _)) = given.iter().find(|(_, given)| *given) {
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
            "{} cannot resume an AHR recording: {}. Resume it in claude-code or codex \
             (a native session), or in goose, opencode, gemini, qwen or grok (structured \
             context)",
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
    let capability = capability_of(agent)?;
    let events = read_ahr_events(ahr)?;
    let (mut timeline, source_identity, coverage) =
        ahr_events_to_timeline_with_coverage(ahr, agent.to_agent_type(), &events)?;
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
        overrides.session_id = Some(uuid::Uuid::new_v4().to_string());
    }
    let identity = resolve_target_identity(&source_identity, &overrides, agent)?;
    let target_version = resolve_target_version(agent, target_version).await?;
    let writer = writer_for_agent(agent, target_version.as_ref())?;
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
            let mut argv = vec![program("claude")];
            if launch.non_interactive {
                argv.push("-p".to_string());
            }
            argv.extend(["--resume".to_string(), identity.session_id.clone()]);
            argv.extend(launch.agent_args.iter().cloned());
            argv.extend(launch.prompt.iter().cloned());
            let command =
                claude_resume_command(cwd, &identity.session_id, launch.prompt.as_deref());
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
            let mut argv = vec![program("codex")];
            if launch.non_interactive {
                argv.push("exec".to_string());
            }
            argv.push("resume".to_string());
            argv.extend(launch.agent_args.iter().cloned());
            argv.push(thread.clone());
            argv.extend(launch.prompt.iter().cloned());
            let command = codex_resume_command(cwd, &thread, launch.prompt.as_deref());
            (path, thread, Some(command), Some(argv))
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
        target_version,
        identity,
        agent_argv,
    })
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

/// Run the resumed agent under `ah agent record` (step 3): this executable's
/// `agent record --headless`, which records the agent's terminal into
/// `recording`, in the session's working directory. The agent's own store
/// variable (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`) is named to the recorder too
/// (`--env`), so its session-file watcher looks where the agent writes.
///
/// The terminal is the caller's. With `json` the agent's output goes to
/// stderr instead of stdout, which carries the JSON result alone.
pub async fn run_under_record(
    resumed: &AhrResumeResult,
    recording: &Path,
    json: bool,
) -> Result<RecordedRun> {
    let argv = resumed.agent_argv.as_ref().context("only a native session is launched")?;
    let cwd = required_cwd(&resumed.identity)?;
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
    command.arg(match resumed.agent {
        SessionFileAgent::Codex => "codex",
        _ => "claude",
    });
    command.arg("--session-id").arg(uuid::Uuid::new_v4().to_string());
    command.arg("--out-file").arg(recording);
    let store_env = match resumed.agent {
        SessionFileAgent::Codex => CODEX_HOME_ENV,
        _ => ah_agents::claude_code::session_store::CLAUDE_CONFIG_DIR_ENV,
    };
    if let Some(value) = std::env::var_os(store_env).filter(|value| !value.is_empty()) {
        command.arg("--env").arg(format!("{store_env}={}", value.to_string_lossy()));
    }
    command.arg("--").args(argv).current_dir(cwd).stdin(Stdio::inherit());
    if json {
        command.stdout(Stdio::from(std::io::stderr()));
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

/// Resume the server session `request.session_id` on this executor (the
/// four steps of the module documentation).
pub async fn resume_archived_session(
    target: &RestTarget,
    request: ArchivedResumeRequest,
    json: bool,
) -> Result<()> {
    let executor = check_executor(request.executor.as_deref())?;
    if capability_of(request.agent)?.mode != AhrImportMode::Native {
        bail!(
            "`ah session resume --agent` resumes in {}; {} takes the session through \
             structured_context, so use `ah session resume-ahr --agent {}` on the downloaded \
             recording",
            ARCHIVED_RESUME_AGENTS.join(" or "),
            request.agent.as_str(),
            request.agent.as_str()
        );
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
            executor,
            resumed,
            run: None,
            continuation: None,
        };
        return report(&result, json);
    }
    let recording = workdir.path().join("continuation.ahr");
    let run = run_under_record(&resumed, &recording, json).await?;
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
        executor,
        resumed,
        run: Some(run),
        continuation: Some(continuation),
    };
    report(&result, json)?;
    fail_on_agent_failure(&result)
}

/// `--executor`: this machine, or a refusal that says why another is not
/// reachable from here.
fn check_executor(executor: Option<&str>) -> Result<String> {
    match executor {
        None | Some(LOCAL_EXECUTOR) => Ok(LOCAL_EXECUTOR.to_string()),
        Some(other) => bail!(
            "--executor {other}: an archived session resumes on the executor that runs this \
             command (--executor {LOCAL_EXECUTOR}). Asking another executor to resume it over \
             the enrollment control channel is not implemented yet; run `ah session resume \
             <id> --agent <agent>` on {other}"
        ),
    }
}

/// Download the session's `events.ahr` into `path`.
async fn download_recording(target: &RestTarget, session_id: &str, path: &Path) -> Result<()> {
    let server = target.base_url().as_str().trim_end_matches('/').to_string();
    let route = format!(
        "/api/v1/sessions/{}/recording?format={SESSION_RECORDING_FORMAT_AHR}",
        crate::rest_cli::encode_path_segment_path(session_id)
    );
    let document = target.get_raw_with_status(&route).await.map_err(|error| {
        anyhow!("cannot reach the server {server} to download session {session_id}: {error:#}")
    })?;
    let body = String::from_utf8_lossy(&document.bytes);
    match document.status.as_u16() {
        200 => {}
        404 if body.contains("has no recording") => {
            bail!(
                "session {session_id} has no recording on {server}, so there is nothing to resume"
            )
        }
        404 => bail!("session {session_id} was not found on {server}"),
        status => bail!(
            "downloading the recording of session {session_id} from {server} failed with HTTP \
             {status}: {body}"
        ),
    }
    if document.content_type.as_deref() != Some(SESSION_RECORDING_AHR_CONTENT_TYPE) {
        bail!(
            "{server} answered the recording download of session {session_id} with {}, not an \
             AHR file ({SESSION_RECORDING_AHR_CONTENT_TYPE}); the server predates `?format=ahr`",
            document.content_type.as_deref().unwrap_or("no content type")
        );
    }
    std::fs::write(path, &document.bytes)
        .with_context(|| format!("writing the downloaded recording to {}", path.display()))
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
            format!("not imported: {}", left_out.join(", "))
        }
    ));
    out.push_str(
        "  Tool names:  tool calls keep the source agent's tool names; they are not mapped to \
         the target agent's tools\n",
    );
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

    #[test]
    #[serial_test::parallel(env)]
    fn only_this_executor_is_accepted() {
        assert_eq!(check_executor(None).unwrap(), LOCAL_EXECUTOR);
        assert_eq!(check_executor(Some("local")).unwrap(), LOCAL_EXECUTOR);
        let error = check_executor(Some("gpu-server-002")).unwrap_err().to_string();
        assert!(error.contains("--executor gpu-server-002"), "{error}");
        assert!(error.contains("not implemented yet"), "{error}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn agents_without_a_capability_are_refused_with_the_alternatives() {
        let error = capability_of(SessionFileAgent::AntiGravity).unwrap_err().to_string();
        assert!(
            error.contains("antigravity cannot resume an AHR"),
            "{error}"
        );
        assert!(error.contains("claude-code or codex"), "{error}");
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
