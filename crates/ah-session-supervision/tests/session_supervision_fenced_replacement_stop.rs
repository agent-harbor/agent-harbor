// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §8 SS-14 ("Fence what may have launched"), §4
//! step 6 and §3.4, milestone M4: a recovery replacement whose launch began
//! before a terminal commit won the race is fenced (the durable stop intent),
//! then stopped physically through the shared kill path
//! (`ah_session_supervision::replacement_stop::stop_fenced_replacement`), and
//! only once its runner and its exact agent tree are confirmed gone and the
//! confirmation is recorded does the terminal commit that names the fence
//! proceed.
//!
//! Real processes in a real cgroup v2 session cgroup, and the real
//! obligation store on SQLite. The test re-executes itself in a delegated
//! systemd user scope and a new user and PID namespace
//! (`ah_proc_contain::contract::linux::isolated`), whose PID 1 reaps orphans
//! as `init` does, so it signals only its own processes and can force a PID
//! to be reused; it fails with the remedy when the host cannot provide that.
//!
//! Stand-ins, and why each is justified:
//!
//! - **The replacement runner is a shell, not `ah agent record`.** The
//!   production caller that launches a replacement is milestone M5's; what is
//!   under test is the stop of the tree a runner recorded. Like the real
//!   runner, the shell starts the agent as a child that joins the session
//!   cgroup (writing `0` to its `cgroup.procs`) before it executes the agent,
//!   and stays its parent; it runs outside the session cgroup, as the real
//!   runner does in its `runner` leaf. It is started by a shell that exits at
//!   once, so its parent is the namespace's PID 1, as a runner's is its
//!   user manager.
//! - **The runner manifest is written by the test**, with the fields the real
//!   runner writes (`write_runner_manifest`, `crates/ah-tui/src/record.rs`):
//!   owner-only, of the runner manifest schema, naming the runner's PID,
//!   start time and boot, the session, the replacement's execution epoch and
//!   the agent's recorded execution (session cgroup, root PID and start time,
//!   boot). That the real runner writes them is covered by
//!   `test_session_supervision_runner_manifest_secure_and_adoptable` and
//!   `test_session_supervision_runner_session_cgroup_collects_oom_evidence`.
//! - **The recovery attempt is driven through the store's own calls**
//!   (`claim_recovery`, `record_recovery_attempt`, `begin_recovery_launch`,
//!   `fence_recovery_replacement`), with no instruction: no prompt is under
//!   test.
//!
//! Cases:
//!
//! 1. **Fenced, stopped, then terminal.** A terminal commit is refused while
//!    the launched replacement is unfenced; a stop without the recorded fence
//!    is refused and signals nothing; once fenced the commit is still refused
//!    and the tree still runs (a fence is an intent, not a stop); the stop
//!    retires the runner, kills the agent's root and child in the session
//!    cgroup, confirms them gone by the session cgroup and records it; an
//!    unrelated process survives; only then does the commit naming the fence
//!    publish terminal state. A repeated stop returns the record.
//! 2. **A manifest of another epoch** (the predecessor's runner) is not the
//!    replacement's: the stop is refused before anything is signalled (that
//!    runner and its agent run on), and the commit stays refused.
//! 3. **A tree that cannot be confirmed gone.** The replacement's agent root
//!    never joined its session cgroup: the fence is refused
//!    (`OutsideContainment`), nothing is recorded, the root and its child run
//!    on, and the commit stays refused.
//! 4. **Reused PIDs.** The replacement's runner and agent ended, and
//!    unrelated processes now hold both PIDs: the stop signals neither (both
//!    survive), finds the runner gone and confirms the tree gone without
//!    signalling, and the commit proceeds.
//!
//! Output goes to the test's own log (`contract::TestLog`), named on stderr
//! only when it fails.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_domain_types::{
    AgentSoftware, AhrImportMode, CompletionAcceptance, CompletionProof, DesiredProgress,
    ObservedExecution, RecoveryCause, SessionObligationState, TerminalTransitionEvidence,
};
use ah_local_db::{
    ActivationPayloadIdentity, ActivationPayloadSource, Database, NativeSessionIdentities,
    NewSessionObligation, RecoveryClaimAuthority, RecoveryLaunch, RedactedLaunchCapsule,
    ReplacementAbsenceBoundary, ReplacementExecutionAbsence, ReplacementRunnerRetirement,
    RuntimePayloadClassification, SessionObligationStore, TenantContext,
};
use ah_proc_contain::contract::linux::{Isolation, LinuxHost, isolated};
use ah_proc_contain::contract::{ContractHost as _, TestLog};
use ah_proc_contain::linux::SessionContainer;
use ah_session_supervision::replacement_stop::{
    ReplacementStopError, ReplacementStopRequest, stop_fenced_replacement,
};
use ah_session_supervision::runner_adoption::RUNNER_MANIFEST_SCHEMA;
use ah_session_supervision::runner_stop::{RunnerStopTimings, StopRefusal};

