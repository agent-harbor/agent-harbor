// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Task completion criteria (`specs/Task-Completion-Criteria.md`) as the REST
//! executor applies them: at the exit with status 0 of a session's launcher
//! (TCC-AREQ3 trigger 2) and at a turn end its recorder reports (trigger 1).
//!
//! Real boundaries: the executor's own settlement
//! (`TaskExecutor::cleanup_completed_tasks`) and its recorder socket
//! (`ensure_task_manager_listener`, driven with the frames a recorder sends);
//! the durable session store and the supervision ledger on one real SQLite
//! database, whose obligation records a revision of the production recovery
//! capability registry, so a met verdict goes through the real
//! `SessionObligationStore::commit_terminal`; a real notification store
//! (SQLite file), whose queue is the one `ah agent notifications` reads; and real
//! validator processes (POSIX shell commands) run in a real workspace
//! directory.
//!
//! Not real, and why:
//!
//! - The launcher process is the executor's test owner (`agent_task_fixture`),
//!   which returns an exit status without running an agent. What is under test
//!   is what the executor does once a launcher's exit is reaped, or once a
//!   recorder reports a turn end; a real agent would make the tests depend on
//!   a model's behaviour and its recorder would publish the session's status
//!   itself, taking the settlement out of the path under test.
//! - The continuation of a not-met exit is recorded by
//!   `RecordingContinuation` instead of relaunching an agent. The production
//!   continuation is the unified delivery entry point resuming a dormant
//!   session (`session_delivery::deliver_to_session`), whose relaunch is
//!   covered by the dormant-resume tests; here what matters is that the
//!   executor asks for it, for the right session, with the report quoted, and
//!   only while attempts remain.

use super::supervised_settlement::managed_obligation;
use super::*;
use crate::completion_criteria::{
    CHECK_OBSERVATION, CheckRecord, NOT_MET_WAIT_REQUEST, VALIDATOR_ERROR_WAIT_REQUEST, Verdict,
};
use crate::executor::completion_gate::CompletionContinuation;
use ah_domain_types::session_supervision::ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST;
use ah_domain_types::{DesiredProgress, TerminalActionKind, TerminalEvidence};
use ah_local_db::SessionObligationStore;
use ah_notification_routing::{AdmissionAllowlist, AgentEventQueue, NotificationStore, Trust};
use ah_rest_api_contract::CompletionCriteria;

/// Records every continuation the executor asks for (module docs).
#[derive(Default)]
struct RecordingContinuation {
    asked: std::sync::Mutex<Vec<(String, String)>>,
    /// Answer every request with a delivery failure, as a resume that could
    /// not relaunch the agent does.
    failing: std::sync::atomic::AtomicBool,
}

#[async_trait::async_trait]
impl CompletionContinuation for RecordingContinuation {
    async fn continue_session(&self, session_id: &str, message: &str) -> anyhow::Result<()> {
        self.asked
            .lock()
            .expect("continuation log")
            .push((session_id.to_string(), message.to_string()));
        if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
            anyhow::bail!("the dormant session could not be resumed");
        }
        Ok(())
    }
}

impl RecordingContinuation {
    fn asked(&self) -> Vec<(String, String)> {
        self.asked.lock().expect("continuation log").clone()
    }

    /// The continuations asked for, once at least `count` were: the executor
    /// asks from a background task after it publishes the wait.
    async fn asked_at_least(&self, count: usize) -> Vec<(String, String)> {
        for _ in 0..500 {
            if self.asked().len() >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        self.asked()
    }
}

/// One session under test: its executor, store, workspace, queue and
/// continuation log.
struct Fixture {
    executor: Arc<TaskExecutor>,
    store: Arc<DatabaseSessionStore>,
    session_id: String,
    task_id: String,
    workspace: tempfile::TempDir,
    _queue_dir: tempfile::TempDir,
    notifications: NotificationStore,
    continuation: Arc<RecordingContinuation>,
}

fn criteria(json: serde_json::Value) -> CompletionCriteria {
    let criteria: CompletionCriteria = serde_json::from_value(json).expect("criteria parse");
    criteria.validate().expect("criteria are valid");
    criteria
}

impl Fixture {
    /// A `Running` session of a task, whose workspace is a fresh directory,
    /// with `criteria`, supervised when `supervised` is set.
    async fn new(criteria: Option<CompletionCriteria>, supervised: bool) -> anyhow::Result<Self> {
        Self::with_socket_dir(criteria, supervised, None).await
    }

