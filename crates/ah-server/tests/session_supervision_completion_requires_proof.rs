// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision SS-2, §8 and §14 invariant 2, M3 verification
//! entry `test_session_supervision_completion_requires_proof`: a zero exit,
//! a closed PTY, the end of a recorder's stream, a lost recorder and a daemon
//! restart do not complete an active supervised session, while each
//! capability-specific proof and an authorized terminal action do. An ACP
//! session has no self-completion path (SS-16): only an authorized terminal
//! action closes it. A supervised ACP session's exit 0 without a completion
//! proof is a wait for the manager (SS-15): the bridge parks it awaiting
//! input with that reason and publishes it `interrupted`, never `completed`.
//!
//! Real boundaries:
//! - the production recovery capability registry, every entry of it;
//! - the session obligation ledger on a real SQLite database, where a
//!   managed obligation records the registry revision of its capability, and
//!   where terminal state is committed through `commit_terminal`;
//! - the daemon's recording aggregator, driven over a real IPC socket by the
//!   frames a recorder sends (its agent's exit status, its PTY's close, the
//!   end of its stream), its disconnect marker, and a second aggregator over
//!   the same recordings and database standing in for the restarted daemon;
//! - the REST server's ACP bridge, spawning a real child process that speaks
//!   ACP over stdio, and the events it writes to a real in-memory REST
//!   session store, folded by the inbox's own `WaitFold`.
//!
//! Not real, and why: the ACP agent is a POSIX shell script that answers
//! `initialize`, `session/new` and `session/prompt` with fixed JSON-RPC
//! responses, and in one mode then waits for its next prompt as an ACP agent
//! does, in another exits 3 after its turn. What is under test is the
//! bridge's classification of how the agent ended, not an agent's behaviour,
//! and a third-party ACP agent would
//! need an LLM endpoint to reach its turn end. The recorder is not run as a
//! process: the test writes the frames a recorder writes to the daemon's
//! real socket.

#![cfg(unix)]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ah_core::task_manager_wire::{RegisterSessionPayload, TaskManagerMessage};
use ah_domain_types::session_supervision::{
    ProcessTermination, RecoveryEvidenceClass, TerminalObservation, ZERO_EXIT_WITHOUT_PROOF_REASON,
    ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST,
};
use ah_domain_types::{
    ActivationPayloadIdentity, ActivationPayloadSource, AgentSoftware, AhrImportMode,
    AuthorizedTerminalAcceptance, CompletionAcceptance, CompletionProof, DesiredProgress,
    Initiator, InitiatorKind, ObservedExecution, SessionObligationState, TerminalAction,
    TerminalActionKind, TerminalTransitionEvidence,
};
use ah_ipc::IpcListener;
use ah_local_db::{
    Database, NativeSessionIdentities, NewSessionObligation, RedactedLaunchCapsule,
    RuntimePayloadClassification, SessionObligationStore, SessionRecord, SessionStore,
    TenantContext,
};
use ah_recovery_capability::{
    Backend, CompletionProofKind, CompletionRefusal, CompletionVerdict, RecoveryCapability,
    SupervisedExecutionEnd, judge_execution_end, registry,
};
use ah_rest_api_contract::{SessionEvent, SessionStatus};
use ah_rest_server::acp_bridge::{AcpAgentSpawnConfig, AcpBridge, AcpSupervision};
use ah_rest_server::inbox::WaitFold;
use ah_rest_server::models::{
    InMemorySessionStore, SessionEventObserver, SessionStore as RestSessionStore,
};
use ah_server::recorder::RecordingAggregator;
use tokio::io::AsyncWriteExt;

/// The unique log of one test run; failures are collected and reported with
/// the log's path and size rather than inline.
struct Log {
    path: PathBuf,
    lines: Vec<String>,
    failures: Vec<String>,
}

impl Log {
    fn new(test_name: &str) -> Self {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-server");
        std::fs::create_dir_all(&root).expect("create the test log directory");
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after the epoch")
            .as_nanos();
        Self {
            path: root.join(format!("{test_name}-{}-{nonce}.log", std::process::id())),
            lines: vec![format!("test={test_name}")],
            failures: Vec::new(),
        }
    }

    fn line(&mut self, line: impl Into<String>) {
        self.lines.push(line.into());
    }

    fn check(&mut self, ok: bool, what: impl Into<String>) {
        let what = what.into();
        self.lines.push(format!("{} {what}", if ok { "ok" } else { "FAIL" }));
        if !ok {
            self.failures.push(what);
        }
    }

    fn finish(self) {
        let mut body = self.lines.join("\n");
        body.push('\n');
        std::fs::write(&self.path, &body).expect("write the test log");
        if !self.failures.is_empty() {
            panic!(
                "{} check(s) failed, first: {}; log {} ({} bytes)",
                self.failures.len(),
                self.failures[0],
                self.path.display(),
                body.len()
            );
        }
    }
}

const EPOCH: u64 = 0;

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

fn initiator(session_id: &str) -> Initiator {
    Initiator {
        kind: InitiatorKind::Developer,
        principal_id: "developer:test".to_string(),
        session_id: Some(session_id.to_string()),
        granted_scope: "session.cancel".to_string(),
        request_channel: "rest".to_string(),
        causation_event_id: format!("event:{session_id}:cancel"),
    }
}

fn cancel_action(session_id: &str) -> TerminalAction {
    TerminalAction {
        kind: TerminalActionKind::Cancel,
        action_id: format!("action:{session_id}"),
        authorization_id: format!("authorization:{session_id}"),
        initiator: initiator(session_id),
        source_execution_fenced: true,
    }
}

