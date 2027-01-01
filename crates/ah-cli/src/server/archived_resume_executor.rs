// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor half of resuming an archived session on an enrolled executor
//! (`specs/Fleet-Session-Archive.md` §5, "Executor targeting"; milestone FSA7).
//!
//! `ah session resume <id> --agent <a> --executor <e>` asks the hub, which
//! places a new session (the continuation, `continues_from = <id>`) on
//! executor `e` and sends it a
//! [`ah_executor_control_proto::PullRpcRequest::ResumeAgent`] over the
//! enrollment control channel. This module answers it, on `e`, with the very
//! steps `ah session resume-ahr` runs locally
//! ([`crate::session_resume_archived`]; nothing here re-implements them):
//!
//! 1. ask the hub, over this executor's SVID-authenticated fleet connection,
//!    for the recording-upload credential of the continuation
//!    ([`crate::server::recording_credentials`]); the hub issues one only for
//!    a session it placed here;
//! 2. download the source's `events.ahr` with it. The hub admits that
//!    credential for exactly one download, the recording of the session the
//!    continuation continues, so a request naming any other session is
//!    refused there ([`RESUME_SOURCE_REFUSED_CODE`]) before anything is
//!    installed;
//! 3. check the working directory (the request's, else the recording's)
//!    against the roots this executor serves, and decide the session's OS
//!    account, exactly as an `ExecuteAgent` is checked;
//! 4. write the native session into the agent's own store
//!    ([`write_resumable_session`]) and run one non-interactive turn of the
//!    agent's resume under `ah agent record` ([`run_under_record_with_env`],
//!    with the credentials the hub sent, FM23 step 5), which
//!    follows the installed transcript so the new turns become conversation
//!    events;
//! 5. upload the recording to the continuation ([`upload_recording`]).
//!
//! A continuation of a session that ran with an assembled prompt
//! (Enabled-Practices EP2) carries that session's snapshot in the request's
//! `prompt_snapshot`. The resumed transcript already holds the source's first
//! user turn, and with it whatever rode that turn (the task fragments, and the
//! system text of an agent with no system-prompt channel); the system text of
//! an agent that took it on its own channel is not in the transcript, so
//! step 4 applies it again on that channel ([`resume_launch`]), as a local
//! continuation (`ah agent start --resume-session-file`) does.
//!
//! The dispatcher journals the request before this runs (it is a launch), so
//! a redelivered request answers the first run's result and never runs the
//! agent twice.
//!
//! A request whose source is a native session in this executor's own store
//! (`ResumeSource::Native`, FSA7b) is answered by
//! [`crate::server::native_resume_executor`], with the helpers here: the
//! agent and its binary, the credential, the working-directory checks and the
//! upload are the same.
//!
//! Not built: an executor whose agent sessions run as another account than
//! its daemon's refuses ([`RESUME_UNSUPPORTED_CODE`]): writing the native
//! session into that account's store and reading back the recording it makes
//! needs the privilege-aware writers `ExecuteAgent` uses, which this path does
//! not have yet.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_agents::session_identity::IdentityOverrides;
use ah_executor_control_proto::{
    PullRpcError, RESUME_AGENT_UNAVAILABLE_CODE, RESUME_SOURCE_REFUSED_CODE,
    RESUME_SOURCE_UNUSABLE_CODE, RESUME_UNSUPPORTED_CODE, ResumeAgentPayload, ResumeAgentRequest,
    ResumeSource,
};
use tracing::{info, warn};

use crate::rest_cli::RestTarget;
use crate::server::recording_credentials::RecordingCredentialSource;
use crate::session_file_cmd::SessionFileAgent;
use crate::session_resume_archived::{
    ARCHIVED_RESUME_AGENTS, ArchivedResumeResult, DownloadFailure, LaunchOptions, RecordOutput,
    download_recording_classified, resume_cwd, run_under_record_with_env, upload_recording,
    write_resumable_session,
};