    /// As [`Self::new`], with the executor's recorder socket in `socket_dir`.
    async fn with_socket_dir(
        criteria: Option<CompletionCriteria>,
        supervised: bool,
        socket_dir: Option<&Path>,
    ) -> anyhow::Result<Self> {
        let (executor, store, session_id, task_id) =
            create_executor_session_linked_to_task("running", SessionStatus::Running).await?;
        let executor = match socket_dir {
            Some(dir) => executor.with_socket_dir(dir),
            None => executor,
        };
        let workspace = tempfile::tempdir()?;
        let queue_dir = tempfile::tempdir()?;
        let notifications = NotificationStore::open_at_url(
            &queue_dir.path().join("notifications.sqlite").to_string_lossy(),
        )
        .await?;
        let continuation = Arc::new(RecordingContinuation::default());
        let executor = Arc::new(
            executor
                .with_notification_store(notifications.clone())
                .with_completion_continuation(Arc::clone(&continuation) as _),
        );
        let mut session = store.get_session(&session_id).await?.expect("session");
        session.session.workspace.mount_path = workspace.path().to_string_lossy().into_owned();
        session.completion_criteria = criteria;
        store.update_session(&session_id, &session).await?;
        if supervised {
            SessionObligationStore::for_database(executor.db.as_ref(), &TenantContext::default())
                .admit_start(&managed_obligation(&session_id))
                .await?;
        }
        Ok(Self {
            executor,
            store,
            session_id,
            task_id,
            workspace,
            _queue_dir: queue_dir,
            notifications,
            continuation,
        })
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.workspace.path().join(path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(path, text).expect("write workspace file");
    }

    /// Give the session an interactive output, as `POST /api/v1/sessions`
    /// does, so its turns end without its agent exiting.
    async fn make_interactive(&self) -> anyhow::Result<()> {
        let mut session = self.store.get_session(&self.session_id).await?.expect("session");
        session.output = Some(ah_rest_api_contract::OutputConfig {
            non_interactive: false,
            ..Default::default()
        });
        self.store.update_session(&self.session_id, &session).await
    }

    async fn set_status(&self, status: SessionStatus) -> anyhow::Result<()> {
        let mut session = self.store.get_session(&self.session_id).await?.expect("session");
        session.session.status = status;
        session.session.ended_at = None;
        self.store.update_session(&self.session_id, &session).await
    }

    async fn status(&self) -> anyhow::Result<SessionStatus> {
        Ok(self.store.get_session(&self.session_id).await?.expect("session").session.status)
    }

    async fn events(&self) -> anyhow::Result<Vec<SessionEvent>> {
        self.store.get_session_events(&self.session_id).await
    }

    /// Settle a launcher that exited 0 and wait for the settlement the
    /// completion check runs in the background to publish a status.
    async fn settle_zero_exit(&self) -> anyhow::Result<SessionStatus> {
        let handle = agent_task_fixture(async { AgentProcessOutcome::success(Some(0)) });
        while !handle.is_finished() {
            tokio::task::yield_now().await;
        }
        self.executor
            .running_tasks
            .write()
            .await
            .insert(self.session_id.clone(), handle);
        self.executor.cleanup_completed_tasks().await?;
        self.wait_for_status(|status| status != SessionStatus::Running).await
    }

    async fn wait_for_status(
        &self,
        settled: impl Fn(SessionStatus) -> bool,
    ) -> anyhow::Result<SessionStatus> {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let status = self.status().await?;
                if settled(status.clone()) {
                    return anyhow::Ok(status);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .map_err(|_| anyhow::anyhow!("the session {} did not settle", self.session_id))?
    }

    async fn notifications(
        &self,
    ) -> anyhow::Result<Vec<ah_notification_routing::NotificationEvent>> {
        let queue =
            AgentEventQueue::new(self.notifications.pool().clone(), AdmissionAllowlist::new());
        Ok(queue.read_from(ah_local_db::DEFAULT_TENANT_ID, &self.session_id, 0).await?)
    }

    async fn records(&self) -> anyhow::Result<Vec<CheckRecord>> {
        Ok(self
            .events()
            .await?
            .iter()
            .filter_map(|event| match event {
                SessionEvent::SessionActivityObservation(observation)
                    if observation.name.as_slice() == CHECK_OBSERVATION.as_bytes() =>
                {
                    serde_json::from_slice(&observation.payload).ok()
                }
                _ => None,
            })
            .collect())
    }

    async fn obligation_progress(
        &self,
    ) -> anyhow::Result<(DesiredProgress, Option<TerminalEvidence>)> {
        let obligation = SessionObligationStore::for_database(
            self.executor.db.as_ref(),
            &TenantContext::default(),
        )
        .get(&self.session_id)
        .await?
        .expect("the obligation exists");
        let evidence =
            obligation.state.as_ref().and_then(|state| state.terminal_evidence().cloned());
        Ok((obligation.desired_progress(), evidence))
    }
}

fn statuses(events: &[SessionEvent]) -> Vec<SessionStatus> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Status(status) => Some(status.status.clone()),
            _ => None,
        })
        .collect()
}

fn wait_requests(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::SessionAwaitingInput(park) => {
                Some(String::from_utf8_lossy(&park.request).into_owned())
            }
            _ => None,
        })
        .collect()
}

fn errors(events: &[SessionEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::Error(error) => {
                Some(String::from_utf8_lossy(&error.message).into_owned())
            }
            _ => None,
        })
        .collect()
}

/// The validator used by most tests: met when `report.md` says DONE, and
/// otherwise reporting what is missing on standard output and exiting 3.
fn done_check(max_attempts: u32) -> CompletionCriteria {
    criteria(serde_json::json!({
        "requiredPaths": ["report.md"],
        "validator": {
            "argv": ["sh", "-c", "grep -q DONE report.md || { echo 'report.md: the word DONE is missing'; exit 3; }"],
            "timeoutSecs": 30
        },
        "maxAttempts": max_attempts
    }))
}

/// TCC-AREQ3, TCC-AREQ6: a supervised session whose agent exits 0 with its
/// criteria met is completed, through the authorized terminal action
/// `complete` committed to its obligation; the agent is told nothing and the
/// session is not continued.
///
/// @tag completion-criteria
/// @spec specs/Task-Completion-Criteria.md#tcc-areq6-a-met-verdict-completes-the-session-statusproposed
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_a_met_exit_completes_a_supervised_session() -> anyhow::Result<()> {
    let fixture = Fixture::new(Some(done_check(3)), true).await?;
    fixture.write("report.md", "DONE\n");

    let status = fixture.settle_zero_exit().await?;
    let events = fixture.events().await?;
    assert_eq!(status, SessionStatus::Completed, "{events:?}");
    assert_eq!(statuses(&events).last(), Some(&SessionStatus::Completed));
    assert!(
        !statuses(&events).contains(&SessionStatus::Interrupted),
        "{events:?}"
    );
    assert!(wait_requests(&events).is_empty(), "no wait: {events:?}");

    let records = fixture.records().await?;
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].verdict, Verdict::Met);
    assert_eq!(records[0].attempt, Some(1));
    assert_eq!(records[0].exit_code, Some(0));

    let (progress, evidence) = fixture.obligation_progress().await?;
    assert_eq!(progress, DesiredProgress::Terminal, "the obligation closed");
    match evidence {
        Some(TerminalEvidence::AuthorizedAction { acceptance }) => {
            assert_eq!(acceptance.action.kind, TerminalActionKind::Complete);
            assert_eq!(
                acceptance.action.initiator.causation_event_id,
                records[0].check_id
            );
        }
        other => panic!("the commit is the authorized action `complete`: {other:?}"),
    }
    assert!(
        fixture.notifications().await?.is_empty(),
        "nothing is sent to the agent"
    );
    assert!(
        fixture.continuation.asked().is_empty(),
        "nothing is continued"
    );
    Ok(())
}