fn proof_of(kind: CompletionProofKind, session_id: &str) -> Option<CompletionProof> {
    let proof_id = format!("proof:{session_id}:{kind:?}");
    match kind {
        CompletionProofKind::ProtocolTerminal => Some(CompletionProof::ProtocolTerminal {
            proof_id,
            session_identity: format!("acp:{session_id}"),
            execution_epoch: EPOCH,
        }),
        CompletionProofKind::ProviderTerminalJob => Some(CompletionProof::ProviderTerminalJob {
            proof_id,
            job_identity: format!("job:{session_id}"),
            execution_epoch: EPOCH,
        }),
        CompletionProofKind::NativeFinalResult => Some(CompletionProof::NativeFinalResult {
            proof_id,
            native_identity: format!("native:{session_id}"),
            execution_epoch: EPOCH,
        }),
        CompletionProofKind::AuthorizedTerminalDecision => None,
    }
}

/// The observations SS-2 says are never completion by themselves.
fn insufficient_observations() -> Vec<TerminalObservation> {
    vec![
        TerminalObservation::ProcessExited {
            termination: ProcessTermination::Exited { code: 0 },
        },
        TerminalObservation::PtyClosed { exit_code: Some(0) },
        TerminalObservation::PtyClosed { exit_code: None },
        TerminalObservation::RecorderEndOfStream,
        TerminalObservation::RecorderDisconnected,
        TerminalObservation::DaemonRestarted,
        TerminalObservation::TurnEnded {
            signal: "acp:session/prompt stopReason=end_turn".to_string(),
        },
    ]
}

fn is_not_completion(verdict: &CompletionVerdict) -> bool {
    matches!(
        verdict,
        CompletionVerdict::Refused {
            refusal: CompletionRefusal::NotCompletionEvidence { .. }
        }
    )
}

fn entry(software: AgentSoftware, backend: Backend) -> &'static RecoveryCapability {
    registry()
        .classification(software, backend)
        .unwrap_or_else(|refusal| panic!("{software:?} {backend:?}: {refusal:?}"))
}

