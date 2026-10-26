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
//!    agent's resume under `ah agent record` ([`run_under_record`]), which
//!    follows the installed transcript so the new turns become conversation
//!    events;
//! 5. upload the recording to the continuation ([`upload_recording`]).
//!
//! The dispatcher journals the request before this runs (it is a launch), so
//! a redelivered request answers the first run's result and never runs the
//! agent twice.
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
use crate::server::recording_credentials::FleetRecordingCredentials;
use crate::session_file_cmd::SessionFileAgent;
use crate::session_resume_archived::{
    ARCHIVED_RESUME_AGENTS, ArchivedResumeResult, DownloadFailure, LaunchOptions, RecordOutput,
    download_recording_classified, resume_cwd, run_under_record, upload_recording,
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
    pub credentials: Option<&'a FleetRecordingCredentials>,
    /// Refuses a working directory this executor does not serve
    /// (`ExecutorWorkspaceState::check_agent_cwd`).
    pub check_cwd: &'a (dyn Fn(&str) -> Result<(), PullRpcError> + Send + Sync),
    /// Whether the agent session would run as this daemon's own account
    /// (`Ok(true)`), as another one (`Ok(false)`), or as none (a refusal).
    pub runs_as_daemon: &'a (dyn Fn(&Path) -> Result<bool, PullRpcError> + Send + Sync),
}

fn refusal(code: &str, message: String) -> PullRpcError {
    PullRpcError {
        code: code.to_string(),
        message,
    }
}

/// Answer a [`ah_executor_control_proto::PullRpcRequest::ResumeAgent`] on this
/// executor.
pub async fn resume_agent_here(
    context: &ExecutorResumeContext<'_>,
    request: ResumeAgentRequest,
) -> Result<ResumeAgentPayload, PullRpcError> {
    let executor = context.executor;
    let continuation = request.session_id.as_str();
    if !ah_rest_server::ahr_events::is_safe_session_id_component(continuation) {
        return Err(PullRpcError::bad_request(format!(
            "resume_agent: the continuation id '{continuation}' is not a safe session id"
        )));
    }
    let ResumeSource::Archived { session_id: source } = &request.source;
    if !ah_rest_server::ahr_events::is_safe_session_id_component(source) {
        return Err(PullRpcError::bad_request(format!(
            "resume_agent: the source id '{source}' is not a safe session id"
        )));
    }
    if request.prompt.trim().is_empty() {
        return Err(PullRpcError::bad_request(
            "resume_agent: the resumed agent's turn (prompt) is empty".to_string(),
        ));
    }
    let agent = resumable_agent(&request.agent, executor)?;
    let binary = agent_binary(agent);
    if which::which(binary).is_err() {
        return Err(refusal(
            RESUME_AGENT_UNAVAILABLE_CODE,
            format!(
                "executor {executor} cannot resume session {source} in {}: `{binary}` is not on \
                 its PATH",
                agent.as_str()
            ),
        ));
    }
    let (Some(server_url), Some(credentials)) = (context.server_url, context.credentials) else {
        return Err(refusal(
            RESUME_UNSUPPORTED_CODE,
            format!(
                "executor {executor} has no hub URL or recording credential in its enrollment, \
                 so it can neither download session {source} nor upload the continuation"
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
    let target = RestTarget::with_recording_credential(server_url, token, renewal)
        .map_err(|error| PullRpcError::internal(format!("{error:#}")))?;

    let workdir =
        tempfile::Builder::new()
            .prefix("ah-executor-resume-")
            .tempdir()
            .map_err(|error| {
                PullRpcError::internal(format!("creating a temporary directory: {error}"))
            })?;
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
    (context.check_cwd)(&cwd.to_string_lossy())?;
    if !cwd.is_dir() {
        return Err(refusal(
            RESUME_SOURCE_UNUSABLE_CODE,
            format!(
                "the working directory {} of session {source} does not exist on executor \
                 {executor}; name another with --cwd",
                cwd.display()
            ),
        ));
    }
    if !(context.runs_as_daemon)(&cwd)? {
        return Err(refusal(
            RESUME_UNSUPPORTED_CODE,
            format!(
                "executor {executor} runs agent sessions as another account than its daemon's, \
                 and resuming an archived session there is not built yet"
            ),
        ));
    }

    let launch = LaunchOptions {
        prompt: Some(request.prompt.clone()),
        non_interactive: true,
        agent_args: Vec::new(),
    };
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
    let run = run_under_record(&resumed, &recording, RecordOutput::File(output_log.clone()))
        .await
        .map_err(|error| PullRpcError::internal(format!("{error:#}")))?;
    let uploaded_frames = match upload_recording(&target, continuation, &recording).await {
        Ok(frames) => frames,
        Err(error) => {
            // The run happened; its recording must outlive this failure.
            let kept = workdir.keep();
            warn!(
                component = "archived-resume",
                continuation,
                kept = %kept.display(),
                "the continuation's recording was not uploaded; it is kept on this executor"
            );
            return Err(PullRpcError::internal(format!(
                "uploading the recording of the continuation {continuation} failed (it is kept \
                 at {} on executor {executor}): {error:#}",
                kept.join("continuation.ahr").display()
            )));
        }
    };
    let native_session_id = resumed.native_session_id.clone();
    let exit_code = run.exit_code.unwrap_or(-1);
    let result = ArchivedResumeResult {
        source_session_id: Some(source.clone()),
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
        serde_json::json!([ah_executor_control_proto::RESUME_SOURCE_ARCHIVED]),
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
fn resumable_agent(agent: &str, executor: &str) -> Result<SessionFileAgent, PullRpcError> {
    match SessionFileAgent::from_export_format(agent) {
        Ok(agent @ (SessionFileAgent::ClaudeCode | SessionFileAgent::Codex)) => Ok(agent),
        _ => Err(refusal(
            RESUME_AGENT_UNAVAILABLE_CODE,
            format!(
                "executor {executor} resumes an archived session in {}, not in '{agent}'",
                ARCHIVED_RESUME_AGENTS.join(" or ")
            ),
        )),
    }
}

/// The command the agent's resume runs.
fn agent_binary(agent: SessionFileAgent) -> &'static str {
    match agent {
        SessionFileAgent::Codex => "codex",
        _ => "claude",
    }
}

/// The last [`OUTPUT_TAIL_BYTES`] of the agent's output, as text.
fn output_tail(path: &Path) -> String {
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
}