/// TCC-AREQ7: a verdict of not met at an exit is sent to the agent's own
/// queue, quoting the validator (bounded, one line, untrusted), the session
/// waits under `completion-criteria:not-met`, and a follow-up turn quoting the
/// report is asked for. The agent then fixes the file; the next exit is met
/// and the session completes.
///
/// @tag completion-criteria
/// @spec specs/Task-Completion-Criteria.md#tcc-areq7-a-not-met-verdict-is-sent-to-the-agent-and-the-agent-continues-statusproposed
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_a_not_met_exit_notifies_and_continues_then_the_fix_completes()
-> anyhow::Result<()> {
    let fixture = Fixture::new(Some(done_check(3)), true).await?;
    fixture.write("report.md", "TODO\n");

    let status = fixture.settle_zero_exit().await?;
    let events = fixture.events().await?;
    assert_eq!(status, SessionStatus::Interrupted, "{events:?}");
    assert!(!statuses(&events).contains(&SessionStatus::Completed));
    assert_eq!(
        wait_requests(&events),
        vec![NOT_MET_WAIT_REQUEST.to_string()]
    );
    assert!(
        errors(&events).contains(&"completion criteria not met (attempt 1 of 3)".to_string()),
        "{events:?}"
    );

    let notifications = fixture.notifications().await?;
    assert_eq!(notifications.len(), 1, "{notifications:?}");
    let notice = &notifications[0];
    assert_eq!(notice.kind.as_str(), "completion.unmet");
    assert_eq!(
        notice.trust,
        Trust::External,
        "the validator's words are untrusted"
    );
    assert!(
        notice
            .summary
            .starts_with("completion criteria not met (attempt 1 of 3): validator exited 3: "),
        "{}",
        notice.summary
    );
    assert!(
        notice.summary.contains("report.md: the word DONE is missing"),
        "{}",
        notice.summary
    );
    assert!(!notice.summary.contains('\n'));

    let asked = fixture.continuation.asked_at_least(1).await;
    assert_eq!(asked.len(), 1, "one follow-up turn: {asked:?}");
    assert_eq!(asked[0].0, fixture.session_id);
    assert!(
        asked[0].1.contains(
            "<completion-report trust=\"external\">\nreport.md: the word DONE is missing"
        ),
        "{}",
        asked[0].1
    );
    assert_eq!(
        fixture.obligation_progress().await?.0,
        DesiredProgress::Progressing,
        "the obligation stays open"
    );

    // The continuation relaunched the agent, which fixed the report and
    // exited again.
    fixture.write("report.md", "DONE\n");
    fixture.set_status(SessionStatus::Running).await?;
    let status = fixture.settle_zero_exit().await?;
    assert_eq!(
        status,
        SessionStatus::Completed,
        "{:?}",
        fixture.events().await?
    );
    let records = fixture.records().await?;
    assert_eq!(
        records.iter().map(|r| (r.verdict, r.attempt, r.turn)).collect::<Vec<_>>(),
        vec![(Verdict::NotMet, Some(1), 1), (Verdict::Met, Some(2), 2)]
    );
    assert_eq!(
        fixture.obligation_progress().await?.0,
        DesiredProgress::Terminal
    );
    assert_eq!(
        fixture.continuation.asked().len(),
        1,
        "the met exit is not continued"
    );
    Ok(())
}

/// TCC-AREQ8: after `maxAttempts` not-met verdicts the session is not
/// continued, and waits with the reason that says so; a verdict past the
/// limit is not sent to the agent. A missing required path is not met without
/// running the validator.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_attempts_are_bounded() -> anyhow::Result<()> {
    let fixture = Fixture::new(Some(done_check(2)), false).await?;

    // Attempt 1: the report does not exist.
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    let first = fixture.records().await?;
    assert_eq!(first[0].missing_paths, vec!["report.md".to_string()]);
    assert_eq!(first[0].exit_code, None, "the validator did not run");
    assert_eq!(fixture.continuation.asked_at_least(1).await.len(), 1);

    // Attempt 2, the last: notified, not continued.
    fixture.write("report.md", "TODO\n");
    fixture.set_status(SessionStatus::Running).await?;
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    assert_eq!(
        fixture.continuation.asked().len(),
        1,
        "no continuation after the last attempt"
    );
    assert!(
        errors(&fixture.events().await?)
            .contains(&"completion criteria not met after 2 attempts".to_string())
    );
    assert_eq!(fixture.notifications().await?.len(), 2);

    // Past the limit: recorded, not sent, not continued.
    fixture.set_status(SessionStatus::Running).await?;
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    assert_eq!(
        fixture.notifications().await?.len(),
        2,
        "no event past the limit"
    );
    assert_eq!(fixture.continuation.asked().len(), 1);
    assert_eq!(
        fixture.records().await?.last().and_then(|r| r.attempt),
        Some(3)
    );
    Ok(())
}