const NAME: &str = "test_session_supervision_fenced_replacement_is_stopped_before_terminal";

const PATIENCE: Duration = Duration::from_secs(15);

const TIMINGS: RunnerStopTimings = RunnerStopTimings {
    term_grace: Duration::from_secs(5),
    confirm_timeout: PATIENCE,
    poll: Duration::from_millis(20),
};

/// The replacement runner: it reports itself, starts `$AGENT` as a child
/// that joins the session cgroup first (unless `$JOIN` is empty), waits for
/// it, and exits when it ends.
const RUNNER: &str = r#"echo "runner $$" >> "$REPORT"
( if [ -n "$JOIN" ]; then echo 0 > "$JOIN" || exit 1; fi; exec sh -c "$AGENT" ) &
wait"#;

/// An agent root that starts a child and waits until killed.
const AGENT_WITH_CHILD: &str = r#"echo "agent $$" >> "$REPORT"
sh -c 'echo "child $$" >> "$REPORT"; exec sleep 3600' &
exec sleep 3600"#;

/// An agent root that exits once the test has read its identity (it
/// creates `$REPORT.go`).
const AGENT_EXITING_ON_GO: &str = r#"echo "agent $$" >> "$REPORT"
while [ ! -e "$REPORT.go" ]; do sleep 0.05; done
exit 0"#;

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("boot id")
        .trim()
        .to_string()
}

/// `proc(5)` state and start time of `pid`.
fn stat(pid: u32) -> Option<(String, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, tail) = text.rsplit_once(')')?;
    let mut fields = tail.split_whitespace();
    let state = fields.next()?.to_string();
    Some((state, fields.nth(18)?.parse().ok()?))
}

fn start_of(pid: u32) -> u64 {
    stat(pid).map(|(_, start)| start).expect("a start time")
}

