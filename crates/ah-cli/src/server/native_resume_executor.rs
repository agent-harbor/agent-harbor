// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The executor half of resuming an agent-native session in place
//! (`specs/Fleet-Session-Archive.md` §5, "Native session in place";
//! `specs/Federated-Session-Search.md` §7.1; milestone FSA7b).
//!
//! `ah session resume --native <agent>:<id> --executor <e>` asks the hub,
//! which places a continuation on executor `e` and sends it a
//! [`ah_executor_control_proto::PullRpcRequest::ResumeAgent`] whose source is
//! [`ResumeSource::Native`](ah_executor_control_proto::ResumeSource::Native).
//! This module answers it, on `e`:
//!
//! 1. **Locate** the session in the agent's own store, the one this daemon's
//!    environment names (`$CLAUDE_CONFIG_DIR`, else `~/.claude`:
//!    `projects/<slug>/<id>.jsonl`; `$CODEX_HOME`, else `~/.codex`:
//!    `sessions/**/rollout-*-<id>.jsonl`). Only a regular file counts. None:
//!    [`RESUME_SOURCE_NOT_FOUND_CODE`], naming the id; more than one, or a
//!    transcript that does not declare the id and a working directory:
//!    [`RESUME_SOURCE_UNUSABLE_CODE`].
//! 2. **Check** the session's recorded working directory as an `ExecuteAgent`
//!    `cwd` is checked (the roots this executor serves, existence, the
//!    session's account).
//! 3. **Lease and ownership.** Take this executor's exclusive lease on the
//!    session (`$AH_HOME/native-resume-locks/`), so a second resume of it
//!    here waits for nothing and is refused, then refuse a session a live
//!    process owns ([`ah_agents::native_session_owner`]):
//!    [`RESUME_SOURCE_IN_USE_CODE`], naming the evidence.
//! 4. **Run** one non-interactive turn of the agent's own resume
//!    (`claude -p --resume <id> <turn>`, `codex exec resume <id> <turn>`) in
//!    that directory under `ah agent record`, which follows the transcript
//!    from its current length (`--follow-native-session`): the transcript
//!    grows in place, nothing is installed or copied, and the continuation's
//!    recording holds the new turns only.
//! 5. **Upload** the recording to the continuation with this executor's
//!    recording credential for it. That credential reads nothing on the hub:
//!    the continuation continues no session there.
//!
//! The dispatcher journals the request before this runs (it is a launch), so
//! a redelivery answers the first run's result and never runs the agent
//! twice.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use ah_agents::claude_code::session_store::{ClaudeSessionStore, claude_project_dir_for_cwd};
use ah_agents::codex_session::session_store::CodexSessionStore;
use ah_agents::native_session_owner::{
    NATIVE_SESSION_QUIET_PERIOD, NativeSessionProbe, NativeSessionStore, live_owner,
};
use ah_executor_control_proto::{
    PullRpcError, RESUME_SOURCE_IN_USE_CODE, RESUME_SOURCE_NOT_FOUND_CODE,
    RESUME_SOURCE_UNUSABLE_CODE, ResumeAgentPayload, ResumeAgentRequest,
};
use serde::Serialize;
use tracing::info;

use crate::server::archived_resume_executor::{
    ExecutorResumeContext, agent_binary, check_resume_cwd, hub_target, output_tail, refusal,
    require_agent_binary, resumable_agent, resume_credential_env, resume_workdir,
    upload_continuation,
};
use crate::session_file_cmd::{NativeReadOptions, SessionFileAgent, read_native_session};
use crate::session_resume_archived::{
    LaunchOptions, RecordLaunch, RecordOutput, RecordedRun, resume_argv, run_launch_under_record,
};

/// The directory under `$AH_HOME` holding this executor's per-session leases.
const LEASE_DIR: &str = "native-resume-locks";

/// What a native resume reports in [`ResumeAgentPayload::result_json`].
#[derive(Debug, Serialize)]
struct NativeResumeResult<'a> {
    executor: &'a str,
    agent: SessionFileAgent,
    native_session_id: &'a str,
    transcript: &'a Path,
    cwd: &'a Path,
    run: &'a RecordedRun,
}

/// The session found in the agent's store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LocatedNativeSession {
    pub(crate) store: NativeSessionStore,
    /// The store root (Claude Code's config directory, Codex's home).
    pub(crate) store_root: PathBuf,
    /// The session's main transcript.
    pub(crate) transcript: PathBuf,
}