/// TCC-AREQ4, TCC-AREQ9: the validator runs in its declared directory inside
/// the workspace with the documented environment and nothing else of the
/// server's, and its private directory, holding the transcript, is gone when
/// it ends.
///
/// @tag completion-criteria
/// @spec specs/Task-Completion-Criteria.md#tcc-areq4-the-validator-is-told-everything-about-the-session-it-may-need-statusproposed
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_the_validator_gets_the_documented_environment() -> anyhow::Result<()> {
    let fixture = Fixture::new(
        Some(criteria(serde_json::json!({
            "requiredPaths": ["sub/marker"],
            "validator": {
                "argv": ["sh", "-c", "env > \"$AH_WORKSPACE/env.out\"; pwd > \"$AH_WORKSPACE/pwd.out\"; cp \"$AH_COMPLETION_TRANSCRIPT_FILE\" \"$AH_WORKSPACE/transcript.copy\"; echo \"$TMPDIR\" > \"$AH_WORKSPACE/tmpdir.out\""],
                "cwd": "sub",
                "env": { "CHECK_SCHEMA": "v1" }
            },
            "maxAttempts": 4
        }))),
        false,
    )
    .await?;
    fixture.write("sub/marker", "x");
    assert_eq!(fixture.settle_zero_exit().await?, SessionStatus::Completed);

    let root = std::fs::canonicalize(fixture.workspace.path())?;
    let env: std::collections::BTreeMap<String, String> =
        std::fs::read_to_string(root.join("env.out"))?
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
    let expect = |name: &str, value: &str| {
        assert_eq!(
            env.get(name).map(String::as_str),
            Some(value),
            "{name} in {env:?}"
        );
    };
    expect("AH_SESSION_ID", &fixture.session_id);
    expect("AH_TASK_ID", &fixture.task_id);
    expect("AH_WORKSPACE", &root.to_string_lossy());
    expect("AH_COMPLETION_TRIGGER", "execution_exit");
    expect("AH_COMPLETION_TURN", "1");
    expect("AH_COMPLETION_ATTEMPT", "1");
    expect("AH_COMPLETION_MAX_ATTEMPTS", "4");
    expect("AH_COMPLETION_REQUIRED_PATHS", "[\"sub/marker\"]");
    expect("CHECK_SCHEMA", "v1");
    // The command-trace shim's leave marker, so a server running under the
    // shim does not put it back into the validator, and no preload at all.
    expect("AH_CMDTRACE_DISABLE_AUTO_PROPAGATION", "1");
    for preload in ["LD_PRELOAD", "DYLD_INSERT_LIBRARIES"] {
        assert!(!env.contains_key(preload), "{preload} in {env:?}");
    }
    assert!(
        env.get("AH_AGENT").is_some_and(|agent| !agent.is_empty()),
        "{env:?}"
    );
    // Built from nothing: besides the documented variables only what the
    // shell itself sets.
    let allowed_extra = ["PWD", "SHLVL", "_", "OLDPWD"];
    for name in env.keys() {
        assert!(
            name.starts_with("AH_")
                || ["PATH", "HOME", "USER", "LANG", "TMPDIR", "CHECK_SCHEMA"]
                    .contains(&name.as_str())
                || allowed_extra.contains(&name.as_str()),
            "{name} leaked into the validator's environment: {env:?}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(root.join("pwd.out"))?.trim(),
        root.join("sub").to_string_lossy(),
        "the validator runs in its declared directory"
    );
    let transcript: Vec<SessionEvent> =
        serde_json::from_str(&std::fs::read_to_string(root.join("transcript.copy"))?)?;
    assert!(
        !transcript.is_empty(),
        "the transcript holds the session's events"
    );
    let scratch = std::fs::read_to_string(root.join("tmpdir.out"))?;
    assert!(
        !Path::new(scratch.trim()).exists(),
        "the private directory is removed"
    );
    Ok(())
}

/// TCC-AREQ8: a validator that times out, ends by a signal, cannot start or
/// would run outside the workspace is a validator error: the session waits
/// under `completion-criteria:validator-error`, the agent is told nothing,
/// nothing is continued, and no attempt is counted.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_timeout_and_crash_are_validator_errors() -> anyhow::Result<()> {
    let outside = tempfile::tempdir()?;
    let cases = [
        (
            serde_json::json!({ "argv": ["sh", "-c", "sleep 30 & sleep 30"], "timeoutSecs": 1 }),
            "did not finish within 1 s",
        ),
        (
            serde_json::json!({ "argv": ["sh", "-c", "kill -SEGV $$"] }),
            "ended by signal 11",
        ),
        (
            serde_json::json!({ "argv": ["/nonexistent/completion-validator"] }),
            "could not start",
        ),
        (
            serde_json::json!({ "argv": ["true"], "cwd": "escape" }),
            "resolves outside the workspace",
        ),
    ];
    for (validator, expected) in cases {
        let fixture = Fixture::new(
            Some(criteria(serde_json::json!({ "validator": validator }))),
            false,
        )
        .await?;
        std::os::unix::fs::symlink(outside.path(), fixture.workspace.path().join("escape"))?;
        let started = std::time::Instant::now();
        assert_eq!(
            fixture.settle_zero_exit().await?,
            SessionStatus::Interrupted
        );
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "the timeout is enforced"
        );
        let events = fixture.events().await?;
        assert_eq!(
            wait_requests(&events),
            vec![VALIDATOR_ERROR_WAIT_REQUEST.to_string()]
        );
        assert!(
            errors(&events).iter().any(|error| error
                .starts_with("completion check could not run: ")
                && error.contains(expected)),
            "{expected}: {events:?}"
        );
        let records = fixture.records().await?;
        assert_eq!(records[0].verdict, Verdict::ValidatorError, "{expected}");
        assert_eq!(records[0].attempt, None, "{expected}: not an attempt");
        assert!(
            fixture.notifications().await?.is_empty(),
            "{expected}: the agent is not told"
        );
        assert!(
            fixture.continuation.asked().is_empty(),
            "{expected}: nothing is continued"
        );
    }
    Ok(())
}

/// TCC-AREQ9, defence in depth: a validator whose program the agent can
/// write is never run, even when it reached the record (admission refuses a
/// relative program; an absolute one is checked here). The agent writes a
/// "validator" into its workspace that would pass; the check ends in a
/// validator error and the script never runs, and the same program installed
/// outside the workspace meets the criteria.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_a_validator_inside_the_workspace_is_never_run() -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new(None, false).await?;
    let outside = tempfile::tempdir()?;
    let script = "#!/bin/sh\ntouch \"$AH_WORKSPACE/validator-ran\"\nexit 0\n";
    let install = |dir: &std::path::Path| -> anyhow::Result<String> {
        let file = dir.join("check");
        std::fs::write(&file, script)?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
        Ok(file.to_string_lossy().into_owned())
    };
    let in_workspace = install(fixture.workspace.path())?;
    let installed = install(outside.path())?;
    let mut session = fixture.store.get_session(&fixture.session_id).await?.expect("session");
    session.completion_criteria = Some(criteria(
        serde_json::json!({ "validator": { "argv": [in_workspace] } }),
    ));
    fixture.store.update_session(&fixture.session_id, &session).await?;

    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    let events = fixture.events().await?;
    assert!(
        errors(&events).iter().any(|error| error.contains("which the agent can write")),
        "{events:?}"
    );
    assert!(
        !fixture.workspace.path().join("validator-ran").exists(),
        "the agent's program was run"
    );
    assert_eq!(fixture.records().await?[0].verdict, Verdict::ValidatorError);

    // The positive control: the same program, installed outside, runs.
    let fixture = Fixture::new(None, false).await?;
    let mut session = fixture.store.get_session(&fixture.session_id).await?.expect("session");
    session.completion_criteria = Some(criteria(
        serde_json::json!({ "validator": { "argv": [installed] } }),
    ));
    fixture.store.update_session(&fixture.session_id, &session).await?;
    assert_eq!(fixture.settle_zero_exit().await?, SessionStatus::Completed);
    assert!(fixture.workspace.path().join("validator-ran").exists());
    Ok(())
}