fn running(pid: u32) -> bool {
    stat(pid).is_some_and(|(state, _)| state != "Z" && state != "X")
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting until {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The PID reported on the line `<role> <pid>` of `report`, waited for.
fn reported(report: &Path, role: &str) -> u32 {
    let mut found = None;
    wait_until(&format!("{role} reports in {}", report.display()), || {
        found = fs::read_to_string(report).ok().and_then(|text| {
            text.lines().find_map(|line| {
                line.strip_prefix(role)
                    .and_then(|rest| rest.strip_prefix(' '))
                    .and_then(|pid| pid.trim().parse().ok())
            })
        });
        found.is_some()
    });
    found.expect("reported")
}

/// SIGKILL processes this test started in its own PID namespace (none is
/// PID 1 or this process), and wait until they are gone.
fn kill_own(pids: &[u32]) {
    for &pid in pids {
        // SAFETY: kill(2) on a process this test started, in its own PID
        // namespace; none is PID 1 or this process.
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
    }
    wait_until("the test's own processes are gone", || {
        pids.iter().all(|pid| !running(*pid))
    });
}

/// One replacement's runner subtree, session cgroup and scratch directory.
struct Replacement {
    dir: tempfile::TempDir,
    parent: PathBuf,
    session: SessionContainer,
}

/// A started replacement: its runner, and its agent root with start time.
struct Started {
    runner: u32,
    runner_start: u64,
    root: u32,
    root_start: u64,
}

impl Replacement {
    fn new(root: &Path, name: &str) -> Self {
        let parent = root.join(format!("ah-runner-{name}"));
        fs::create_dir(&parent).expect("the runner's subtree");
        let session = SessionContainer::with_cgroup(&parent, "session").expect("session cgroup");
        Self {
            dir: tempfile::tempdir().expect("tempdir"),
            parent,
            session,
        }
    }

    fn session_dir(&self) -> PathBuf {
        self.session.cgroup_dir().expect("cgroup tier").to_path_buf()
    }

    fn report(&self) -> PathBuf {
        self.dir.path().join("report")
    }

    fn manifest(&self) -> PathBuf {
        self.dir.path().join("runner-manifest.json")
    }

    /// Start the runner (orphaned to the namespace's PID 1) with `agent`.
    fn start(&self, agent: &str, join: bool) -> Started {
        let join = if join {
            self.session_dir().join("cgroup.procs")
        } else {
            PathBuf::new()
        };
        let status = Command::new("sh")
            .arg("-c")
            .arg(r#"sh -c "$RUNNER" & exit 0"#)
            .env("RUNNER", RUNNER)
            .env("REPORT", self.report())
            .env("JOIN", join)
            .env("AGENT", agent)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("start the runner");
        assert!(status.success(), "the runner's launcher failed: {status}");
        let runner = reported(&self.report(), "runner");
        let root = reported(&self.report(), "agent");
        Started {
            runner,
            runner_start: start_of(runner),
            root,
            root_start: start_of(root),
        }
    }

    /// Write the runner's manifest as `write_runner_manifest` does: owner-only.
    fn write_manifest(&self, session_id: &str, epoch: u64, started: &Started) {
        let session = self.session_dir();
        let manifest = serde_json::json!({
            "schema": RUNNER_MANIFEST_SCHEMA,
            "pid": started.runner,
            "process_start_ticks": started.runner_start,
            "host_boot_id": boot_id(),
            "session_id": session_id,
            "execution_epoch": epoch,
            "execution_id": format!("execution:{session_id}:{epoch}"),
            "executable": "/bin/sh",
            "containment": {
                "status": "running",
                "cgroup": session,
                "execution": {
                    "cgroup": session,
                    "root_pid": started.root,
                    "root_start_ticks": started.root_start,
                    "boot_id": boot_id(),
                    "oom_baseline": null,
                    "oom_baseline_unavailable": "not taken by this test",
                },
            },
        });
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.manifest())
            .expect("create the manifest");
        file.write_all(manifest.to_string().as_bytes()).expect("write the manifest");
    }

    fn remove(self) {
        self.session.remove().expect("remove the session cgroup");
        fs::remove_dir(&self.parent).expect("remove the runner's subtree");
    }
}

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

/// The revision of a real registry entry whose completion predicate accepts a
/// provider terminal job (Cloud Codex): `commit_terminal` judges the proof
/// again against it (SS-14).
fn completing_revision() -> String {
    ah_recovery_capability::registry()
        .classification(
            AgentSoftware::CloudCodex,
            ah_recovery_capability::Backend::Cloud,
        )
        .expect("the registry classifies Cloud Codex")
        .revision_id()
}

fn admission(session_id: &str) -> NewSessionObligation {
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: Some(format!("branch:{session_id}")),
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:fenced-replacement".to_string(),
        state: SessionObligationState::new(
            session_id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        )
        .expect("a non-terminal state"),
        profile_generation: 1,
        agent_software: AgentSoftware::Codex,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=fixture".to_string(),
        capability_revision: completing_revision(),
        native_identities: NativeSessionIdentities {
            provider_job_id: Some(format!("job:{session_id}")),
            ..NativeSessionIdentities::default()
        },
        launch_capsule: RedactedLaunchCapsule {
            revision: format!("capsule:{session_id}"),
            executable_identity: digest('0'),
            runtime_identity: "runtime:nix:test".to_string(),
            working_directory: "/workspace/project".to_string(),
            arguments: vec!["resume".to_string()],
            policy_settings: BTreeMap::new(),
            environment_key_allowlist: vec!["PATH".to_string()],
            credential_references: vec!["secret://provider/account".to_string()],
            sandbox_policy_digest: digest('a'),
            approval_policy_digest: digest('b'),
            tool_policy_digest: digest('c'),
            network_policy_digest: digest('d'),
            filesystem_policy_digest: digest('e'),
            secret_policy_digest: digest('f'),
            resource_policy_digest: digest('1'),
            model: "fixture-model".to_string().into(),
            provider_account_reference: Some("secret://provider/account".to_string()),
            import_mode: AhrImportMode::Native,
            context_policy: "complete-ahr-prefix".to_string(),
            workspace_provider: "agentfs".to_string(),
            runtime_payload: RuntimePayloadClassification::InstalledManaged,
            activation_payloads: vec![ActivationPayloadIdentity {
                component: "agent".to_string(),
                version: "agent-v1".to_string(),
                root: "/activation/versions/agent-v1".to_string(),
                source: ActivationPayloadSource::ActivationStoreVersion,
            }],
        },
        start_effect_root_id: format!("start:{session_id}"),
        prerequisite: None,
        last_event_id: None,
    }
}

/// The publisher-fencing decision the terminal record of `session_id` names,
/// and so the fence its replacement must carry.
fn fence_of(session_id: &str) -> String {
    format!("publisher-fence:{session_id}")
}

/// A completion of `session_id` at `epoch` whose record names
/// [`fence_of`] as its publisher-fencing decision.
fn terminal(session_id: &str, epoch: u64) -> SessionObligationState {
    let proof_id = format!("proof:{session_id}:{epoch}");
    let acceptance = CompletionAcceptance {
        ah_session_id: session_id.to_string(),
        accepted_execution_epoch: epoch,
        proof: CompletionProof::ProviderTerminalJob {
            proof_id: proof_id.clone(),
            job_identity: format!("job:{session_id}"),
            execution_epoch: epoch,
        },
        capability_revision: completing_revision(),
        capability_acceptance_id: format!("capability:{session_id}"),
        accepted_capability_revision: completing_revision(),
        accepted_proof_id: proof_id,
        capability_accepts_proof: true,
        durable_acceptance_event_id: format!("event:{session_id}"),
        result_history_durability_evidence_id: format!("durability:{session_id}"),
        result_and_history_writes_durable: true,
        staleness_decision_id: format!("staleness:{session_id}"),
        no_newer_claim_or_input: true,
        publisher_fencing_decision_id: fence_of(session_id),
        all_publishers_fenced_or_absent: true,
    };
    let mut state = SessionObligationState::new(
        session_id,
        epoch,
        DesiredProgress::Progressing,
        ObservedExecution::Recovering,
    )
    .expect("a non-terminal state");
    state
        .transition_desired_progress(
            DesiredProgress::Terminal,
            Some(TerminalTransitionEvidence::Completion { acceptance }),
        )
        .expect("a terminal transition");
    state
}

/// A recovering session whose generation's replacement launch has begun.
async fn launched_replacement(
    store: &SessionObligationStore,
    session_id: &str,
) -> (RecoveryClaimAuthority, String) {
    store.admit_start(&admission(session_id)).await.expect("admit the obligation");
    let authority = store
        .claim_recovery(
            session_id,
            0,
            "supervisor:test",
            60,
            RecoveryCause::AgentCrash,
        )
        .await
        .expect("claim recovery")
        .authority
        .expect("the first claim wins");
    let key = format!("recovery:{session_id}:{}", authority.recovery_attempt);
    store
        .record_recovery_attempt(
            session_id,
            &authority,
            RecoveryCause::AgentCrash,
            &key,
            None,
        )
        .await
        .expect("record the attempt");
    let launch = store
        .begin_recovery_launch(session_id, &authority, &key)
        .await
        .expect("begin the launch");
    assert!(
        matches!(launch, RecoveryLaunch::Granted(_)),
        "{session_id}: the launch is granted: {launch:?}"
    );
    (authority, key)
}

async fn commit(
    store: &SessionObligationStore,
    session_id: &str,
    authority: &RecoveryClaimAuthority,
) -> ah_local_db::Result<bool> {
    store
        .commit_terminal(
            &terminal(session_id, authority.execution_epoch),
            authority.claim_epoch,
        )
        .await
}

async fn desired(store: &SessionObligationStore, session_id: &str) -> DesiredProgress {
    store
        .get(session_id)
        .await
        .expect("read the obligation")
        .expect("the obligation exists")
        .desired_progress()
}

fn request<'a>(
    session_id: &'a str,
    key: &'a str,
    fence: &'a str,
    manifest: &'a Path,
) -> ReplacementStopRequest<'a> {
    ReplacementStopRequest {
        session_id,
        effect_idempotency_key: key,
        fence_id: fence,
        runner_manifest: manifest,
        runner_unit: None,
    }
}