/// The most of the agent's output a [`ResumeAgentPayload`] carries.
const OUTPUT_TAIL_BYTES: usize = 8 * 1024;

/// What this executor brings to a resume: who it is, where its hub is, and
/// how it checks what a request names.
pub struct ExecutorResumeContext<'a> {
    /// This executor's id, for messages.
    pub executor: &'a str,
    /// The hub's REST base URL (the enrollment's `server_url`).
    pub server_url: Option<&'a str>,
    /// The enrollment's recording-upload credentials.
    pub credentials: Option<&'a dyn RecordingCredentialSource>,
    /// Refuses a working directory this executor does not serve
    /// (`ExecutorWorkspaceState::check_agent_cwd`).
    pub check_cwd: &'a (dyn Fn(&str) -> Result<(), PullRpcError> + Send + Sync),
    /// Whether the agent session would run as this daemon's own account
    /// (`Ok(true)`), as another one (`Ok(false)`), or as none (a refusal).
    pub runs_as_daemon: &'a (dyn Fn(&Path) -> Result<bool, PullRpcError> + Send + Sync),
}

pub(crate) fn refusal(code: &str, message: String) -> PullRpcError {
    PullRpcError {
        code: code.to_string(),
        message,
    }
}

/// Answer a [`ah_executor_control_proto::PullRpcRequest::ResumeAgent`] on this
/// executor: an archived recording ([`ResumeSource::Archived`], the steps of
/// the module documentation), or a native session in this executor's store,
/// in place ([`ResumeSource::Native`],
/// [`crate::server::native_resume_executor`]).
pub async fn resume_agent_here(
    context: &ExecutorResumeContext<'_>,
    request: ResumeAgentRequest,
) -> Result<ResumeAgentPayload, PullRpcError> {
    let continuation = request.session_id.as_str();
    if !ah_rest_server::ahr_events::is_safe_session_id_component(continuation) {
        return Err(PullRpcError::bad_request(format!(
            "resume_agent: the continuation id '{continuation}' is not a safe session id"
        )));
    }
    if request.prompt.trim().is_empty() {
        return Err(PullRpcError::bad_request(
            "resume_agent: the resumed agent's turn (prompt) is empty".to_string(),
        ));
    }
    match &request.source {
        ResumeSource::Archived { session_id } => {
            let source = session_id.clone();
            resume_archived_here(context, &request, &source).await
        }
        ResumeSource::Native { native_session_id } => {
            let native_session_id = native_session_id.clone();
            crate::server::native_resume_executor::resume_native_here(
                context,
                &request,
                &native_session_id,
            )
            .await
        }
    }
}