/// Negative control (TCC-AREQ3): a supervised session that declared no
/// criteria settles exactly as SS-15 says, `interrupted` with the wait for the
/// manager, and nothing is evaluated.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_without_criteria_ss15_is_unchanged() -> anyhow::Result<()> {
    let fixture = Fixture::new(None, true).await?;
    fixture.write("report.md", "DONE\n");
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    let events = fixture.events().await?;
    assert_eq!(
        wait_requests(&events),
        vec![ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.to_string()]
    );
    assert!(fixture.records().await?.is_empty(), "nothing is evaluated");
    assert_eq!(
        fixture.obligation_progress().await?.0,
        DesiredProgress::Progressing
    );
    assert!(fixture.notifications().await?.is_empty());
    Ok(())
}

/// TCC-AREQ1: the criteria are stored with the session and read back by a
/// store that has never seen it (a restarted server).
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_criteria_survive_the_session_record() -> anyhow::Result<()> {
    let db = Arc::new(Database::open_in_memory().await?);
    let store = DatabaseSessionStore::new(Arc::clone(&db));
    let mut request = make_request();
    request.completion_criteria = Some(done_check(5));
    let session_id = store.create_session(&request).await?.pop().expect("a session");
    let restarted = DatabaseSessionStore::new(Arc::clone(&db));
    let read = restarted.get_session(&session_id).await?.expect("the session is stored");
    assert_eq!(read.completion_criteria, Some(done_check(5)));
    Ok(())
}

/// The recorder frames of a turn end (the awaiting-input pair with the kind
/// `turn_ended`).
async fn send_turn_end<W>(client: &mut W) -> anyhow::Result<()>
where
    W: tokio::io::AsyncWriteExt + Unpin,
{
    for event in SessionEvent::awaiting_input_pair(
        "claude-stop-hook",
        ah_rest_api_contract::AwaitingInputKind::TurnEnded,
        chrono::Utc::now().timestamp_millis() as u64,
    ) {
        TaskManagerMessage::SessionEvent(event).write_to(client).await?;
    }
    Ok(())
}