fn admission(session_id: &str, capability_revision: &str) -> NewSessionObligation {
    let state = SessionObligationState::new(
        session_id,
        EPOCH,
        DesiredProgress::Progressing,
        ObservedExecution::Live,
    )
    .expect("a valid open state");
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: Some(format!("branch:{session_id}")),
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:completion-requires-proof".to_string(),
        state,
        profile_generation: 1,
        agent_software: AgentSoftware::Claude,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=fixture-1".to_string(),
        capability_revision: capability_revision.to_string(),
        // The identities the proofs below name: `commit_terminal` refuses a
        // proof that names no identity the obligation recorded (SS-14).
        native_identities: NativeSessionIdentities {
            native_session_id: Some(format!("native:{session_id}")),
            acp_session_id: Some(format!("acp:{session_id}")),
            provider_job_id: Some(format!("job:{session_id}")),
            ..Default::default()
        },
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

/// The terminal state a completion proof commits, with the capability's
/// verdict as the acceptance's `capability_accepts_proof`.
fn completion_state(
    session_id: &str,
    proof: CompletionProof,
    verdict: &CompletionVerdict,
    capability_revision: &str,
) -> Result<SessionObligationState, String> {
    let proof_id = match &proof {
        CompletionProof::ProtocolTerminal { proof_id, .. }
        | CompletionProof::ProviderTerminalJob { proof_id, .. }
        | CompletionProof::NativeFinalResult { proof_id, .. } => proof_id.clone(),
    };
    let mut state = SessionObligationState::new(
        session_id,
        EPOCH,
        DesiredProgress::Progressing,
        ObservedExecution::Absent,
    )
    .expect("a valid open state");
    state
        .transition_desired_progress(
            DesiredProgress::Terminal,
            Some(TerminalTransitionEvidence::Completion {
                acceptance: CompletionAcceptance {
                    ah_session_id: session_id.to_string(),
                    accepted_execution_epoch: EPOCH,
                    proof,
                    capability_revision: capability_revision.to_string(),
                    capability_acceptance_id: format!("capability-acceptance:{session_id}"),
                    accepted_capability_revision: capability_revision.to_string(),
                    accepted_proof_id: proof_id,
                    capability_accepts_proof: verdict.is_accepted(),
                    durable_acceptance_event_id: format!("event:{session_id}:terminal"),
                    result_history_durability_evidence_id: format!("durability:{session_id}"),
                    result_and_history_writes_durable: true,
                    staleness_decision_id: format!("staleness:{session_id}"),
                    no_newer_claim_or_input: true,
                    publisher_fencing_decision_id: format!("publisher-fence:{session_id}"),
                    all_publishers_fenced_or_absent: true,
                },
            }),
        )
        .map_err(|error| error.to_string())?;
    Ok(state)
}

fn authorized_state(session_id: &str, verdict: &CompletionVerdict) -> SessionObligationState {
    let action = cancel_action(session_id);
    let mut state = SessionObligationState::new(
        session_id,
        EPOCH,
        DesiredProgress::Progressing,
        ObservedExecution::Absent,
    )
    .expect("a valid open state");
    state
        .transition_desired_progress(
            DesiredProgress::Terminal,
            Some(TerminalTransitionEvidence::AuthorizedAction {
                acceptance: AuthorizedTerminalAcceptance {
                    ah_session_id: session_id.to_string(),
                    accepted_execution_epoch: EPOCH,
                    accepted_authorization_id: action.authorization_id.clone(),
                    action,
                    authorization_acceptance_id: format!("authorization-acceptance:{session_id}"),
                    authorization_confirmed: verdict.is_accepted(),
                    durable_acceptance_event_id: format!("event:{session_id}:cancel"),
                    staleness_decision_id: format!("staleness:{session_id}:cancel"),
                    no_newer_claim_or_input: true,
                    publisher_fencing_decision_id: format!("publisher-fence:{session_id}:cancel"),
                    all_publishers_fenced_or_absent: true,
                },
            }),
        )
        .expect("a valid authorized terminal transition");
    state
}

async fn open_session(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
    capability_revision: Option<&str>,
) {
    SessionStore::new(db.pool(), tenant)
        .insert(&SessionRecord::new(
            session_id,
            "running",
            "2026-11-19T00:00:00Z",
        ))
        .await
        .expect("insert the session row");
    if let Some(revision) = capability_revision {
        SessionObligationStore::new(db.pool(), tenant)
            .admit_start(&admission(session_id, revision))
            .await
            .expect("admit the managed obligation");
    }
}

async fn desired_progress(
    db: &Database,
    tenant: &TenantContext,
    session_id: &str,
) -> DesiredProgress {
    SessionObligationStore::new(db.pool(), tenant)
        .get(session_id)
        .await
        .expect("read the obligation")
        .expect("the obligation exists")
        .desired_progress()
}

/// Wait until `aggregator` has judged `count` ends of `session_id`.
async fn judged_ends(
    aggregator: &RecordingAggregator,
    session_id: &str,
    count: usize,
) -> Vec<SupervisedExecutionEnd> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let ends = aggregator.supervised_execution_ends(session_id);
        if ends.len() >= count || Instant::now() > deadline {
            return ends;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Serve one recorder connection on `sock_path`, write `frames` to it and
/// close it.
async fn drive_recorder(
    aggregator: &RecordingAggregator,
    listener: &mut IpcListener,
    sock_path: &Path,
    session_id: &str,
    frames: Vec<TaskManagerMessage>,
) {
    let accept = listener.accept_with_peer();
    let mut client = ah_ipc::connect(sock_path).await.expect("connect to the daemon");
    let (stream, peer) = accept.await.expect("accept the recorder");
    let served = aggregator.clone();
    let server = tokio::spawn(async move { served.handle_connection_from(stream, peer).await });
    TaskManagerMessage::RegisterSession(RegisterSessionPayload {
        session_id: session_id.as_bytes().to_vec(),
        last_event_seq: 0,
    })
    .write_to(&mut client)
    .await
    .expect("register the session");
    TaskManagerMessage::SessionEvent(SessionEvent::status(SessionStatus::Running, 1))
        .write_to(&mut client)
        .await
        .expect("report running");
    for frame in frames {
        frame.write_to(&mut client).await.expect("write a recorder frame");
    }
    client.shutdown().await.ok();
    drop(client);
    server.await.expect("join the connection").expect("serve the connection");
}

/// The script of a minimal ACP agent: it answers `initialize`,
/// `session/new` and `session/prompt`, then exits 0. In mode `stop` it ends
/// the prompt turn with `stopReason: end_turn` first; in mode `wait` it ends
/// the turn and then waits for its next prompt until stdin closes; in mode
/// `crash` it ends the turn and then exits 3 unasked; in mode `exit` it
/// exits without answering the prompt.
const ACP_AGENT_SCRIPT: &str = r#"
read -r line
printf '%s\n' '{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":1,"agentCapabilities":{}}}'
read -r line
printf '%s\n' '{"jsonrpc":"2.0","id":2,"result":{"sessionId":"agent-session-1"}}'
read -r line
if [ "$1" = stop ] || [ "$1" = wait ] || [ "$1" = crash ]; then
  printf '%s\n' '{"jsonrpc":"2.0","id":3,"result":{"stopReason":"end_turn"}}'
fi
if [ "$1" = wait ]; then
  # An ACP agent waits for its next prompt after a turn: read until the
  # bridge closes stdin, or until the bridge stops the process.
  while read -r line; do :; done
fi
if [ "$1" = crash ]; then
  exit 3
fi
exit 0
"#;

/// Every event the bridge writes to the store, in order.
#[derive(Default)]
struct RecordedEvents(std::sync::Mutex<Vec<SessionEvent>>);

impl SessionEventObserver for RecordedEvents {
    fn observe(&self, _session_id: &str, event: &SessionEvent) {
        self.0.lock().expect("recorded events").push(event.clone());
    }
}

impl RecordedEvents {
    fn snapshot(&self) -> Vec<SessionEvent> {
        self.0.lock().expect("recorded events").clone()
    }

    fn statuses(&self) -> Vec<SessionStatus> {
        self.snapshot()
            .into_iter()
            .filter_map(|event| match event {
                SessionEvent::Status(status) => Some(status.status),
                _ => None,
            })
            .collect()
    }

    /// Whether the bridge parked the session under `request`: the legacy
    /// park and its `TurnEnded` kind (`SessionEvent::awaiting_input_pair`).
    fn parked_under(&self, request: &str) -> bool {
        let events = self.snapshot();
        events.iter().any(|event| {
            matches!(event, SessionEvent::SessionAwaitingInput(park) if park.request == request.as_bytes())
        }) && events.iter().any(|event| {
            matches!(
                event,
                SessionEvent::SessionAwaitingInputKind(kind)
                    if kind.kind == ah_rest_api_contract::AwaitingInputKind::TurnEnded
                        && kind.request == request.as_bytes()
            )
        })
    }

    /// Whether the bridge parked the session on a turn end (SS-11).
    fn parked_on_turn_end(&self) -> bool {
        self.parked_under(ah_rest_server::acp_bridge::ACP_TURN_END_REQUEST)
    }

    /// Whether the bridge parked the session on an exit 0 without a
    /// completion proof (SS-15), with the reason as the session's error.
    fn parked_on_exit_without_proof(&self) -> bool {
        self.parked_under(ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST)
            && self.snapshot().iter().any(|event| {
                matches!(event, SessionEvent::Error(error)
                    if error.message == ZERO_EXIT_WITHOUT_PROOF_REASON.as_bytes())
            })
    }
}

/// The ACP session run by [`run_acp_agent`]: how its execution ended and
/// what the bridge wrote for it.
struct AcpRun {
    end: ah_rest_server::acp_bridge::AcpExecutionEnd,
    events: Arc<RecordedEvents>,
    /// The bridge's state while the agent waited after its turn (`wait`
    /// mode only): whether the execution end was published, and the
    /// statuses written by then.
    while_waiting: Option<(bool, Vec<SessionStatus>)>,
}

async fn run_acp_agent(
    script: &Path,
    working_dir: &Path,
    session_id: &str,
    mode: &str,
    supervision: Option<AcpSupervision>,
) -> AcpRun {
    let store: Arc<dyn RestSessionStore> = Arc::new(InMemorySessionStore::new());
    let events = Arc::new(RecordedEvents::default());
    assert!(
        store.add_event_observer(events.clone()),
        "the store takes observers"
    );
    let bridge = AcpBridge::new(store);
    let handle = bridge
        .spawn_agent(AcpAgentSpawnConfig {
            launch_command: ah_domain_types::AcpLaunchCommand {
                binary: PathBuf::from("sh"),
                args: vec![script.display().to_string(), mode.to_string()],
            },
            working_dir: working_dir.to_path_buf(),
            session_id: session_id.to_string(),
            prompt: "finish the task".to_string(),
            protocol_version: 1,
            supervision,
        })
        .await
        .expect("spawn the ACP agent");
    let mut while_waiting = None;
    if mode == "wait" {
        // The turn ends, and the agent keeps waiting for its next prompt.
        let deadline = Instant::now() + Duration::from_secs(30);
        while !events.parked_on_turn_end() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        // Give a bridge that would still end the execution on the turn end
        // the time to do so. A bridge that leaves its IO loop on the turn
        // end gives the still-running agent 5 s to exit before it kills it
        // and publishes the end, so the window must be longer than that:
        // with 1.5 s, the mutant that breaks out of the loop on a turn end
        // went unseen (2026-11-21).
        let published = tokio::time::timeout(Duration::from_secs(7), handle.execution_end())
            .await
            .is_ok();
        while_waiting = Some((published, events.statuses()));
        handle.kill().await.expect("stop the waiting ACP agent");
    }
    let end = tokio::time::timeout(Duration::from_secs(30), handle.execution_end())
        .await
        .expect("the ACP execution ends within 30 s")
        .expect("the bridge classified the execution's end");
    AcpRun {
        end,
        events,
        while_waiting,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn test_session_supervision_completion_requires_proof() {
    let mut log = Log::new("test_session_supervision_completion_requires_proof");
    let registry = registry();

    // ---------------------------------------------------------------------
    // 1. Every registry entry: no insufficient observation completes; every
    //    proof kind it accepts does; a kind it does not accept does not.
    // ---------------------------------------------------------------------
    let mut kinds_used = BTreeSet::new();
    let mut accepted = 0usize;
    let mut refused_kinds = 0usize;
    for entry in registry.entries() {
        let key = entry.key.to_string();
        for observation in insufficient_observations() {
            let verdict = entry.evaluate_completion(&observation);
            log.check(
                is_not_completion(&verdict),
                format!("{key}: {observation} is not completion ({verdict:?})"),
            );
        }
        for kind in [
            CompletionProofKind::ProtocolTerminal,
            CompletionProofKind::ProviderTerminalJob,
            CompletionProofKind::NativeFinalResult,
            CompletionProofKind::AuthorizedTerminalDecision,
        ] {
            let observation = match proof_of(kind, "s") {
                Some(proof) => TerminalObservation::CompletionProof { proof },
                None => TerminalObservation::AuthorizedTerminalAction {
                    action: cancel_action("s"),
                },
            };
            let verdict = entry.evaluate_completion(&observation);
            if entry.completion.accepted_proofs.contains(&kind) {
                kinds_used.insert(kind);
                log.check(
                    verdict
                        == CompletionVerdict::Accepted {
                            kind,
                            capability_revision: entry.revision_id(),
                        },
                    format!("{key}: an accepted {kind:?} completes ({verdict:?})"),
                );
                accepted += 1;
            } else {
                log.check(
                    matches!(
                        verdict,
                        CompletionVerdict::Refused {
                            refusal: CompletionRefusal::ProofKindNotAccepted { .. }
                        }
                    ),
                    format!("{key}: an unaccepted {kind:?} does not complete ({verdict:?})"),
                );
                refused_kinds += 1;
            }
        }
        // A proof without its identity is no proof.
        let empty = TerminalObservation::CompletionProof {
            proof: CompletionProof::ProtocolTerminal {
                proof_id: "p".to_string(),
                session_identity: " ".to_string(),
                execution_epoch: EPOCH,
            },
        };
        log.check(
            !entry.evaluate_completion(&empty).is_accepted(),
            format!("{key}: a proof without a session identity does not complete"),
        );
    }
    log.line(format!(
        "{} entries; proof kinds the registry uses: {kinds_used:?}; {accepted} accepted, \
         {refused_kinds} refused kind checks",
        registry.entries().len()
    ));
    // Vacuity guard: the registry's proof kinds are all exercised, and they
    // are the two the §6 baseline declares (cloud provider terminal job,
    // authorized decision on every entry). Since 2026-11-23 no entry accepts
    // a protocol terminal proof: an ACP session has no self-completion path
    // (SS-16).
    log.check(
        kinds_used
            == BTreeSet::from([
                CompletionProofKind::ProviderTerminalJob,
                CompletionProofKind::AuthorizedTerminalDecision,
            ]),
        format!("the registry's proof kinds are {kinds_used:?}"),
    );
    let acp_entries: Vec<_> = registry
        .entries()
        .iter()
        .filter(|entry| entry.key.backend == Backend::AcpAdapter)
        .collect();
    log.check(
        !acp_entries.is_empty()
            && acp_entries.iter().all(|entry| {
                entry.completion.accepted_proofs
                    == vec![CompletionProofKind::AuthorizedTerminalDecision]
            }),
        format!(
            "every one of the {} ACP entries completes only by an authorized terminal action",
            acp_entries.len()
        ),
    );
    log.check(
        accepted >= registry.entries().len() && refused_kinds > 0,
        "both arms ran",
    );
    // An unknown revision accepts no proof, but an authorized action still
    // closes the obligation (SS-2 items 2 and 3).
    let unknown = judge_execution_end(
        registry,
        "unknown#r1+sha256:00",
        TerminalObservation::CompletionProof {
            proof: proof_of(CompletionProofKind::ProtocolTerminal, "s").expect("a proof"),
        },
    );
    log.check(
        matches!(
            unknown.verdict,
            CompletionVerdict::Refused {
                refusal: CompletionRefusal::CapabilityUnresolved { .. }
            }
        ),
        format!(
            "an unknown revision accepts no proof ({:?})",
            unknown.verdict
        ),
    );
    log.check(
        judge_execution_end(
            registry,
            "unknown#r1+sha256:00",
            TerminalObservation::AuthorizedTerminalAction {
                action: cancel_action("s"),
            },
        )
        .obligation_may_close(),
        "an authorized action closes whatever the revision",
    );

    // ---------------------------------------------------------------------
    // 2. The ledger commits terminal state only on the capability's verdict.
    // ---------------------------------------------------------------------
    let db = Database::open_in_memory().await.expect("open the daemon database");
    let tenant = TenantContext::default();
    let obligations = SessionObligationStore::new(db.pool(), &tenant);
    let acp = entry(AgentSoftware::Claude, Backend::AcpAdapter);
    let cloud = entry(AgentSoftware::CloudCodex, Backend::Cloud);
    let native = entry(AgentSoftware::Claude, Backend::NativeCli);
    let mut committed = 0usize;
    for (session_id, capability, kind) in [(
        "ledger-cloud",
        cloud,
        CompletionProofKind::ProviderTerminalJob,
    )] {
        let revision = capability.revision_id();
        open_session(&db, &tenant, session_id, Some(&revision)).await;
        let proof = proof_of(kind, session_id).expect("a proof kind");
        let verdict = judge_execution_end(
            registry,
            &revision,
            TerminalObservation::CompletionProof {
                proof: proof.clone(),
            },
        )
        .verdict;
        let state = completion_state(session_id, proof, &verdict, &revision)
            .expect("an accepted proof builds terminal state");
        let ok = obligations.commit_terminal(&state, 0).await.expect("commit terminal");
        log.check(ok, format!("{session_id}: the accepted {kind:?} commits"));
        log.check(
            desired_progress(&db, &tenant, session_id).await == DesiredProgress::Terminal,
            format!("{session_id}: the obligation is terminal"),
        );
        committed += usize::from(ok);
    }
    // The native entry accepts no protocol proof: its verdict cannot build
    // terminal state, so nothing is committed and the obligation stays open.
    {
        let session_id = "ledger-native-protocol";
        let revision = native.revision_id();
        open_session(&db, &tenant, session_id, Some(&revision)).await;
        let proof = proof_of(CompletionProofKind::ProtocolTerminal, session_id).expect("proof");
        let verdict = judge_execution_end(
            registry,
            &revision,
            TerminalObservation::CompletionProof {
                proof: proof.clone(),
            },
        )
        .verdict;
        log.check(
            !verdict.is_accepted(),
            "the native entry refuses a protocol proof",
        );
        log.check(
            completion_state(session_id, proof, &verdict, &revision).is_err(),
            "a refused verdict builds no terminal state",
        );
        log.check(
            desired_progress(&db, &tenant, session_id).await == DesiredProgress::Progressing,
            "the native obligation stays open",
        );
        // An authorized cancellation closes it.
        let verdict = judge_execution_end(
            registry,
            &revision,
            TerminalObservation::AuthorizedTerminalAction {
                action: cancel_action(session_id),
            },
        )
        .verdict;
        let ok = obligations
            .commit_terminal(&authorized_state(session_id, &verdict), 0)
            .await
            .expect("commit the authorized cancellation");
        log.check(ok, "the authorized cancellation commits");
        committed += usize::from(ok);
    }
    // SS-16: the ACP entry refuses a protocol terminal proof naming its own
    // ACP session, and `commit_terminal` judges it again and refuses it even
    // when the acceptance claims the revision accepts it (SS-14). Only an
    // authorized terminal action closes the ACP obligation.
    {
        let session_id = "ledger-acp";
        let revision = acp.revision_id();
        open_session(&db, &tenant, session_id, Some(&revision)).await;
        let proof = proof_of(CompletionProofKind::ProtocolTerminal, session_id).expect("proof");
        let verdict = judge_execution_end(
            registry,
            &revision,
            TerminalObservation::CompletionProof {
                proof: proof.clone(),
            },
        )
        .verdict;
        log.check(
            matches!(
                &verdict,
                CompletionVerdict::Refused {
                    refusal: CompletionRefusal::ProofKindNotAccepted {
                        kind: CompletionProofKind::ProtocolTerminal,
                        ..
                    }
                }
            ),
            format!("the ACP entry refuses a protocol terminal proof ({verdict:?})"),
        );
        let claimed = CompletionVerdict::Accepted {
            kind: CompletionProofKind::ProtocolTerminal,
            capability_revision: revision.clone(),
        };
        let state = completion_state(session_id, proof, &claimed, &revision)
            .expect("a claimed acceptance builds terminal state");
        let refused = obligations.commit_terminal(&state, 0).await;
        log.check(
            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
            format!(
                "commit_terminal refuses the ACP protocol proof whatever the acceptance claims \
                 ({refused:?})"
            ),
        );
        log.check(
            desired_progress(&db, &tenant, session_id).await == DesiredProgress::Progressing,
            "the ACP obligation stays open",
        );
        let verdict = judge_execution_end(
            registry,
            &revision,
            TerminalObservation::AuthorizedTerminalAction {
                action: cancel_action(session_id),
            },
        )
        .verdict;
        let ok = obligations
            .commit_terminal(&authorized_state(session_id, &verdict), 0)
            .await
            .expect("commit the authorized cancellation of the ACP session");
        log.check(ok, "the authorized cancellation closes the ACP session");
        committed += usize::from(ok);
    }
    log.check(
        committed == 3,
        format!("{committed} terminal commits, expected 3"),
    );

    // ---------------------------------------------------------------------
    // 3. The daemon's recorder: exit 0, PTY close, end of stream, lost
    //    recorder and daemon restart leave a supervised obligation open.
    // ---------------------------------------------------------------------
    let tmp = tempfile::tempdir().expect("create the recordings root");
    let recordings = tmp.path().join("recordings");
    std::fs::create_dir_all(&recordings).expect("create the recordings directory");
    let supervised = "rec-supervised";
    let unsupervised = "rec-unsupervised";
    let native_revision = native.revision_id();
    open_session(&db, &tenant, supervised, Some(&native_revision)).await;
    open_session(&db, &tenant, unsupervised, None).await;
    let aggregator = RecordingAggregator::with_recordings_index_and_graces_for_tests(
        recordings.clone(),
        Some(db.pool().clone()),
        Duration::from_millis(10),
        Duration::from_secs(3600),
    );
    let sock_path = tmp.path().join("daemon.sock");
    let mut listener = IpcListener::bind(&sock_path).expect("bind the daemon socket");
    for session_id in [supervised, unsupervised] {
        drive_recorder(
            &aggregator,
            &mut listener,
            &sock_path,
            session_id,
            vec![
                TaskManagerMessage::ExitStatus(0),
                TaskManagerMessage::PtyExit(0),
            ],
        )
        .await;
    }
    let ends = judged_ends(&aggregator, supervised, 4).await;
    for end in &ends {
        log.line(format!(
            "recorder judged {}: {:?} evidence {:?}",
            end.observation,
            end.verdict,
            end.evidence.as_ref().map(|e| e.class())
        ));
    }
    let observed: Vec<&str> = ends.iter().map(|end| end.observation.kind_name()).collect();
    log.check(
        observed
            == [
                "process_exited",
                "pty_closed",
                "recorder_end_of_stream",
                "recorder_disconnected",
            ],
        format!("the recorder judged {observed:?}"),
    );
    log.check(
        ends.iter().all(|end| {
            is_not_completion(&end.verdict)
                && !end.obligation_may_close()
                && end.capability_revision == native_revision
        }),
        "no recorder observation may close the obligation",
    );
    // Exit 0 without proof is not completion (above) and not OOM or crash
    // evidence; it is a wait for the manager (SS-15), so its evidence is its
    // own class, with no cause, that waits for the operator.
    for (index, what) in [(0, "exit 0"), (1, "PTY closed with status 0")] {
        let evidence = ends.get(index).and_then(|end| end.evidence.as_ref());
        log.check(
            evidence.map(|e| e.class()) == Some(RecoveryEvidenceClass::ZeroExitWithoutProof)
                && evidence.is_some_and(|e| {
                    e.recovery_cause().is_none()
                        && e.oom_source().is_none()
                        && e.class().waits_for_operator()
                }),
            format!(
                "{what} without proof is a zero exit that waits for the operator, with no \
                 recovery cause, not OOM or crash ({:?})",
                evidence.map(|e| (e.class(), e.recovery_cause()))
            ),
        );
    }
    log.check(
        ends.iter().skip(2).all(|end| {
            end.evidence.as_ref().map(|e| e.class()) == Some(RecoveryEvidenceClass::Ambiguous)
        }),
        "a recorder's end of stream or loss leaves liveness ambiguous",
    );
    log.check(
        desired_progress(&db, &tenant, supervised).await == DesiredProgress::Progressing,
        "the supervised obligation stays open after the recorder's end",
    );
    // Negative control: a session without an obligation is not judged; its
    // recorder's end is handled as before.
    log.check(
        aggregator.supervised_execution_ends(unsupervised).is_empty(),
        "an unsupervised session is not judged",
    );

    // The daemon restarts: a second aggregator over the same recordings finds
    // a session whose recorder never returned.
    let restarted_id = "rec-restarted";
    open_session(&db, &tenant, restarted_id, Some(&native_revision)).await;
    let before_restart = RecordingAggregator::with_recordings_index_and_graces_for_tests(
        recordings.clone(),
        Some(db.pool().clone()),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
    );
    let restart_sock = tmp.path().join("daemon-before-restart.sock");
    let mut restart_listener = IpcListener::bind(&restart_sock).expect("bind");
    drive_recorder(
        &before_restart,
        &mut restart_listener,
        &restart_sock,
        restarted_id,
        Vec::new(),
    )
    .await;
    drop(before_restart);
    let after_restart = RecordingAggregator::with_recordings_index_and_graces_for_tests(
        recordings.clone(),
        Some(db.pool().clone()),
        Duration::from_secs(3600),
        Duration::from_secs(3600),
    );
    let marked = after_restart.mark_stale_recordings_interrupted_for_tests().await;
    let restart_ends = after_restart.supervised_execution_ends(restarted_id);
    log.line(format!("restart marked {marked}; judged {restart_ends:?}"));
    log.check(
        restart_ends.len() == 1
            && restart_ends[0].observation == TerminalObservation::DaemonRestarted
            && is_not_completion(&restart_ends[0].verdict),
        "the daemon restart is judged and is not completion",
    );
    log.check(
        desired_progress(&db, &tenant, restarted_id).await == DesiredProgress::Progressing,
        "the obligation stays open across the daemon restart",
    );

    // ---------------------------------------------------------------------
    // 4. The ACP bridge: a turn end is a wait for the operator (SS-11): it
    //    parks the session and publishes no status; a supervised session's
    //    exit 0 is a wait for the manager (SS-15): it parks the session with
    //    that reason and publishes `interrupted`, never `completed`; neither
    //    closes a supervised obligation, and nothing an ACP session observes
    //    completes it (SS-16, part 2).
    // ---------------------------------------------------------------------
    let script = tmp.path().join("acp-agent.sh");
    std::fs::write(&script, ACP_AGENT_SCRIPT).expect("write the ACP agent script");
    let acp_supervision = AcpSupervision {
        capability_revision: acp.revision_id(),
    };
    let waited = run_acp_agent(
        &script,
        tmp.path(),
        "acp-supervised-wait",
        "wait",
        Some(acp_supervision.clone()),
    )
    .await;
    log.line(format!(
        "ACP turn end, agent waiting, then stopped: {:?}; while waiting: {:?}; events: {:?}",
        waited.end,
        waited.while_waiting,
        waited.events.snapshot()
    ));
    log.check(
        waited.events.parked_on_turn_end(),
        "the turn end parks the session with the awaiting-input pair (kind TurnEnded)",
    );
    log.check(
        waited.while_waiting == Some((false, vec![SessionStatus::Running])),
        format!(
            "while the agent waits after its turn the execution has not ended and no status \
             but running was published: {:?}",
            waited.while_waiting
        ),
    );
    let waiting = WaitFold::of(waited.events.snapshot().iter())
        .waiting_in(Some(&SessionStatus::Running))
        .map(|waiting| format!("{:?}", waiting.kind));
    log.check(
        waiting.as_deref() == Some("EndedTurn"),
        format!("the inbox fold keeps the turn end as an ended-turn wait: {waiting:?}"),
    );
    log.check(
        waited.end.wire_status == SessionStatus::Stopped
            && waited.events.statuses() == vec![SessionStatus::Running, SessionStatus::Stopped],
        format!(
            "a stop of the waiting agent publishes stopped, never completed: {:?}",
            waited.events.statuses()
        ),
    );
    let after_stop = WaitFold::of(waited.events.snapshot().iter())
        .waiting_in(Some(&SessionStatus::Stopped))
        .map(|waiting| format!("{:?}", waiting.kind));
    log.check(
        after_stop.as_deref() == Some("EndedTurn"),
        format!("the turn end's wait outlives the stop: {after_stop:?}"),
    );
    log.check(
        waited.end.observations.first()
            == Some(&TerminalObservation::TurnEnded {
                signal: "acp:session/prompt stopReason=end_turn".to_string(),
            })
            && waited.end.supervised.len() == waited.end.observations.len()
            && !waited.end.obligation_may_close(),
        "neither the turn end nor the stop of the waiting agent closes the obligation",
    );
    let run = run_acp_agent(
        &script,
        tmp.path(),
        "acp-supervised-stop",
        "stop",
        Some(acp_supervision.clone()),
    )
    .await;
    let stopped = &run.end;
    log.line(format!(
        "ACP turn end then exit 0: {stopped:?}; events: {:?}",
        run.events.snapshot()
    ));
    log.check(
        run.events.parked_on_turn_end()
            && run.events.parked_on_exit_without_proof()
            && stopped.waits_for_manager
            && stopped.wire_status == SessionStatus::Interrupted
            && run.events.statuses() == vec![SessionStatus::Running, SessionStatus::Interrupted],
        format!(
            "the turn end parks the session, and the agent's own exit 0 then parks it awaiting \
             the manager with its reason and publishes interrupted, never completed: {:?}",
            run.events.statuses()
        ),
    );
    let after_exit = WaitFold::of(run.events.snapshot().iter())
        .waiting_in(Some(&SessionStatus::Interrupted))
        .map(|waiting| (format!("{:?}", waiting.kind), waiting.request_id.clone()));
    log.check(
        after_exit
            == Some((
                "EndedTurn".to_string(),
                Some(ZERO_EXIT_WITHOUT_PROOF_WAIT_REQUEST.to_string()),
            )),
        format!(
            "the inbox fold keeps the exit 0 as a wait for the operator under its reason: \
             {after_exit:?}"
        ),
    );
    log.check(
        stopped.observations
            == vec![
                TerminalObservation::TurnEnded {
                    signal: "acp:session/prompt stopReason=end_turn".to_string(),
                },
                TerminalObservation::ProcessExited {
                    termination: ProcessTermination::Exited { code: 0 },
                },
            ],
        "the bridge observed the turn end and the agent's exit 0",
    );
    log.check(
        stopped.supervised.len() == 2
            && stopped.supervised.iter().all(|end| is_not_completion(&end.verdict))
            && !stopped.obligation_may_close(),
        "neither the ACP turn end nor exit 0 closes the obligation",
    );
    log.check(
        stopped
            .supervised
            .first()
            .and_then(|end| end.evidence.as_ref())
            .map(|e| e.class())
            == Some(RecoveryEvidenceClass::AwaitingInput),
        "the ACP turn end is awaiting-input evidence",
    );
    log.check(
        stopped
            .supervised
            .get(1)
            .and_then(|end| end.evidence.as_ref())
            .is_some_and(|e| {
                e.class() == RecoveryEvidenceClass::ZeroExitWithoutProof
                    && e.recovery_cause().is_none()
                    && e.class().waits_for_operator()
            }),
        "the ACP agent's exit 0 is a zero exit that waits for the operator, with no cause",
    );
    // A turn end not followed by a stop: the agent ends its turn, then its
    // execution ends on its own with exit 3. The turn end is a wait and never
    // a completion (SS-11), and a non-zero exit that no stop explains is a
    // lost execution, `interrupted` (Session-Activity-States.md § How an
    // execution ends, decision 2), which is dormant: the operator's wait
    // outlives it. Neither `completed` nor `failed`, which would end it.
    let crashed = run_acp_agent(
        &script,
        tmp.path(),
        "acp-supervised-turn-then-crash",
        "crash",
        Some(acp_supervision.clone()),
    )
    .await;
    log.line(format!(
        "ACP turn end then exit 3 unasked: {:?}; events: {:?}",
        crashed.end,
        crashed.events.snapshot()
    ));
    log.check(
        crashed.events.parked_on_turn_end()
            && crashed.end.wire_status == SessionStatus::Interrupted
            && crashed.events.statuses()
                == vec![SessionStatus::Running, SessionStatus::Interrupted],
        format!(
            "a turn end followed by an unasked exit 3 publishes interrupted, never completed or \
             failed: {:?}",
            crashed.events.statuses()
        ),
    );
    let after_crash = WaitFold::of(crashed.events.snapshot().iter())
        .waiting_in(Some(&SessionStatus::Interrupted))
        .map(|waiting| format!("{:?}", waiting.kind));
    log.check(
        after_crash.as_deref() == Some("EndedTurn"),
        format!("the turn end's wait outlives the crash after it: {after_crash:?}"),
    );
    log.check(
        crashed.end.observations
            == vec![
                TerminalObservation::TurnEnded {
                    signal: "acp:session/prompt stopReason=end_turn".to_string(),
                },
                TerminalObservation::ProcessExited {
                    termination: ProcessTermination::Exited { code: 3 },
                },
            ]
            && crashed.end.supervised.len() == 2
            && !crashed.end.obligation_may_close(),
        "the bridge observed the turn end and the exit 3, and neither closes the obligation",
    );
    let exited_run = run_acp_agent(
        &script,
        tmp.path(),
        "acp-supervised-exit",
        "exit",
        Some(acp_supervision),
    )
    .await;
    log.check(
        !exited_run.events.parked_on_turn_end() && exited_run.events.parked_on_exit_without_proof(),
        "an exit 0 without a turn end parks no turn end, and parks the session awaiting the \
         manager",
    );
    let exited = exited_run.end;
    log.line(format!("ACP exit 0 without a turn end: {exited:?}"));
    log.check(
        exited.wire_status == SessionStatus::Interrupted
            && exited.waits_for_manager
            && exited_run.events.statuses()
                == vec![SessionStatus::Running, SessionStatus::Interrupted]
            && exited.observations
                == vec![TerminalObservation::ProcessExited {
                    termination: ProcessTermination::Exited { code: 0 },
                }]
            && exited.supervised.len() == 1
            && !exited.obligation_may_close(),
        "an ACP agent's bare exit 0 is published interrupted and does not close the obligation",
    );
    // Negative control: an unsupervised ACP session keeps its legacy
    // classification and is judged against no capability.
    let legacy_run = run_acp_agent(&script, tmp.path(), "acp-unsupervised", "stop", None).await;
    let legacy = &legacy_run.end;
    log.check(
        legacy.wire_status == SessionStatus::Completed
            && !legacy.waits_for_manager
            && legacy.supervised.is_empty()
            && legacy_run.events.parked_on_turn_end()
            && !legacy_run.events.parked_on_exit_without_proof(),
        format!(
            "an unsupervised ACP session is not judged, and its turn end is a wait too \
             ({legacy:?})"
        ),
    );

    db.close().await;
    log.finish();
}