/// The archived resume: download the source's AHR, install a native session
/// from it and resume that (the steps of the module documentation).
async fn resume_archived_here(
    context: &ExecutorResumeContext<'_>,
    request: &ResumeAgentRequest,
    source: &str,
) -> Result<ResumeAgentPayload, PullRpcError> {
    let executor = context.executor;
    let continuation = request.session_id.as_str();
    if !ah_rest_server::ahr_events::is_safe_session_id_component(source) {
        return Err(PullRpcError::bad_request(format!(
            "resume_agent: the source id '{source}' is not a safe session id"
        )));
    }
    let agent = resumable_agent(&request.agent, executor)?;
    // An assembled prompt this executor cannot deliver refuses the run before
    // anything is downloaded, installed or launched.
    let launch = resume_launch(request, agent)?;
    require_agent_binary(agent, executor, &format!("session {source}"))?;
    let target = hub_target(context, continuation, &format!("session {source}")).await?;

    let workdir = resume_workdir()?;
    let ahr = workdir.path().join(format!("session-{source}.ahr"));
    match download_recording_classified(&target, source, &ahr).await {
        Ok(()) => {}
        Err(DownloadFailure::Refused(error)) => {
            return Err(refusal(
                RESUME_SOURCE_REFUSED_CODE,
                format!(
                    "the hub refused executor {executor} the recording of session {source} for \
                     the continuation {continuation}: {error:#}"
                ),
            ));
        }
        Err(DownloadFailure::Failed(error)) => {
            return Err(refusal(RESUME_SOURCE_UNUSABLE_CODE, format!("{error:#}")));
        }
    }

    let overrides = IdentityOverrides {
        session_id: None,
        cwd: request.cwd.as_ref().map(PathBuf::from),
        allow_missing_cwd: false,
    };
    let cwd = resume_cwd(&ahr, agent, &overrides)
        .map_err(|error| refusal(RESUME_SOURCE_UNUSABLE_CODE, format!("{error:#}")))?
        .ok_or_else(|| {
            refusal(
                RESUME_SOURCE_UNUSABLE_CODE,
                format!(
                    "session {source} names no working directory to resume it in on executor \
                     {executor}; name one with --cwd"
                ),
            )
        })?;
    check_resume_cwd(
        context,
        &cwd,
        &format!("session {source}"),
        "name another with --cwd",
    )?;

    let overrides = IdentityOverrides {
        cwd: Some(cwd),
        ..overrides
    };
    let resumed = write_resumable_session(&ahr, agent, &overrides, None, None, &launch)
        .await
        .map_err(|error| refusal(RESUME_SOURCE_UNUSABLE_CODE, format!("{error:#}")))?;
    info!(
        component = "archived-resume",
        continuation,
        source = %source,
        agent = agent.as_str(),
        native_session_id = %resumed.native_session_id,
        "installed the archived session; running its resume under ah agent record"
    );
    let recording = workdir.path().join("continuation.ahr");
    let output_log = workdir.path().join("agent-output.log");
    // A resumed Manager session's credentials (FM23 step 5): the hub's
    // `AH_JWT` and `AH_API_BASE_URL`, redeemed before this ran.
    let run = run_under_record_with_env(
        &resumed,
        &recording,
        RecordOutput::File(output_log.clone()),
        &resume_credential_env(request),
    )
    .await
    .map_err(|error| PullRpcError::internal(format!("{error:#}")))?;
    let uploaded_frames =
        upload_continuation(&target, continuation, executor, workdir, &recording).await?;
    let native_session_id = resumed.native_session_id.clone();
    let exit_code = run.exit_code.unwrap_or(-1);
    let result = ArchivedResumeResult {
        source_session_id: Some(source.to_string()),
        executor: executor.to_string(),
        resumed,
        run: Some(run),
        continuation: None,
    };
    Ok(ResumeAgentPayload {
        exit_code,
        native_session_id,
        uploaded_frames,
        result_json: serde_json::to_string(&result).ok(),
        output_tail: output_tail(&output_log),
    })
}

