// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision SS-15 (operator decision 2026-11-23), milestone
//! M3 P5: when the REST executor settles the exit of a supervised session's
//! launcher, an exit with status 0 is a wait for the manager, published
//! `interrupted` with the wait before it, never `completed`. An unsupervised
//! session's zero exit stays `completed`.
//!
//! Real boundaries: the executor's own settlement
//! (`TaskExecutor::cleanup_completed_tasks`), the durable session store and
//! the supervision ledger on one real SQLite database, where the supervised
//! session's managed obligation records a revision of the production recovery
//! capability registry.
//!
//! Not real, and why: the launcher process is the executor's test owner
//! (`agent_task_fixture`), which returns a successful outcome without running
//! anything. What is under test is how the executor settles a launcher's exit
//! once it has been reaped; a real launcher would have to run a real agent to
//! exit 0, and its recorder would publish the session's status first, which
//! takes the settlement out of the path this test covers. The recorder's own
//! publication is covered by `ah-tui`'s
//! `test_ss15_a_supervised_recorders_exit_0_waits_for_the_manager`.

use super::*;
use ah_domain_types::session_supervision::{
    ZERO_EXIT_WITHOUT_PROOF_REASON, ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST,
};
use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, AhrImportMode, DesiredProgress,
    ObservedExecution, SessionObligationState,
};
use ah_local_db::{
    NativeSessionIdentities, NewSessionObligation, RedactedLaunchCapsule,
    RuntimePayloadClassification, SessionObligationStore,
};

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

/// A managed, open obligation for `session_id` under the production
/// registry's native Claude capability.
pub(super) fn managed_obligation(session_id: &str) -> NewSessionObligation {
    let revision = ah_recovery_capability::registry()
        .classification(
            AgentSoftware::Claude,
            ah_recovery_capability::Backend::NativeCli,
        )
        .expect("the registry classifies native Claude")
        .revision_id();
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: None,
        branch_id: None,
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:supervised-settlement".to_string(),
        state: SessionObligationState::new(
            session_id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Live,
        )
        .expect("a valid open state"),
        profile_generation: 1,
        agent_software: AgentSoftware::Claude,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=fixture-1".to_string(),
        capability_revision: revision,
        native_identities: NativeSessionIdentities::default(),
        launch_capsule: RedactedLaunchCapsule {
            revision: format!("capsule:{session_id}:1"),
            executable_identity: digest('9'),
            runtime_identity: "runtime:nix:fixture".to_string(),
            working_directory: "/workspace/project".to_string(),
            arguments: vec!["--model".to_string(), "fixture-model".to_string()],
            policy_settings: Default::default(),
            environment_key_allowlist: vec!["PATH".to_string()],
            credential_references: Vec::new(),
            sandbox_policy_digest: digest('a'),
            approval_policy_digest: digest('b'),
            tool_policy_digest: digest('c'),
            network_policy_digest: digest('d'),
            filesystem_policy_digest: digest('e'),
            secret_policy_digest: digest('f'),
            resource_policy_digest: digest('1'),
            model: Some("fixture-model".to_string()).into(),
            provider_account_reference: None,
            import_mode: AhrImportMode::Native,
            context_policy: "complete-ahr-prefix".to_string(),
            workspace_provider: "in-place".to_string(),
            runtime_payload: RuntimePayloadClassification::InstalledManaged,
            activation_payloads: vec![ActivationPayloadIdentity {
                component: "agent".to_string(),
                version: "agent-v1".to_string(),
                root: "/activation/versions/agent-v1".to_string(),
                source: ActivationPayloadSource::ActivationStoreVersion,
            }],
        },
        start_effect_root_id: format!("start-root:{session_id}"),
        prerequisite: None,
        last_event_id: None,
    }
}