#[test]
fn test_session_supervision_fenced_replacement_is_stopped_before_terminal() {
    let Some(env) = isolated(NAME, Isolation::DelegatedScopeAndPidNamespace) else {
        return;
    };
    let mut log = TestLog::new(NAME).expect("test log");
    let host = LinuxHost::new().expect("host programs");
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("a runtime");
    runtime.block_on(async {
        let database = Database::open_in_memory().await.expect("open SQLite");
        let store = SessionObligationStore::new(database.pool(), &TenantContext::default());

        // 1. Fenced, stopped, then terminal.
        let session_id = "fenced-stopped";
        let (authority, key) = launched_replacement(&store, session_id).await;
        let replacement = Replacement::new(&env.delegated_root, "stopped");
        let started = replacement.start(AGENT_WITH_CHILD, true);
        let child = reported(&replacement.report(), "child");
        replacement.write_manifest(session_id, authority.execution_epoch, &started);
        let mut unrelated = host.spawn_unrelated().expect("an unrelated process");
        log.record(format!(
            "stopped: runner {}@{}, root {}@{}, child {child}, epoch {}",
            started.runner,
            started.runner_start,
            started.root,
            started.root_start,
            authority.execution_epoch
        ));
        let fence = fence_of(session_id);
        let manifest = replacement.manifest();
        let refused = commit(&store, session_id, &authority).await;
        log.record(format!("stopped: commit before the fence: {refused:?}"));
        assert!(
            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
            "an unfenced launched replacement refuses the terminal commit: {refused:?}"
        );
        let unfenced = stop_fenced_replacement(
            &store,
            request(session_id, &key, &fence, &manifest),
            TIMINGS,
        )
        .await;
        log.record(format!("stopped: stop before the fence: {unfenced:?}"));
        assert!(
            matches!(unfenced, Err(ReplacementStopError::NotFenced { .. })),
            "a stop acts only on a recorded stop intent: {unfenced:?}"
        );
        assert!(
            running(started.runner) && running(started.root) && running(child),
            "a stop without the recorded fence signalled the replacement"
        );
        store
            .fence_recovery_replacement(session_id, &key, &fence)
            .await
            .expect("record the stop intent");
        let refused = commit(&store, session_id, &authority).await;
        log.record(format!(
            "stopped: commit after the fence, before the stop: {refused:?}"
        ));
        assert!(
            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
            "a fenced replacement not yet stopped refuses the terminal commit: {refused:?}"
        );
        assert_eq!(
            desired(&store, session_id).await,
            DesiredProgress::Progressing
        );
        assert!(
            running(started.runner) && running(started.root) && running(child),
            "recording the fence stopped something: a fence is an intent"
        );
        let stopped = stop_fenced_replacement(
            &store,
            request(session_id, &key, &fence, &manifest),
            TIMINGS,
        )
        .await
        .expect("the fenced replacement is stopped");
        log.record(format!("stopped: {:?}", stopped.replacement_stop));
        let confirmation = stopped.replacement_stop.clone().expect("a recorded stop");
        assert_eq!(confirmation.fence_id, fence);
        assert_eq!(confirmation.execution_epoch, authority.execution_epoch);
        assert_eq!(
            (confirmation.runner_pid, confirmation.runner_start_ticks),
            (started.runner, started.runner_start)
        );
        assert_eq!(confirmation.runner, ReplacementRunnerRetirement::Signalled);
        assert_eq!(
            confirmation.execution,
            ReplacementExecutionAbsence::ConfirmedGone {
                cgroup: replacement.session_dir().display().to_string(),
                root_pid: started.root,
                root_start_ticks: started.root_start,
                signalled: true,
                proved_by: ReplacementAbsenceBoundary::SessionCgroup,
            }
        );
        assert!(
            stopped.replacement_stopped_at.is_some(),
            "the stop has its time"
        );
        assert!(
            !running(started.runner) && !running(started.root) && !running(child),
            "a process of the replacement survived its stop"
        );
        assert!(
            host.running(unrelated.id()).is_some(),
            "the unrelated process {} did not survive the stop",
            unrelated.id()
        );
        let again = stop_fenced_replacement(
            &store,
            request(session_id, &key, &fence, &manifest),
            TIMINGS,
        )
        .await
        .expect("a repeated stop");
        assert_eq!(
            again.replacement_stop.as_ref(),
            Some(&confirmation),
            "a repeated stop returns the record"
        );
        let committed = commit(&store, session_id, &authority).await;
        log.record(format!("stopped: commit after the stop: {committed:?}"));
        assert!(
            matches!(committed, Ok(true)),
            "the commit naming the fence proceeds: {committed:?}"
        );
        assert_eq!(desired(&store, session_id).await, DesiredProgress::Terminal);
        replacement.remove();

        // 2. A manifest of another epoch is not the replacement's.
        let session_id = "fenced-stale-manifest";
        let (authority, key) = launched_replacement(&store, session_id).await;
        let replacement = Replacement::new(&env.delegated_root, "stale");
        let started = replacement.start(AGENT_WITH_CHILD, true);
        let child = reported(&replacement.report(), "child");
        replacement.write_manifest(session_id, authority.execution_epoch - 1, &started);
        let fence = fence_of(session_id);
        store
            .fence_recovery_replacement(session_id, &key, &fence)
            .await
            .expect("record the stop intent");
        let refused = stop_fenced_replacement(
            &store,
            request(session_id, &key, &fence, &replacement.manifest()),
            TIMINGS,
        )
        .await;
        log.record(format!("stale manifest: {refused:?}"));
        assert!(
            matches!(
                refused,
                Err(ReplacementStopError::Refused(StopRefusal::Unverifiable(_)))
            ),
            "a manifest of another epoch is refused: {refused:?}"
        );
        assert!(
            running(started.runner) && running(started.root) && running(child),
            "a manifest of another epoch led to a signal"
        );
        let refused = commit(&store, session_id, &authority).await;
        assert!(
            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
            "an unstopped replacement still refuses the commit: {refused:?}"
        );
        assert_eq!(
            desired(&store, session_id).await,
            DesiredProgress::Progressing
        );
        kill_own(&[child, started.root, started.runner]);
        replacement.remove();

        // 3. A tree that cannot be confirmed gone blocks the commit.
        let session_id = "fenced-outside";
        let (authority, key) = launched_replacement(&store, session_id).await;
        let replacement = Replacement::new(&env.delegated_root, "outside");
        let started = replacement.start(AGENT_WITH_CHILD, false);
        let child = reported(&replacement.report(), "child");
        replacement.write_manifest(session_id, authority.execution_epoch, &started);
        let fence = fence_of(session_id);
        store
            .fence_recovery_replacement(session_id, &key, &fence)
            .await
            .expect("record the stop intent");
        let refused = stop_fenced_replacement(
            &store,
            request(session_id, &key, &fence, &replacement.manifest()),
            TIMINGS,
        )
        .await;
        log.record(format!("outside: {refused:?}"));
        assert!(
            matches!(
                refused,
                Err(ReplacementStopError::Refused(
                    StopRefusal::OutsideContainment(_)
                ))
            ),
            "a root outside its session cgroup is not confirmed gone: {refused:?}"
        );
        assert!(
            running(started.root) && running(child),
            "the refused fence signalled the agent's tree"
        );
        let attempt = store
            .list_recovery_attempts(session_id)
            .await
            .expect("read the attempts")
            .remove(0);
        assert!(
            attempt.replacement_stop.is_none(),
            "a refused stop recorded something: {attempt:?}"
        );
        let refused = commit(&store, session_id, &authority).await;
        log.record(format!("outside: commit: {refused:?}"));
        assert!(
            matches!(refused, Err(ah_local_db::Error::Conflict(_))),
            "a tree not confirmed gone blocks the commit: {refused:?}"
        );
        assert_eq!(
            desired(&store, session_id).await,
            DesiredProgress::Progressing
        );
        kill_own(&[child, started.root]);
        wait_until("the outside runner is gone", || !running(started.runner));
        replacement.remove();

        // 4. Reused PIDs are never signalled.
        let session_id = "fenced-reused";
        let (authority, key) = launched_replacement(&store, session_id).await;
        let replacement = Replacement::new(&env.delegated_root, "reused");
        let started = replacement.start(AGENT_EXITING_ON_GO, true);
        replacement.write_manifest(session_id, authority.execution_epoch, &started);
        fs::write(replacement.report().with_extension("go"), b"").expect("the go file");
        wait_until("the runner and its agent are reaped", || {
            stat(started.root).is_none() && stat(started.runner).is_none()
        });
        let mut root_reuser =
            host.spawn_unrelated_with_pid(started.root).expect("reuse the root's pid");
        let mut runner_reuser =
            host.spawn_unrelated_with_pid(started.runner).expect("reuse the runner's pid");
        assert_ne!(
            stat(started.root).map(|(_, start)| start),
            Some(started.root_start)
        );
        assert_ne!(
            stat(started.runner).map(|(_, start)| start),
            Some(started.runner_start)
        );
        let fence = fence_of(session_id);
        store
            .fence_recovery_replacement(session_id, &key, &fence)
            .await
            .expect("record the stop intent");
        let stopped = stop_fenced_replacement(
            &store,
            request(session_id, &key, &fence, &replacement.manifest()),
            TIMINGS,
        )
        .await
        .expect("an ended replacement is confirmed gone");
        log.record(format!("reused: {:?}", stopped.replacement_stop));
        let confirmation = stopped.replacement_stop.expect("a recorded stop");
        assert_eq!(
            confirmation.runner,
            ReplacementRunnerRetirement::AlreadyGone
        );
        assert!(
            matches!(
                confirmation.execution,
                ReplacementExecutionAbsence::ConfirmedGone {
                    signalled: false,
                    proved_by: ReplacementAbsenceBoundary::SessionCgroup,
                    ..
                }
            ),
            "the ended tree is confirmed gone without a signal: {:?}",
            confirmation.execution
        );
        assert!(
            running(started.root) && running(started.runner),
            "a process reusing the replacement's PIDs was signalled"
        );
        let committed = commit(&store, session_id, &authority).await;
        assert!(
            matches!(committed, Ok(true)),
            "the commit proceeds: {committed:?}"
        );
        for reuser in [&mut root_reuser, &mut runner_reuser] {
            reuser.kill().expect("kill the reuser");
            reuser.wait().expect("reap the reuser");
        }
        replacement.remove();

        unrelated.kill().expect("kill the unrelated process");
        unrelated.wait().expect("reap the unrelated process");
    });
    log.record("all cases passed");
}