/// How the resumed agent runs one non-interactive turn of `request`, with the
/// continuation's assembled prompt (`request.prompt_snapshot`) applied again
/// (`specs/Enabled-Practices.md` § "Prompt assembly": a resumed session reuses
/// its snapshot):
///
/// * the system text goes on the agent's own system-prompt channel when it
///   has one (Claude Code's `--append-system-prompt` or `--system-prompt`, as
///   the snapshot records): that channel is not part of the transcript, so a
///   resume without it would run without the instructions;
/// * when the snapshot recorded the `assembly` delivery, the system text rode
///   the source's first user turn, which the installed transcript carries:
///   nothing is added;
/// * when the snapshot recorded a channel this agent lacks (a session resumed
///   in another agent than it ran in), the text never reached this
///   transcript, so it goes in front of the resumed turn.
///
/// The task fragments rode the source's first user turn and are not repeated.
///
/// # Errors
///
/// `prompt_snapshot_refused` when the snapshot does not verify (malformed, an
/// unknown format or delivery, a system text that does not match its hash):
/// nothing is installed or run.
pub(crate) fn resume_launch(
    request: &ResumeAgentRequest,
    agent: SessionFileAgent,
) -> Result<LaunchOptions, PullRpcError> {
    let mut launch = LaunchOptions {
        prompt: Some(request.prompt.clone()),
        non_interactive: true,
        agent_args: Vec::new(),
    };
    let Some(snapshot) = request.prompt_snapshot.as_deref() else {
        return Ok(launch);
    };
    let refused = |detail: String| {
        PullRpcError::prompt_snapshot_refused(format!(
            "resume_agent: the continuation's assembled prompt cannot be delivered: {detail}"
        ))
    };
    let snapshot = ah_prompt_assembly::PromptSnapshot::from_json(snapshot)
        .map_err(|error| refused(format!("{error:#}")))?;
    let software = match agent {
        SessionFileAgent::Codex => ah_domain_types::AgentSoftware::Codex,
        _ => ah_domain_types::AgentSoftware::Claude,
    };
    match snapshot
        .system_prompt_for(software)
        .map_err(|error| refused(format!("{error:#}")))?
    {
        Some((text, append)) => {
            let flag = if append {
                "--append-system-prompt"
            } else {
                "--system-prompt"
            };
            launch.agent_args = vec![flag.to_string(), text];
        }
        None => {
            let recorded = snapshot.delivery().map_err(|error| refused(format!("{error:#}")))?;
            if recorded != ah_prompt_assembly::role::RolePromptDelivery::Assembly {
                launch.prompt = Some(format!(
                    "{}\n\n{}",
                    snapshot.system_text.trim_end(),
                    request.prompt
                ));
            }
        }
    }
    Ok(launch)
}

/// Refuse `agent` when its binary is not on this executor's `PATH`; `subject`
/// names what was to be resumed.
pub(crate) fn require_agent_binary(
    agent: SessionFileAgent,
    executor: &str,
    subject: &str,
) -> Result<(), PullRpcError> {
    let binary = agent_binary(agent);
    if which::which(binary).is_err() {
        return Err(refusal(
            RESUME_AGENT_UNAVAILABLE_CODE,
            format!(
                "executor {executor} cannot resume {subject} in {}: `{binary}` is not on its PATH",
                agent.as_str()
            ),
        ));
    }
    Ok(())
}

/// The hub, reached with this executor's recording-upload credential for the
/// continuation, which the hub issues only for a session it placed here.
/// `subject` names what was to be resumed.
pub(crate) async fn hub_target(
    context: &ExecutorResumeContext<'_>,
    continuation: &str,
    subject: &str,
) -> Result<RestTarget, PullRpcError> {
    let executor = context.executor;
    let (Some(server_url), Some(credentials)) = (context.server_url, context.credentials) else {
        return Err(refusal(
            RESUME_UNSUPPORTED_CODE,
            format!(
                "executor {executor} has no hub URL or recording credential in its enrollment, \
                 so it cannot resume {subject} for the hub nor upload the continuation"
            ),
        ));
    };
    let credential = credentials.for_session(continuation);
    let Some(token) = credential.initial().await else {
        return Err(refusal(
            RESUME_SOURCE_REFUSED_CODE,
            format!(
                "the hub issued executor {executor} no credential for the continuation \
                 {continuation}: it is not placed on this executor"
            ),
        ));
    };
    let renewal: Arc<dyn ah_rest_client::CredentialRenewal> = credential;
    RestTarget::with_recording_credential(server_url, token, renewal)
        .map_err(|error| PullRpcError::internal(format!("{error:#}")))
}

/// A private temporary directory for one resume's files (the downloaded AHR,
/// the continuation's recording, the agent's output).
pub(crate) fn resume_workdir() -> Result<tempfile::TempDir, PullRpcError> {
    tempfile::Builder::new()
        .prefix("ah-executor-resume-")
        .tempdir()
        .map_err(|error| PullRpcError::internal(format!("creating a temporary directory: {error}")))
}