/// Answer a native [`ah_executor_control_proto::PullRpcRequest::ResumeAgent`]
/// on this executor (the steps of the module documentation). The caller has
/// checked the continuation id and the turn.
pub(crate) async fn resume_native_here(
    context: &ExecutorResumeContext<'_>,
    request: &ResumeAgentRequest,
    native_session_id: &str,
) -> Result<ResumeAgentPayload, PullRpcError> {
    let executor = context.executor;
    let continuation = request.session_id.as_str();
    if !is_canonical_uuid(native_session_id) {
        return Err(PullRpcError::bad_request(format!(
            "resume_agent: the native session id '{native_session_id}' is not a lower-case \
             hyphenated UUID"
        )));
    }
    if request.cwd.is_some() {
        return Err(PullRpcError::bad_request(
            "resume_agent: a native session resumes in its own recorded working directory, so \
             the request names none"
                .to_string(),
        ));
    }
    // The hub never recorded this session, so it holds no assembled prompt
    // for it (Enabled-Practices EP2): one here is not something this path
    // can deliver as the source ran with it, and running without it would
    // drop instructions silently.
    if request.prompt_snapshot.is_some() {
        return Err(PullRpcError::prompt_snapshot_refused(
            "resume_agent: a native session the hub never recorded has no assembled prompt to \
             resume with; the request carries one"
                .to_string(),
        ));
    }
    let agent = resumable_agent(&request.agent, executor)?;
    let subject = format!("native session {}:{native_session_id}", agent.as_str());
    require_agent_binary(agent, executor, &subject)?;

    let located = locate_native_session(agent, native_session_id, executor)?;
    let cwd = recorded_cwd(&located, agent, native_session_id, executor).await?;
    check_resume_cwd(
        context,
        &cwd,
        &subject,
        "it can be resumed only where it was recorded",
    )?;
    let target = hub_target(context, continuation, &subject).await?;

    // Held for the whole run: a second resume of this session on this
    // executor is refused instead of racing this one to the transcript.
    let _lease = take_resume_lease(agent, native_session_id, executor)?;
    if let Some(owner) = live_owner(&NativeSessionProbe {
        store: located.store,
        store_root: &located.store_root,
        session_id: native_session_id,
        transcript: &located.transcript,
        quiet_period: NATIVE_SESSION_QUIET_PERIOD,
        now: SystemTime::now(),
    }) {
        return Err(refusal(
            RESUME_SOURCE_IN_USE_CODE,
            format!(
                "executor {executor} will not resume {subject}: a live process owns it: {owner}"
            ),
        ));
    }

    let launch = LaunchOptions {
        prompt: Some(request.prompt.clone()),
        non_interactive: true,
        agent_args: Vec::new(),
    };
    let argv = resume_argv(
        agent,
        agent_binary(agent).to_string(),
        native_session_id,
        &launch,
    )
    .map_err(|error| refusal(RESUME_SOURCE_UNUSABLE_CODE, format!("{error:#}")))?;
    let workdir = resume_workdir()?;
    let recording = workdir.path().join("continuation.ahr");
    let output_log = workdir.path().join("agent-output.log");
    info!(
        component = "native-resume",
        continuation,
        agent = agent.as_str(),
        native_session_id,
        transcript = %located.transcript.display(),
        "resuming the native session in place under ah agent record"
    );
    let run = run_launch_under_record(
        &RecordLaunch {
            agent,
            argv: &argv,
            cwd: &cwd,
            follow_native_session: Some(&located.transcript),
            // Resumed in place: its history before the resume is not in the
            // continuation's recording, so the recorder does not list it and
            // a later import still uploads it (Fleet-Session-Archive.md §3
            // "Exclusions").
            follow_in_place: true,
            // A native session is no Manager session of the hub, so the hub
            // sends it no credential; any it did send reaches the agent.
            env: &resume_credential_env(request),
        },
        &recording,
        RecordOutput::File(output_log.clone()),
    )
    .await
    .map_err(|error| PullRpcError::internal(format!("{error:#}")))?;
    let tail = output_tail(&output_log);
    let result_json = serde_json::to_string(&NativeResumeResult {
        executor,
        agent,
        native_session_id,
        transcript: &located.transcript,
        cwd: &cwd,
        run: &run,
    })
    .ok();
    let uploaded_frames =
        upload_continuation(&target, continuation, executor, workdir, &recording).await?;
    Ok(ResumeAgentPayload {
        exit_code: run.exit_code.unwrap_or(-1),
        native_session_id: native_session_id.to_string(),
        uploaded_frames,
        result_json,
        output_tail: tail,
    })
}