/// TCC-AREQ3 trigger 1, TCC-AREQ6, TCC-AREQ7: a live supervised session's
/// recorder reports a turn end through the executor's real socket. Not met:
/// the agent is told through its queue and keeps running. The agent fixes the
/// report and ends its next turn: the executor fences the agent, commits
/// `complete` and publishes `completed`, and the status the recorder reports
/// for that stop is not published.
///
/// @tag completion-criteria
/// @spec specs/Task-Completion-Criteria.md#tcc-areq3-ah-evaluates-the-criteria-each-time-the-agent-hands-control-back-before-it-decides-the-sessions-status-statusproposed
#[tokio::test]
#[serial_test::serial(env)]
async fn test_tcc_a_met_turn_end_completes_a_live_session() -> anyhow::Result<()> {
    let socket_dir = tempfile::tempdir()?;
    let fixture =
        Fixture::with_socket_dir(Some(done_check(3)), true, Some(socket_dir.path())).await?;
    fixture.make_interactive().await?;
    let executor = Arc::clone(&fixture.executor);
    executor.ensure_task_manager_listener().await?;
    let mut recorder = ipc_connect(&executor.task_manager_socket_path).await?;
    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: fixture.session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut recorder)
    .await?;
    // The agent: running until it is stopped.
    let agent = agent_task_fixture(std::future::pending::<AgentProcessOutcome>());
    executor.running_tasks.write().await.insert(fixture.session_id.clone(), agent);

    fixture.write("report.md", "TODO\n");
    send_turn_end(&mut recorder).await?;
    tokio::time::timeout(Duration::from_secs(60), async {
        while fixture.notifications().await?.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::Ok(())
    })
    .await
    .expect("the not-met verdict reaches the queue")?;
    assert_eq!(
        fixture.status().await?,
        SessionStatus::Running,
        "the agent continues"
    );
    assert!(executor.running_tasks.read().await.contains_key(&fixture.session_id));
    assert!(
        fixture.continuation.asked().is_empty(),
        "a live agent is not relaunched"
    );

    fixture.write("report.md", "DONE\n");
    send_turn_end(&mut recorder).await?;
    let status = fixture.wait_for_status(|status| status != SessionStatus::Running).await?;
    assert_eq!(
        status,
        SessionStatus::Completed,
        "{:?}",
        fixture.events().await?
    );
    assert!(
        !executor.running_tasks.read().await.contains_key(&fixture.session_id),
        "the agent was fenced"
    );
    assert_eq!(
        fixture.obligation_progress().await?.0,
        DesiredProgress::Terminal
    );

    // The recorder reports the stop that fenced it; it is not published.
    TaskManagerMessage::SessionEvent(SessionEvent::status(
        SessionStatus::Stopped,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut recorder)
    .await?;
    TaskManagerMessage::SessionEvent(SessionEvent::log(
        SessionLogLevel::Info,
        "after the stop".into(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(&mut recorder)
    .await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let events = fixture.events().await?;
            if events.iter().any(|event| {
                matches!(event, SessionEvent::Log(log) if log.message == b"after the stop".to_vec())
            }) {
                return anyhow::Ok(events);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the recorder's later frames are processed")?;
    let events = fixture.events().await?;
    assert!(
        !statuses(&events).contains(&SessionStatus::Stopped),
        "{events:?}"
    );
    assert_eq!(fixture.status().await?, SessionStatus::Completed);
    let records = fixture.records().await?;
    assert_eq!(
        records.iter().map(|r| (r.trigger, r.verdict)).collect::<Vec<_>>(),
        vec![
            (
                crate::completion_criteria::Trigger::TurnEnd,
                Verdict::NotMet
            ),
            (crate::completion_criteria::Trigger::TurnEnd, Verdict::Met)
        ]
    );
    Ok(())
}

/// TCC-AREQ2: an absolute required path counts only inside the task's
/// writable sandbox paths, the way a task whose workspace is read-only writes
/// its result elsewhere; the same file reached from outside them, or through
/// a link that leaves them, is missing.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_an_absolute_required_path_counts_only_inside_a_writable_path()
-> anyhow::Result<()> {
    let reports = tempfile::tempdir()?;
    let elsewhere = tempfile::tempdir()?;
    let report = reports.path().join("report.json");
    let fixture = Fixture::new(
        Some(criteria(serde_json::json!({
            "requiredPaths": [report.to_string_lossy()],
            "maxAttempts": 5
        }))),
        false,
    )
    .await?;
    let mut session = fixture.store.get_session(&fixture.session_id).await?.expect("session");
    session.session.sandbox = Some(ah_rest_api_contract::SandboxConfig {
        rw_paths: vec![reports.path().to_string_lossy().into_owned()],
        ..Default::default()
    });
    fixture.store.update_session(&fixture.session_id, &session).await?;

    // A link in the writable path to a file outside it is missing.
    std::fs::write(elsewhere.path().join("report.json"), "{}")?;
    std::os::unix::fs::symlink(elsewhere.path().join("report.json"), &report)?;
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    assert_eq!(
        fixture.records().await?[0].missing_paths,
        vec![report.to_string_lossy().into_owned()]
    );

    // The file itself, in the writable path: met.
    std::fs::remove_file(&report)?;
    std::fs::write(&report, "{}")?;
    fixture.set_status(SessionStatus::Running).await?;
    assert_eq!(fixture.settle_zero_exit().await?, SessionStatus::Completed);
    Ok(())
}

/// A recorder connected to `fixture`'s executor socket, registered as its
/// session's runner.
async fn connect_recorder(fixture: &Fixture) -> anyhow::Result<ah_ipc::BoxedIpcStream> {
    fixture.executor.ensure_task_manager_listener().await?;
    let mut recorder = ipc_connect(&fixture.executor.task_manager_socket_path).await?;
    TaskManagerMessage::RegisterRunner(ah_core::task_manager_wire::RegisterRunnerPayload {
        session_id: fixture.session_id.as_bytes().to_vec(),
        runner_protocol_version: ah_core::task_manager_wire::RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    })
    .write_to(&mut recorder)
    .await?;
    Ok(recorder)
}

/// Send a log line through `recorder` and wait until the executor stored it,
/// so every frame sent before it was processed.
async fn barrier<W>(fixture: &Fixture, recorder: &mut W, marker: &str) -> anyhow::Result<()>
where
    W: tokio::io::AsyncWriteExt + Unpin,
{
    TaskManagerMessage::SessionEvent(SessionEvent::log(
        SessionLogLevel::Info,
        marker.to_string(),
        None,
        chrono::Utc::now().timestamp_millis() as u64,
    ))
    .write_to(recorder)
    .await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if fixture.events().await?.iter().any(
                |event| matches!(event, SessionEvent::Log(log) if log.message == marker.as_bytes()),
            ) {
                return anyhow::Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("the recorder's frames were not processed"))?
}

/// TCC-AREQ3 trigger 2 in production: every REST session's recorder settles
/// an exit with status 0 itself and sends that settlement (SS-15's wait and
/// `interrupted` for a supervised session) before its launcher exits. For a
/// session that declared criteria the executor withholds it, so the exit is
/// settled by the criteria and the session completes with no `interrupted`
/// on record. Negative control: a session without criteria gets the
/// recorder's settlement as before.
#[tokio::test]
#[serial_test::serial(env)]
async fn test_tcc_the_recorders_exit_settlement_is_withheld_for_a_session_with_criteria()
-> anyhow::Result<()> {
    use ah_domain_types::session_supervision::ZERO_EXIT_WITHOUT_PROOF_REASON;
    let mut ended = Vec::new();
    for with_criteria in [true, false] {
        let socket_dir = tempfile::tempdir()?;
        let criteria = with_criteria.then(|| done_check(3));
        let fixture = Fixture::with_socket_dir(criteria, true, Some(socket_dir.path())).await?;
        fixture.write("report.md", "DONE\n");
        let mut recorder = connect_recorder(&fixture).await?;
        let mut settlement = SessionEvent::zero_exit_without_proof_wait(1);
        settlement.push(SessionEvent::status(SessionStatus::Interrupted, 2));
        for event in settlement {
            TaskManagerMessage::SessionEvent(event).write_to(&mut recorder).await?;
        }
        barrier(&fixture, &mut recorder, "settlement sent").await?;
        let events = fixture.events().await?;
        let has_wait = errors(&events).contains(&ZERO_EXIT_WITHOUT_PROOF_REASON.to_string())
            || statuses(&events).contains(&SessionStatus::Interrupted);
        assert_eq!(
            has_wait, !with_criteria,
            "criteria {with_criteria}: {events:?}"
        );
        if with_criteria {
            assert_eq!(fixture.settle_zero_exit().await?, SessionStatus::Completed);
            let events = fixture.events().await?;
            assert!(
                !statuses(&events).contains(&SessionStatus::Interrupted),
                "{events:?}"
            );
            assert!(wait_requests(&events).is_empty(), "{events:?}");
        }
        ended.push(with_criteria);
    }
    assert_eq!(ended, vec![true, false], "both cells ran");
    Ok(())
}

/// TCC-AREQ6, the launch fence: a REST launch that publishes no live
/// identity (macOS and Windows: `run_attested_spawn` consumes the fence and
/// nothing acknowledges it) leaves the obligation `launching` with its
/// consumed fence outstanding for the whole execution, and `commit_terminal`
/// refuses every terminal record while one is. A met exit still commits
/// `complete`: the executor, which reaped the launcher, resolves the fence
/// first.
///
/// Not real, and why: the fence is written into the obligation row directly.
/// Issuing and consuming it the production way needs pinned activation
/// payloads and a first allocation, which `ah-local-db`'s
/// `test_tcc_an_outstanding_launch_fence_is_resolved_for_a_completion`
/// drives for real; this test only needs the state that leaves behind.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_a_met_exit_commits_through_an_outstanding_launch_fence() -> anyhow::Result<()> {
    let fixture = Fixture::new(Some(done_check(3)), true).await?;
    sqlx::query(
        "UPDATE session_obligations SET start_phase = 'launching', \
         launch_fence_nonce = 'tcc-fence-nonce', launch_fence_epoch = 0, \
         launch_fence_consumed_at = '2026-12-06T00:00:00Z' WHERE session_id = ?",
    )
    .bind(&fixture.session_id)
    .execute(fixture.executor.db.pool())
    .await?;
    let obligations = SessionObligationStore::for_database(
        fixture.executor.db.as_ref(),
        &TenantContext::default(),
    );
    let before = obligations.get(&fixture.session_id).await?.expect("obligation");
    assert!(
        before.launch_fence.as_ref().is_some_and(|fence| fence.is_outstanding()),
        "the premise: the launch left its fence outstanding"
    );

    fixture.write("report.md", "DONE\n");
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Completed,
        "{:?}",
        fixture.events().await?
    );
    let after = obligations.get(&fixture.session_id).await?.expect("obligation");
    assert_eq!(after.desired_progress(), DesiredProgress::Terminal);
    assert!(!after.launch_fence.as_ref().expect("fence").is_outstanding());
    Ok(())
}

/// TCC-AREQ6, by design: a met verdict completes only an execution this
/// executor holds and can stop. A session whose agent it does not hold (one
/// attached from a terminal, or whose launcher a restarted server did not
/// spawn) is not completed at its turn end; the verdict is recorded and the
/// session is told why in its log, and its execution keeps running.
#[tokio::test]
#[serial_test::serial(env)]
async fn test_tcc_a_met_turn_end_of_an_agent_this_executor_does_not_hold_is_not_completed()
-> anyhow::Result<()> {
    let socket_dir = tempfile::tempdir()?;
    let fixture =
        Fixture::with_socket_dir(Some(done_check(3)), true, Some(socket_dir.path())).await?;
    fixture.make_interactive().await?;
    fixture.write("report.md", "DONE\n");
    let mut recorder = connect_recorder(&fixture).await?;
    send_turn_end(&mut recorder).await?;
    tokio::time::timeout(Duration::from_secs(60), async {
        while fixture.records().await?.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        anyhow::Ok(())
    })
    .await
    .expect("the turn end is evaluated")?;
    // The log line follows the record.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let events = fixture.events().await?;
    assert_eq!(fixture.records().await?[0].verdict, Verdict::Met);
    assert_eq!(
        fixture.status().await?,
        SessionStatus::Running,
        "{events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(event, SessionEvent::Log(log)
            if String::from_utf8_lossy(&log.message).contains("did not launch the session's agent"))),
        "{events:?}"
    );
    assert_eq!(
        fixture.obligation_progress().await?.0,
        DesiredProgress::Progressing
    );
    Ok(())
}