/// Check the working directory a resume runs in exactly as an `ExecuteAgent`
/// `cwd` is checked: inside the roots this executor serves (`path_refused`),
/// existing (`resume_source_unusable`, with `remedy`), and run as this daemon's
/// own account (`resume_unsupported` otherwise).
pub(crate) fn check_resume_cwd(
    context: &ExecutorResumeContext<'_>,
    cwd: &Path,
    subject: &str,
    remedy: &str,
) -> Result<(), PullRpcError> {
    let executor = context.executor;
    (context.check_cwd)(&cwd.to_string_lossy())?;
    // The resumed agent is started here directly, bound to no branch.
    if crate::launch_copy::is_in_daemon_branch_view(cwd) {
        return Err(refusal(
            RESUME_SOURCE_UNUSABLE_CODE,
            crate::launch_copy::branch_view_refusal(cwd).to_string(),
        ));
    }
    if !cwd.is_dir() {
        return Err(refusal(
            RESUME_SOURCE_UNUSABLE_CODE,
            format!(
                "the working directory {} of {subject} does not exist on executor {executor}; \
                 {remedy}",
                cwd.display()
            ),
        ));
    }
    if !(context.runs_as_daemon)(cwd)? {
        return Err(refusal(
            RESUME_UNSUPPORTED_CODE,
            format!(
                "executor {executor} runs agent sessions as another account than its daemon's, \
                 and resuming {subject} there is not built yet"
            ),
        ));
    }
    Ok(())
}

/// Upload the continuation's recording; on failure the recording (and the
/// rest of `workdir`) is kept on this executor and its path named.
pub(crate) async fn upload_continuation(
    target: &RestTarget,
    continuation: &str,
    executor: &str,
    workdir: tempfile::TempDir,
    recording: &Path,
) -> Result<u64, PullRpcError> {
    match upload_recording(target, continuation, recording).await {
        Ok(frames) => Ok(frames),
        Err(error) => {
            // The run happened; its recording must outlive this failure.
            let name = recording.file_name().map(PathBuf::from).unwrap_or_default();
            let kept = workdir.keep();
            warn!(
                component = "session-resume",
                continuation,
                kept = %kept.display(),
                "the continuation's recording was not uploaded; it is kept on this executor"
            );
            Err(PullRpcError::internal(format!(
                "uploading the recording of the continuation {continuation} failed (it is kept \
                 at {} on executor {executor}): {error:#}",
                kept.join(name).display()
            )))
        }
    }
}

/// The credential variables a resume gives the resumed agent: the request's
/// `credential_env` (redeemed from its credential reference before the
/// resume runs; a resumed Manager session's `AH_JWT` and `AH_API_BASE_URL`,
/// FM23 step 5), without an entry that names no variable.
pub(crate) fn resume_credential_env(request: &ResumeAgentRequest) -> Vec<(String, String)> {
    request
        .credential_env
        .iter()
        .filter(|entry| !entry.name.trim().is_empty())
        .map(|entry| (entry.name.clone(), entry.value.clone()))
        .collect()
}

/// The capability this executor advertises in its `Hello` because it answers
/// `ResumeAgent` (`sessions.resume`, Executor-Enrollment.md §6.8): the hub
/// places a continuation only on an executor that advertises it, `Available`,
/// with the requested source kind in its `sources`. The enrollment daemon adds
/// it before the manifest merge, so a manifest override can force-disable it.
pub fn session_resume_feature() -> ah_domain_types::executor_features::FeatureDescriptor {
    use ah_domain_types::executor_features::{
        FeatureDescriptor, FeatureHealth, FeatureScope, canonical,
    };
    let mut attributes = std::collections::BTreeMap::new();
    attributes.insert(
        ah_executor_control_proto::SESSION_RESUME_SOURCES_ATTRIBUTE.to_string(),
        serde_json::json!([
            ah_executor_control_proto::RESUME_SOURCE_ARCHIVED,
            ah_executor_control_proto::RESUME_SOURCE_NATIVE,
        ]),
    );
    FeatureDescriptor {
        name: canonical::SESSIONS_RESUME.clone(),
        version: ah_executor_control_proto::SESSION_RESUME_FEATURE_VERSION.to_string(),
        attributes,
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    }
}