/// Whether `id` is a UUID spelled as the agents' stores spell it (lower-case,
/// hyphenated): the only form that can name a store file, and never a path.
fn is_canonical_uuid(id: &str) -> bool {
    uuid::Uuid::parse_str(id).is_ok_and(|parsed| parsed.hyphenated().to_string() == id)
}

/// Step 1: the session's main transcript in `agent`'s store, as this
/// process's environment names the store.
pub(crate) fn locate_native_session(
    agent: SessionFileAgent,
    native_session_id: &str,
    executor: &str,
) -> Result<LocatedNativeSession, PullRpcError> {
    let unusable = |message: String| refusal(RESUME_SOURCE_UNUSABLE_CODE, message);
    let (store, store_root, candidates, layout) = match agent {
        SessionFileAgent::ClaudeCode => {
            let claude = ClaudeSessionStore::from_env()
                .map_err(|error| unusable(format!("executor {executor}: {error}")))?;
            let name = format!("{native_session_id}.jsonl");
            // The store also keeps a `<id>/` directory beside a transcript;
            // only the transcript itself is the session.
            let found = claude
                .existing_sessions(native_session_id)
                .map_err(|error| unusable(format!("executor {executor}: {error}")))?
                .into_iter()
                .filter(|path| path.file_name().is_some_and(|file| file == name.as_str()))
                .collect::<Vec<_>>();
            (
                NativeSessionStore::ClaudeCode,
                claude.config_dir.clone(),
                found,
                format!("{}/<project>/{name}", claude.projects_dir().display()),
            )
        }
        SessionFileAgent::Codex => {
            let codex = CodexSessionStore::from_env()
                .map_err(|error| unusable(format!("executor {executor}: {error}")))?;
            let found = codex
                .existing_rollouts(native_session_id)
                .map_err(|error| unusable(format!("executor {executor}: {error}")))?;
            (
                NativeSessionStore::Codex,
                codex.codex_home.clone(),
                found,
                format!(
                    "{}/**/rollout-*-{native_session_id}.jsonl",
                    codex.sessions_dir().display()
                ),
            )
        }
        other => {
            return Err(unusable(format!(
                "executor {executor} resumes native sessions of claude-code or codex, not {}",
                other.as_str()
            )));
        }
    };
    let subject = format!("{}:{native_session_id}", agent.as_str());
    match candidates.as_slice() {
        [] => Err(refusal(
            RESUME_SOURCE_NOT_FOUND_CODE,
            format!(
                "executor {executor} holds no native session {subject}: nothing matches \
                 {layout}"
            ),
        )),
        [transcript] => {
            check_transcript_is_the_stores_own(transcript, &store_root).map_err(|why| {
                unusable(format!(
                    "the transcript of native session {subject} on executor {executor}, {}, \
                         {why}",
                    transcript.display()
                ))
            })?;
            Ok(LocatedNativeSession {
                store,
                store_root,
                transcript: transcript.clone(),
            })
        }
        several => Err(unusable(format!(
            "executor {executor} holds native session {subject} {} times ({}), so which one to \
             resume is ambiguous",
            several.len(),
            several
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Why `transcript` may not be resumed in place, if it may not: it must be a
/// regular file (not a symbolic link) with one link, inside `store_root` once
/// every link in either path is resolved. The agent appends to the file it
/// resumes, so a file that another name shares (a hard link) or that lies
/// outside the store (a linked directory on the way) would be changed
/// somewhere the store does not own; the recorder refuses to follow such a
/// file as well (AHR-Event-Fusion.md, "Native Session Ownership Invariant").
fn check_transcript_is_the_stores_own(
    transcript: &Path,
    store_root: &Path,
) -> Result<(), &'static str> {
    let metadata = std::fs::symlink_metadata(transcript).map_err(|_| "cannot be read")?;
    if !metadata.file_type().is_file() {
        return Err("is not a regular file");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() != 1 {
            return Err("has more than one link (a hard link), so another name shares it");
        }
    }
    let canonical_store =
        std::fs::canonicalize(store_root).map_err(|_| "is in a store that cannot be resolved")?;
    let canonical = std::fs::canonicalize(transcript).map_err(|_| "cannot be resolved")?;
    if !canonical.starts_with(&canonical_store) {
        return Err("leads out of the agent's store through a link on its path");
    }
    Ok(())
}

/// Step 2: the working directory the session recorded (the one it started
/// in), after checking that the transcript declares this session. A Claude
/// Code transcript must also sit in that directory's project, where
/// `claude --resume` looks for it.
async fn recorded_cwd(
    located: &LocatedNativeSession,
    agent: SessionFileAgent,
    native_session_id: &str,
    executor: &str,
) -> Result<PathBuf, PullRpcError> {
    let subject = format!("{}:{native_session_id}", agent.as_str());
    let unusable = |why: String| {
        refusal(
            RESUME_SOURCE_UNUSABLE_CODE,
            format!("native session {subject} on executor {executor} cannot be resumed: {why}"),
        )
    };
    let read = read_native_session(
        &located.transcript,
        NativeReadOptions {
            source_agent: Some(agent),
            ..NativeReadOptions::default()
        },
    )
    .await
    .map_err(|error| unusable(format!("{error:#}")))?;
    let declared = read.identity.metadata_session_id.as_deref();
    if declared != Some(native_session_id) {
        return Err(unusable(format!(
            "its transcript {} declares {}",
            located.transcript.display(),
            declared.map_or_else(|| "no session id".to_string(), |id| format!("session {id}"))
        )));
    }
    let cwd = read.identity.metadata_cwds.first().cloned().ok_or_else(|| {
        unusable(format!(
            "its transcript {} records no working directory",
            located.transcript.display()
        ))
    })?;
    if !cwd.is_absolute() {
        return Err(unusable(format!(
            "it records the working directory {}, which is not absolute",
            cwd.display()
        )));
    }
    if agent == SessionFileAgent::ClaudeCode {
        let project = located
            .transcript
            .parent()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned());
        if project.as_deref() != Some(claude_project_dir_for_cwd(&cwd).as_str()) {
            return Err(unusable(format!(
                "its transcript {} is not in the project of its working directory {}, where \
                 `claude --resume` looks for it",
                located.transcript.display(),
                cwd.display()
            )));
        }
    }
    Ok(cwd)
}

/// Step 3's lease: an exclusive lock on
/// `$AH_HOME/native-resume-locks/<agent>-<id>.lock`, held until the returned
/// file is dropped. Another resume of the session on this executor holding it
/// is [`RESUME_SOURCE_IN_USE_CODE`].
fn take_resume_lease(
    agent: SessionFileAgent,
    native_session_id: &str,
    executor: &str,
) -> Result<std::fs::File, PullRpcError> {
    let dir = ah_core::user_home::ah_base_config_dir()
        .ok_or_else(|| {
            PullRpcError::internal(
                "no Agent Harbor home directory to keep the resume lease in".to_string(),
            )
        })?
        .join(LEASE_DIR);
    std::fs::create_dir_all(&dir).map_err(|error| {
        PullRpcError::internal(format!(
            "creating the lease directory {}: {error}",
            dir.display()
        ))
    })?;
    let path = dir.join(format!("{}-{native_session_id}.lock", agent.as_str()));
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .map_err(|error| {
            PullRpcError::internal(format!("opening the lease {}: {error}", path.display()))
        })?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(std::fs::TryLockError::WouldBlock) => Err(refusal(
            RESUME_SOURCE_IN_USE_CODE,
            format!(
                "executor {executor} is already resuming native session {}:{native_session_id}",
                agent.as_str()
            ),
        )),
        Err(std::fs::TryLockError::Error(error)) => Err(PullRpcError::internal(format!(
            "locking the lease {}: {error}",
            path.display()
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "11111111-2222-4333-8444-555555555555";

    /// The store variables of this process, set for one test and restored.
    struct StoreEnv {
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl StoreEnv {
        fn set(values: &[(&'static str, &Path)]) -> Self {
            let saved = values
                .iter()
                .map(|(name, value)| {
                    let old = std::env::var_os(name);
                    // SAFETY: the test holds `serial_test::serial(env)`, so no
                    // other thread of this process reads the environment.
                    unsafe { std::env::set_var(name, value) };
                    (*name, old)
                })
                .collect();
            Self { saved }
        }
    }

    impl Drop for StoreEnv {
        fn drop(&mut self) {
            for (name, value) in self.saved.drain(..) {
                // SAFETY: as in `set`.
                unsafe {
                    match value {
                        Some(value) => std::env::set_var(name, value),
                        None => std::env::remove_var(name),
                    }
                }
            }
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("write");
    }

    /// The store the environment names is searched: a transcript is found,
    /// an absent id is `resume_source_not_found` naming it, a duplicate is
    /// ambiguous, a symlink is refused, and the `<id>/` directory Claude Code
    /// keeps beside a transcript is not one.
    #[test]
    #[serial_test::serial(env)]
    fn sessions_are_found_in_the_agents_own_store_only() {
        let root = tempfile::tempdir().expect("root");
        let claude = root.path().join("claude");
        let codex = root.path().join("codex");
        let _env = StoreEnv::set(&[("CLAUDE_CONFIG_DIR", &claude), ("CODEX_HOME", &codex)]);

        let error = locate_native_session(SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .expect_err("empty store");
        assert_eq!(error.code, RESUME_SOURCE_NOT_FOUND_CODE);
        assert!(
            error.message.contains(SESSION) && error.message.contains("exec-t"),
            "{error:?}"
        );

        // Only the sub-agent directory: still no session.
        std::fs::create_dir_all(claude.join("projects/-w").join(SESSION)).expect("dir");
        let error = locate_native_session(SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .expect_err("a directory is no transcript");
        assert_eq!(error.code, RESUME_SOURCE_NOT_FOUND_CODE);

        let transcript = claude.join(format!("projects/-w/{SESSION}.jsonl"));
        write(&transcript, "{}\n");
        let located =
            locate_native_session(SessionFileAgent::ClaudeCode, SESSION, "exec-t").expect("found");
        assert_eq!(located.transcript, transcript);
        assert_eq!(located.store_root, claude);
        assert_eq!(located.store, NativeSessionStore::ClaudeCode);

        write(&claude.join(format!("projects/-x/{SESSION}.jsonl")), "{}\n");
        let error = locate_native_session(SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .expect_err("two copies");
        assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE);
        assert!(error.message.contains("ambiguous"), "{error:?}");

        let rollout = codex.join(format!(
            "sessions/2026/01/02/rollout-2026-01-02T03-04-05-{SESSION}.jsonl"
        ));
        write(&rollout, "{}\n");
        let located =
            locate_native_session(SessionFileAgent::Codex, SESSION, "exec-t").expect("rollout");
        assert_eq!(located.transcript, rollout);
        assert_eq!(located.store, NativeSessionStore::Codex);

        #[cfg(unix)]
        {
            std::fs::remove_file(&rollout).expect("remove");
            std::os::unix::fs::symlink(&transcript, &rollout).expect("symlink");
            let error = locate_native_session(SessionFileAgent::Codex, SESSION, "exec-t")
                .expect_err("a symlink");
            assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE);
            assert!(error.message.contains("regular file"), "{error:?}");

            // A hard link: another name shares the file the agent would
            // append to.
            std::fs::remove_file(&rollout).expect("remove");
            let elsewhere = root.path().join("elsewhere.jsonl");
            write(&elsewhere, "{}\n");
            std::fs::hard_link(&elsewhere, &rollout).expect("hard link");
            let error = locate_native_session(SessionFileAgent::Codex, SESSION, "exec-t")
                .expect_err("a hard link");
            assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE);
            assert!(error.message.contains("hard link"), "{error:?}");
            std::fs::remove_file(&rollout).expect("remove");

            // A directory on the way that leads out of the store.
            let outside = root.path().join("outside-day");
            std::fs::create_dir_all(&outside).expect("outside");
            write(
                &outside.join(format!("rollout-2026-01-03T03-04-05-{SESSION}.jsonl")),
                "{}\n",
            );
            std::os::unix::fs::symlink(&outside, codex.join("sessions/2026/01/03"))
                .expect("symlinked day");
            match locate_native_session(SessionFileAgent::Codex, SESSION, "exec-t") {
                // The store's walk does not enter a linked directory: then
                // the session is simply not there.
                Err(error) if error.code == RESUME_SOURCE_NOT_FOUND_CODE => {}
                Err(error) => {
                    assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE);
                    assert!(
                        error.message.contains("out of the agent's store"),
                        "{error:?}"
                    );
                }
                Ok(located) => panic!("a transcript outside the store was found: {located:?}"),
            }
        }
    }

    /// A transcript reached through a linked directory that leads out of the
    /// store is not the store's own, whatever finds it; one reached through a
    /// linked store root is.
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn a_transcript_outside_the_store_is_refused() {
        let root = tempfile::tempdir().expect("root");
        let store = root.path().join("store");
        let outside = root.path().join("outside");
        write(&outside.join(format!("{SESSION}.jsonl")), "{}\n");
        std::fs::create_dir_all(store.join("projects")).expect("store");
        std::os::unix::fs::symlink(&outside, store.join("projects/-w")).expect("link");
        let through_link = store.join(format!("projects/-w/{SESSION}.jsonl"));
        assert_eq!(
            check_transcript_is_the_stores_own(&through_link, &store),
            Err("leads out of the agent's store through a link on its path")
        );

        let linked_root = root.path().join("linked-store");
        std::os::unix::fs::symlink(&outside, &linked_root).expect("link root");
        let inside = linked_root.join(format!("{SESSION}.jsonl"));
        assert_eq!(
            check_transcript_is_the_stores_own(&inside, &linked_root),
            Ok(())
        );
    }

    /// The recorded working directory is the transcript's, which must
    /// declare the session and sit in that directory's Claude Code project.
    #[tokio::test]
    #[serial_test::serial(env)]
    async fn the_session_resumes_where_it_was_recorded() {
        let root = tempfile::tempdir().expect("root");
        let work = std::fs::canonicalize(root.path()).expect("canonical").join("work");
        std::fs::create_dir_all(&work).expect("work");
        let claude = root.path().join("claude");
        let line = |session: &str| {
            serde_json::json!({
                "type": "user", "uuid": "u1", "parentUuid": null, "sessionId": session,
                "cwd": work, "timestamp": "2026-01-02T03:04:05.000Z",
                "message": {"role": "user", "content": "hello"},
            })
            .to_string()
                + "\n"
        };
        let project = claude.join("projects").join(claude_project_dir_for_cwd(&work));
        let transcript = project.join(format!("{SESSION}.jsonl"));
        write(&transcript, &line(SESSION));
        let located = LocatedNativeSession {
            store: NativeSessionStore::ClaudeCode,
            store_root: claude.clone(),
            transcript: transcript.clone(),
        };
        let cwd = recorded_cwd(&located, SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .await
            .expect("cwd");
        assert_eq!(cwd, work);

        // Another session's records under this name.
        write(&transcript, &line("99999999-2222-4333-8444-555555555555"));
        let error = recorded_cwd(&located, SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .await
            .expect_err("another session");
        assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE);

        // The session in another directory's project.
        let elsewhere = claude.join(format!("projects/-elsewhere/{SESSION}.jsonl"));
        write(&elsewhere, &line(SESSION));
        let located = LocatedNativeSession {
            transcript: elsewhere,
            ..located
        };
        let error = recorded_cwd(&located, SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .await
            .expect_err("another project");
        assert_eq!(error.code, RESUME_SOURCE_UNUSABLE_CODE);
        assert!(error.message.contains("project"), "{error:?}");
    }

    /// The lease admits one resume of a session at a time.
    #[test]
    #[serial_test::serial(env)]
    fn one_resume_of_a_session_at_a_time() {
        let root = tempfile::tempdir().expect("root");
        let _env = StoreEnv::set(&[("AH_HOME", root.path())]);
        let lease = take_resume_lease(SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .expect("first lease");
        let error = take_resume_lease(SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .expect_err("second lease");
        assert_eq!(error.code, RESUME_SOURCE_IN_USE_CODE);
        take_resume_lease(SessionFileAgent::Codex, SESSION, "exec-t")
            .expect("another agent's session is another lease");
        drop(lease);
        take_resume_lease(SessionFileAgent::ClaudeCode, SESSION, "exec-t")
            .expect("released with its holder");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_a_canonical_uuid_names_a_session() {
        assert!(is_canonical_uuid(SESSION));
        for id in [
            "11111111-2222-4333-8444-55555555555A",
            "../x",
            "",
            "{11111111-2222-4333-8444-555555555555}",
        ] {
            assert!(!is_canonical_uuid(id), "{id}");
        }
    }
}