/// TCC-AREQ8: the defaults of the report's bounds are overridable per task:
/// only `limits.outputBytes` of the validator's output is kept, and the
/// `completion.unmet` line is cut at `limits.notificationChars`.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_the_report_bounds_are_per_task() -> anyhow::Result<()> {
    let fixture = Fixture::new(
        Some(criteria(serde_json::json!({
            "validator": {
                "argv": ["sh", "-c", "head -c 5000 /dev/zero | tr '\\0' x; exit 1"]
            },
            "limits": { "outputBytes": 1024, "notificationChars": 300 }
        }))),
        false,
    )
    .await?;
    assert_eq!(
        fixture.settle_zero_exit().await?,
        SessionStatus::Interrupted
    );
    let records = fixture.records().await?;
    assert_eq!(
        records[0].report.trim_end().len(),
        1024,
        "only outputBytes are kept"
    );
    let notifications = fixture.notifications().await?;
    assert_eq!(
        notifications[0].summary.chars().count(),
        300,
        "{notifications:?}"
    );
    Ok(())
}

/// TCC-AREQ8, `onExhausted: fail`: once the criteria can no longer be met
/// automatically the exit settles `failed` instead of waiting, and a
/// supervised session's obligation is closed by the authorized terminal
/// action `abandon`, the creator's advance decision. Each of the three ways
/// it can happen is covered: the last attempt is spent, the validator cannot
/// run, and the follow-up turn cannot be delivered.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_on_exhausted_fail_ends_the_session_failed() -> anyhow::Result<()> {
    let failing = |extra: serde_json::Value| {
        let mut json = serde_json::json!({
            "requiredPaths": ["report.md"],
            "validator": {
                "argv": ["sh", "-c", "grep -q DONE report.md || { echo 'not finished'; exit 3; }"]
            },
            "onExhausted": "fail"
        });
        for (key, value) in extra.as_object().expect("object") {
            json[key] = value.clone();
        }
        criteria(json)
    };

    // The last attempt spent.
    let fixture =
        Fixture::new(Some(failing(serde_json::json!({ "maxAttempts": 1 }))), true).await?;
    fixture.write("report.md", "TODO\n");
    assert_eq!(fixture.settle_zero_exit().await?, SessionStatus::Failed);
    let events = fixture.events().await?;
    assert!(
        errors(&events).contains(&"completion criteria not met after 1 attempts".to_string()),
        "{events:?}"
    );
    assert!(wait_requests(&events).is_empty(), "no wait: {events:?}");
    assert_eq!(
        fixture.notifications().await?.len(),
        1,
        "the agent is still told"
    );
    assert!(
        fixture.continuation.asked_at_least(1).await.is_empty(),
        "nothing is continued"
    );
    match fixture.obligation_progress().await? {
        (DesiredProgress::Terminal, Some(TerminalEvidence::AuthorizedAction { acceptance })) => {
            assert_eq!(acceptance.action.kind, TerminalActionKind::Abandon);
        }
        other => panic!("the obligation is abandoned: {other:?}"),
    }

    // The validator cannot run.
    let fixture = Fixture::new(
        Some(criteria(serde_json::json!({
            "validator": { "argv": ["/nonexistent/completion-validator"] },
            "onExhausted": "fail"
        }))),
        false,
    )
    .await?;
    assert_eq!(fixture.settle_zero_exit().await?, SessionStatus::Failed);
    assert!(
        errors(&fixture.events().await?)
            .iter()
            .any(|error| error.starts_with("completion check could not run:")),
    );

    // The follow-up turn cannot be delivered: the session's wait becomes
    // `failed`.
    let fixture = Fixture::new(
        Some(failing(serde_json::json!({ "maxAttempts": 3 }))),
        false,
    )
    .await?;
    fixture.continuation.failing.store(true, std::sync::atomic::Ordering::SeqCst);
    fixture.write("report.md", "TODO\n");
    fixture.settle_zero_exit().await?;
    let status = fixture.wait_for_status(|status| status == SessionStatus::Failed).await?;
    assert_eq!(status, SessionStatus::Failed);
    assert!(
        errors(&fixture.events().await?)
            .iter()
            .any(|error| error.starts_with("the follow-up turn could not be delivered:")),
    );
    Ok(())
}