/// The agent a request names, if this path resumes in it.
pub(crate) fn resumable_agent(
    agent: &str,
    executor: &str,
) -> Result<SessionFileAgent, PullRpcError> {
    match SessionFileAgent::from_export_format(agent) {
        Ok(agent @ (SessionFileAgent::ClaudeCode | SessionFileAgent::Codex)) => Ok(agent),
        _ => Err(refusal(
            RESUME_AGENT_UNAVAILABLE_CODE,
            format!(
                "executor {executor} resumes sessions in {}, not in '{agent}'",
                ARCHIVED_RESUME_AGENTS.join(" or ")
            ),
        )),
    }
}

/// The command the agent's resume runs.
pub(crate) fn agent_binary(agent: SessionFileAgent) -> &'static str {
    match agent {
        SessionFileAgent::Codex => "codex",
        _ => "claude",
    }
}

/// The last [`OUTPUT_TAIL_BYTES`] of the agent's output, as text.
pub(crate) fn output_tail(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    let start = bytes.len().saturating_sub(OUTPUT_TAIL_BYTES);
    String::from_utf8_lossy(&bytes[start..]).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(agent: &str, prompt: &str, continuation: &str, source: &str) -> ResumeAgentRequest {
        ResumeAgentRequest {
            session_id: continuation.to_string(),
            agent: agent.to_string(),
            source: ResumeSource::Archived {
                session_id: source.to_string(),
            },
            prompt: prompt.to_string(),
            cwd: None,
            prompt_snapshot: None,
            credential_env: Vec::new(),
            credential_reference: None,
        }
    }

    fn context<'a>(
        check_cwd: &'a (dyn Fn(&str) -> Result<(), PullRpcError> + Send + Sync),
        runs_as_daemon: &'a (dyn Fn(&Path) -> Result<bool, PullRpcError> + Send + Sync),
    ) -> ExecutorResumeContext<'a> {
        ExecutorResumeContext {
            executor: "exec-test",
            server_url: None,
            credentials: None,
            check_cwd,
            runs_as_daemon,
        }
    }

    /// What a request names is refused before anything is downloaded,
    /// installed or launched: unsafe ids, an empty turn, an agent this path
    /// does not resume in, and (here, with no enrollment) the missing hub.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn malformed_or_unservable_requests_are_refused_up_front() {
        let check_cwd = |_: &str| Ok(());
        let runs_as_daemon = |_: &Path| Ok(true);
        let context = context(&check_cwd, &runs_as_daemon);
        for (request, code) in [
            (request("claude-code", "go", "../x", "s"), "bad_request"),
            (request("claude-code", "go", "c", "a/b"), "bad_request"),
            (request("claude-code", " ", "c", "s"), "bad_request"),
            (
                request("goose", "go", "c", "s"),
                RESUME_AGENT_UNAVAILABLE_CODE,
            ),
        ] {
            let error = resume_agent_here(&context, request).await.unwrap_err();
            assert_eq!(error.code, code, "{error:?}");
        }
        let error =
            resume_agent_here(&context, request("goose", "go", "c", "s")).await.unwrap_err();
        assert!(error.message.contains("exec-test"), "{error:?}");
    }

    /// Neither an archived nor a native session is resumed in the daemon's
    /// view of an interpose branch, which both check here.
    #[test]
    fn a_resume_in_the_daemons_branch_view_is_refused() {
        let check_cwd = |_: &str| Ok(());
        let runs_as_daemon = |_: &Path| Ok(true);
        let context = context(&check_cwd, &runs_as_daemon);
        let view = Path::new("/rt/branch-view/branches/7c0a");
        let error = check_resume_cwd(&context, view, "session s", "name another")
            .expect_err("the resume is refused");
        assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE, "{error:?}");
        assert!(
            error.message.contains("keeps an interpose branch"),
            "the refusal names the folder's branch: {error:?}"
        );
        let elsewhere = tempfile::tempdir().expect("an ordinary folder");
        assert!(check_resume_cwd(&context, elsewhere.path(), "session s", "").is_ok());
    }

    /// A per-test log file under `target/test-logs/ah-cli`; its path is
    /// printed by the assertions that fail.
    fn create_test_log(test_name: &str) -> PathBuf {
        let dir = PathBuf::from("target/test-logs/ah-cli");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system time after the Unix epoch")
            .as_nanos();
        let path = dir.join(format!(
            "archived-resume-{test_name}-{}-{now}.log",
            std::process::id()
        ));
        std::fs::write(&path, format!("test_name={test_name}\n")).expect("write the test log");
        path
    }

    /// A prompt snapshot as the hub records one (Enabled-Practices EP2): the
    /// system text on `delivery`, and a task fragment. `system_sha256` is
    /// the hash of `hashed`, so a tampered snapshot can be built.
    fn snapshot(delivery: &str, hashed: &str) -> String {
        serde_json::json!({
            "format": ah_prompt_assembly::snapshot::PROMPT_SNAPSHOT_FORMAT,
            "role": "implementation",
            "tier": "lite",
            "delivery": delivery,
            "system_text": SYSTEM_TEXT,
            "system_sha256": ah_prompt_assembly::sha256_hex(hashed),
            "task_text": "EP2-TASK-FRAGMENT",
            "base_reference": "ah-lib://AH-lite-system-prompt.md",
            "role_reference": "ah-lib://roles/implementation/lite-prompt.md",
        })
        .to_string()
    }

    const SYSTEM_TEXT: &str = "# EP2 base\n\nEP2-SYSTEM-TEXT";

    /// The resumed agent's command line for `request` in `agent`, as the
    /// archived resume runs it ([`resume_launch`] then the shared
    /// `resume_argv`).
    fn resumed_argv(
        request: &ResumeAgentRequest,
        agent: SessionFileAgent,
    ) -> Result<Vec<String>, PullRpcError> {
        let launch = resume_launch(request, agent)?;
        // A Claude Code session id is a UUID (the registry's identity format).
        Ok(crate::session_resume_archived::resume_argv(
            agent,
            agent_binary(agent).to_string(),
            "0199a1b2-3c4d-7e5f-8a9b-0c1d2e3f4a5b",
            &launch,
        )
        .expect("a UUID and a plain prompt render"))
    }

    /// Enabled-Practices EP2 (`specs/Enabled-Practices.md` § "Prompt
    /// assembly": a resumed session reuses its snapshot): the continuation of
    /// an archived session resumes with the system text its source ran with.
    ///
    /// * Claude Code, whose system text the source took on its own channel
    ///   (`append`, `replace`), gets it on that channel again — the channel is
    ///   not part of the transcript — and the turn is the caller's, without
    ///   the task fragment, which the transcript's first turn already holds.
    /// * A snapshot recorded with the `assembly` delivery rode the source's
    ///   first turn, which the installed transcript carries: nothing is added.
    /// * A Claude Code snapshot resumed in Codex, which has no channel, puts
    ///   the system text in front of the resumed turn.
    /// * No snapshot leaves the command as it was.
    /// * A snapshot that does not verify is refused (`prompt_snapshot_refused`)
    ///   before anything is downloaded or run; so is one on a native resume,
    ///   whose session the hub never recorded.
    ///
    /// @tag enabled-practices
    /// @tag unit
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn resume_agent_delivers_the_continuations_system_text() {
        let log = create_test_log("resume-delivers-system-text");
        let with = |delivery: &str, agent: &str| ResumeAgentRequest {
            prompt_snapshot: Some(snapshot(delivery, SYSTEM_TEXT)),
            ..request(agent, "go on", "c", "s")
        };
        let mut record = String::new();

        let claude = resumed_argv(&with("append", "claude-code"), SessionFileAgent::ClaudeCode)
            .expect("an append snapshot is delivered");
        record.push_str(&format!("append/claude: {claude:?}\n"));
        let at = claude
            .iter()
            .position(|arg| arg == "--append-system-prompt")
            .unwrap_or_else(|| panic!("no --append-system-prompt; log: {}", log.display()));
        assert_eq!(claude[at + 1], SYSTEM_TEXT, "log: {}", log.display());
        assert_eq!(
            claude.last().map(String::as_str),
            Some("go on"),
            "the resumed turn is the caller's, with no task fragment; log: {}",
            log.display()
        );
        assert!(
            claude.iter().any(|arg| arg == "--resume"),
            "{claude:?}; log: {}",
            log.display()
        );
        assert!(
            !claude.iter().any(|arg| arg.contains("EP2-TASK-FRAGMENT")),
            "the task fragment is in the transcript already; log: {}",
            log.display()
        );

        let replace = resumed_argv(
            &with("replace", "claude-code"),
            SessionFileAgent::ClaudeCode,
        )
        .expect("a replace snapshot is delivered");
        record.push_str(&format!("replace/claude: {replace:?}\n"));
        let at = replace
            .iter()
            .position(|arg| arg == "--system-prompt")
            .unwrap_or_else(|| panic!("no --system-prompt; log: {}", log.display()));
        assert_eq!(replace[at + 1], SYSTEM_TEXT, "log: {}", log.display());

        let assembly = resumed_argv(
            &with("assembly", "claude-code"),
            SessionFileAgent::ClaudeCode,
        )
        .expect("an assembly snapshot is delivered");
        let plain = resumed_argv(
            &request("claude-code", "go on", "c", "s"),
            SessionFileAgent::ClaudeCode,
        )
        .expect("no snapshot");
        record.push_str(&format!(
            "assembly/claude: {assembly:?}\nnone/claude: {plain:?}\n"
        ));
        assert_eq!(
            assembly,
            plain,
            "the source's first turn, in the transcript, carried an assembly snapshot; log: {}",
            log.display()
        );
        assert!(
            !plain.iter().any(|arg| arg.contains("EP2-SYSTEM-TEXT")),
            "no snapshot adds nothing; log: {}",
            log.display()
        );

        let codex = resumed_argv(&with("append", "codex"), SessionFileAgent::Codex)
            .expect("a Claude Code snapshot resumed in Codex is delivered");
        record.push_str(&format!("append/codex: {codex:?}\n"));
        assert_eq!(
            codex.last().map(String::as_str),
            Some(format!("{SYSTEM_TEXT}\n\ngo on").as_str()),
            "Codex has no channel: the system text leads the resumed turn; log: {}",
            log.display()
        );
        std::fs::write(&log, &record).expect("write the test log");

        let check_cwd = |_: &str| Ok(());
        let runs_as_daemon = |_: &Path| Ok(true);
        let context = context(&check_cwd, &runs_as_daemon);
        let tampered = ResumeAgentRequest {
            prompt_snapshot: Some(snapshot("append", "another text")),
            ..request("claude-code", "go on", "c", "s")
        };
        let error = resume_agent_here(&context, tampered).await.unwrap_err();
        assert_eq!(
            error.code,
            ah_executor_control_proto::PROMPT_SNAPSHOT_REFUSED_CODE,
            "{error:?}; log: {}",
            log.display()
        );
        let native = ResumeAgentRequest {
            source: ResumeSource::Native {
                native_session_id: "019a0000-0000-7000-8000-000000000001".to_string(),
            },
            prompt_snapshot: Some(snapshot("append", SYSTEM_TEXT)),
            ..request("claude-code", "go on", "c", "s")
        };
        let error = resume_agent_here(&context, native).await.unwrap_err();
        assert_eq!(
            error.code,
            ah_executor_control_proto::PROMPT_SNAPSHOT_REFUSED_CODE,
            "{error:?}; log: {}",
            log.display()
        );
    }
}