/// Settle a launcher that exited 0 for `session_id` and return the session's
/// status and every event the store holds for it.
async fn settle_zero_exit(
    executor: &TaskExecutor,
    store: &DatabaseSessionStore,
    session_id: &str,
) -> anyhow::Result<(SessionStatus, Vec<SessionEvent>)> {
    let handle = agent_task_fixture(async { AgentProcessOutcome::success(Some(0)) });
    while !handle.is_finished() {
        tokio::task::yield_now().await;
    }
    executor.running_tasks.write().await.insert(session_id.to_string(), handle);
    executor.cleanup_completed_tasks().await?;
    anyhow::ensure!(
        !executor.running_tasks.read().await.contains_key(session_id),
        "the settlement removes the finished launcher"
    );
    let session = store.get_session(session_id).await?.expect("the session stays persisted");
    Ok((
        session.session.status,
        store.get_session_events(session_id).await?,
    ))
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

/// SS-15: the executor settles a supervised session's launcher exit 0 as a
/// wait for the manager. The row reads `interrupted` and the event stream
/// carries, in order, the reason as the session's error, the awaiting-input
/// pair under `supervision:exited-0-without-completion-proof` with the kind
/// `turn_ended`, and then the `interrupted` status; no `completed` is
/// published anywhere. The obligation stays open. Negative control: an
/// unsupervised session in the same database settles `completed` with no
/// wait.
///
/// @tag session-supervision
/// @spec specs/Public/Agent-Session-Supervision.md#ss-15-an-exit-with-status-0-without-a-completion-proof-is-a-wait-for-the-manager
#[tokio::test]
#[serial_test::parallel(env)]
async fn test_ss15_a_supervised_launchers_exit_0_settles_as_a_wait_for_the_manager()
-> anyhow::Result<()> {
    let (executor, store, supervised) =
        create_executor_session_with_status(SessionStatus::Running).await?;
    let unsupervised = store.create_session(&make_request()).await?.pop().expect("a session");
    let mut row = store.get_session(&unsupervised).await?.expect("the session exists");
    row.session.status = SessionStatus::Running;
    store.update_session(&unsupervised, &row).await?;

    let obligations =
        SessionObligationStore::for_database(executor.db.as_ref(), &TenantContext::default());
    obligations.admit_start(&managed_obligation(&supervised)).await?;
    assert!(obligations.supervises(&supervised).await?);
    assert!(!obligations.supervises(&unsupervised).await?);

    let (status, events) = settle_zero_exit(&executor, &store, &supervised).await?;
    assert_eq!(
        status,
        SessionStatus::Interrupted,
        "never `completed`: {events:?}"
    );
    assert_eq!(
        statuses(&events).last(),
        Some(&SessionStatus::Interrupted),
        "{events:?}"
    );
    assert!(
        !statuses(&events).contains(&SessionStatus::Completed),
        "no `completed` is published: {events:?}"
    );
    let position = |found: &dyn Fn(&SessionEvent) -> bool| events.iter().position(found);
    let error = position(&|event| {
        matches!(event, SessionEvent::Error(error)
            if error.message == ZERO_EXIT_WITHOUT_PROOF_REASON.as_bytes())
    });
    let park = position(&|event| {
        matches!(event, SessionEvent::SessionAwaitingInput(park)
            if park.request == ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.as_bytes())
    });
    let kind = position(&|event| {
        matches!(event, SessionEvent::SessionAwaitingInputKind(kind)
            if kind.kind == ah_rest_api_contract::AwaitingInputKind::TurnEnded
                && kind.request == ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.as_bytes())
    });
    let interrupted = position(&|event| {
        matches!(event, SessionEvent::Status(status)
            if status.status == SessionStatus::Interrupted)
    });
    assert!(
        matches!(
            (error, park, kind, interrupted),
            (Some(e), Some(p), Some(k), Some(i)) if e < p && p < k && k < i
        ),
        "the wait precedes the status: {error:?} {park:?} {kind:?} {interrupted:?} {events:?}"
    );
    assert_eq!(
        obligations
            .get(&supervised)
            .await?
            .expect("the obligation exists")
            .desired_progress(),
        DesiredProgress::Progressing,
        "the obligation stays open"
    );

    // Negative control: no obligation, so the zero exit is the outcome it
    // was before SS-15.
    let (status, events) = settle_zero_exit(&executor, &store, &unsupervised).await?;
    assert_eq!(status, SessionStatus::Completed, "{events:?}");
    assert_eq!(statuses(&events).last(), Some(&SessionStatus::Completed));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, SessionEvent::SessionAwaitingInput(_))),
        "an unsupervised session does not wait: {events:?}"
    );
    Ok(())
}