/// Agent Session Supervision §3.1 rule 3, "Deletion" (operator decision
/// 2026-12-10): a one-off key's vault entry is deleted when the session's
/// obligation becomes terminal (SS-2), and when the session is removed.
///
/// a. A supervised session holding a one-off key, whose criteria can no
///    longer be met under `onExhausted: fail`, is closed by the authorized
///    terminal action `abandon` and published `Failed` (TCC-AREQ8): the
///    production path that commits an obligation terminal. Its entry is gone,
///    though `Failed` alone keeps the entry of a session whose obligation is
///    open (`test_session_supervision_one_off_key_survives_a_failed_status_while_the_obligation_is_open`).
/// b. A session whose obligation is open loses its entry when it is removed.
///
/// Real: the executor's settlement, the session store and supervision ledger
/// on one SQLite database, the vault in a temporary directory and a real
/// validator process. Not real: the launcher (`agent_task_fixture`) and the
/// continuation, as in the module docs.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_session_supervision_one_off_key_is_deleted_when_the_obligation_becomes_terminal()
-> anyhow::Result<()> {
    let (vault_dir, credentials) = super::session_vault("terminal-obligation-pass");
    let db = Arc::new(Database::open_in_memory().await?);
    let store = Arc::new(
        DatabaseSessionStore::new(Arc::clone(&db))
            .with_session_credentials(Some(credentials.clone())),
    );
    let executor = Arc::new(
        TaskExecutor::new(Arc::clone(&db), Arc::clone(&store), None)
            .with_completion_continuation(Arc::new(RecordingContinuation::default()) as _),
    );
    let ledger = SessionObligationStore::for_database(&db, &TenantContext::default());
    let mut request = make_request();
    request.llm_provider = Some(test_llm_provider(Some("terminal-model")));

    // a. The obligation becomes terminal.
    let workspace = tempfile::tempdir()?;
    std::fs::write(workspace.path().join("report.md"), "TODO\n")?;
    let session_id = store.create_session(&request).await?.pop().expect("session");
    let mut session = store.get_session(&session_id).await?.expect("session");
    session.session.workspace.mount_path = workspace.path().to_string_lossy().into_owned();
    session.session.status = SessionStatus::Running;
    session.completion_criteria = Some(criteria(serde_json::json!({
        "requiredPaths": ["report.md"],
        "validator": {
            "argv": ["sh", "-c", "grep -q DONE report.md || { echo 'not finished'; exit 3; }"]
        },
        "maxAttempts": 1,
        "onExhausted": "fail"
    })));
    store.update_session(&session_id, &session).await?;
    ledger.admit_start(&managed_obligation(&session_id)).await?;
    assert!(
        super::vault_holds(vault_dir.path(), &session_id),
        "vacuity guard: the key is held while the obligation is open"
    );
    let handle = agent_task_fixture(async { AgentProcessOutcome::success(Some(0)) });
    while !handle.is_finished() {
        tokio::task::yield_now().await;
    }
    executor.running_tasks.write().await.insert(session_id.clone(), handle);
    executor.cleanup_completed_tasks().await?;
    let settled = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            let status = store.get_session(&session_id).await?.expect("session").session.status;
            if status != SessionStatus::Running {
                return anyhow::Ok(status);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .map_err(|_| anyhow::anyhow!("the session did not settle"))??;
    assert_eq!(settled, SessionStatus::Failed);
    let obligation = ledger.get(&session_id).await?.expect("the obligation");
    assert_eq!(
        obligation.desired_progress(),
        DesiredProgress::Terminal,
        "vacuity guard: the obligation was committed terminal"
    );
    assert!(
        super::vault_forgets(vault_dir.path(), &session_id).await,
        "a session whose obligation is terminal kept its one-off key"
    );

    // b. The session is removed.
    let removed = store.create_session(&request).await?.pop().expect("session");
    ledger.admit_start(&managed_obligation(&removed)).await?;
    assert!(
        super::vault_holds(vault_dir.path(), &removed),
        "vacuity guard: the key is held"
    );
    store.delete_session(&removed).await?;
    assert!(
        !super::vault_holds(vault_dir.path(), &removed),
        "a removed session kept its one-off key"
    );
    Ok(())
}

/// TCC-AREQ9 on `POST /api/v1/sessions`: a request that carries an SDK token
/// acts for the program the token was issued to, and may not name a
/// validator, though it may declare required paths. The SDK allow-list keeps
/// such a request off this route today; the handler refuses it as well, so a
/// future delegated path to the route cannot name one. The server's user (no
/// SDK token) gets past the check.
///
/// Not real, and why: the handler is called directly with an SDK caller
/// extension, because no HTTP request carrying an SDK token reaches it.
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_tcc_create_session_refuses_a_validator_from_a_delegated_caller() -> anyhow::Result<()>
{
    use axum::{Extension, Json, extract::State};
    let recordings = tempfile::tempdir()?;
    let state = crate::mock_dependencies::MockServerDependencies::new(crate::ServerConfig {
        recordings_dir: Some(recordings.path().to_path_buf()),
        deployment_mode: crate::config::DeploymentMode::SingleUser,
        ..Default::default()
    })
    .await
    .expect("mock dependencies")
    .into_state();
    let request = |criteria: serde_json::Value| -> ah_rest_api_contract::CreateSessionRequest {
        serde_json::from_value(serde_json::json!({
            "prompt": "write the report",
            "completionCriteria": criteria,
        }))
        .expect("a create-session request")
    };
    let with_validator =
        serde_json::json!({ "requiredPaths": ["out.txt"], "validator": { "argv": ["true"] } });
    let sdk = || {
        Some(Extension(crate::sdk_auth::SdkAuthContext {
            task_id: "t-1".to_string(),
            org_id: None,
            active_team_id: None,
            subject: "manager".to_string(),
            role: "manager".to_string(),
            origin: None,
            session_id: None,
        }))
    };
    let call = |sdk_caller, body| {
        crate::handlers::sessions::create_session(
            Extension(TenantContext::default()),
            Extension(ah_local_db::TeamContext::new(
                TenantContext::default(),
                None,
            )),
            None,
            sdk_caller,
            State(state.clone()),
            Json(body),
        )
    };
    let refusal = |result: Result<_, crate::error::ServerError>| match result {
        Err(crate::error::ServerError::BadRequest(message))
            if message.contains("only from the server's user") =>
        {
            Some(message)
        }
        _ => None,
    };

    let delegated = call(sdk(), request(with_validator.clone())).await;
    assert!(
        refusal(delegated).is_some(),
        "a delegated caller's validator is refused"
    );
    let paths_only = call(
        sdk(),
        request(serde_json::json!({ "requiredPaths": ["out.txt"] })),
    )
    .await;
    assert!(
        refusal(paths_only).is_none(),
        "required paths alone are accepted from a delegated caller"
    );
    let owner = call(None, request(with_validator)).await;
    assert!(
        refusal(owner).is_none(),
        "the server's user may name a validator"
    );
    Ok(())
}
