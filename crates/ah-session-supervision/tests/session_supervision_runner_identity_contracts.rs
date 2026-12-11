// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision §4 ("Reconciliation and exclusive recovery")
//! and §9.2 ("Startup, restart, and upgrade"): the identity guards a
//! supervisor that lost its memory applies to a runner it knows only from
//! the runner's manifest and the obligation's published identity, and §8
//! SS-14's rule that a fenced replacement is stopped only on the stop intent
//! recorded for it.
//!
//! - **Adoption** (§4 step 3, "Validate process start time, boot identity,
//!   executable, containment, session identity, and epoch before adoption",
//!   and "Validating a reconnecting runner"; §9.2, "The restarted daemon
//!   first salvages surviving runners"): a manifest is read when it is the
//!   runner's own and within its size limit
//!   (`runner_adoption::read_runner_manifest`); the runner is adopted only
//!   when its PID and start time are the ones the obligation published and
//!   the process holding that PID still has that start time
//!   (`runner_adoption::validate_runner_adoption`). The recorded live runner
//!   is adopted; a manifest naming another PID is not; a PID now held by a
//!   later process is not.
//! - **Retirement** (§4 step 6; the `runner_stop` module docs: "`SIGTERM`,
//!   then `SIGKILL` after a grace"): a runner that ignores `SIGTERM` is
//!   killed once its grace is over (`runner_stop::retire_recorded_runner`).
//! - **The fence a stop acts on** (§8 SS-14; the `replacement_stop` module
//!   docs, step 1): a stop that does not name the fence recorded on the
//!   attempt is refused before anything is read or signalled, and the
//!   recorded fence is acted on
//!   (`replacement_stop::stop_fenced_replacement`).
//!
//! Real processes and the real ledger; nothing under test is replaced. A
//! test that needs a runner spawns its own `sleep` child, reads from `/proc`
//! the identity a runner's manifest records of itself (PID, `proc(5)` start
//! time, executable) and the boot id, and reaps the child; every process a
//! test signals is its own child. The ledger is the obligation store on
//! in-memory SQLite. Nothing here needs systemd or a cgroup: no manifest
//! records an agent execution and no runner is a unit.
//!
//! Each test writes its details to its own log under
//! `target/test-logs/ah-session-supervision/runner-identity-contracts/`,
//! named in the assertion message when it fails.

#![cfg(target_os = "linux")]

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use ah_domain_types::{
    AgentSoftware, AhrImportMode, DesiredProgress, ObservedExecution, RecoveryCause,
    SessionObligationState,
};
use ah_local_db::{
    ActivationPayloadIdentity, ActivationPayloadSource, Database, NativeSessionIdentities,
    NewSessionObligation, RecoveryAttempt, RecoveryClaimAuthority, RecoveryLaunch,
    RedactedLaunchCapsule, ReplacementExecutionAbsence, ReplacementRunnerRetirement,
    ReplacementStopConfirmation, RuntimePayloadClassification, SessionObligationStore,
    TenantContext,
};
use ah_session_supervision::replacement_stop::{
    ReplacementStopError, ReplacementStopRequest, stop_fenced_replacement,
};
use ah_session_supervision::runner_adoption::{
    AdoptableRunner, AdoptionRefusal, LINUX_STARTTIME_PREFIX, MAX_RUNNER_MANIFEST_BYTES,
    RUNNER_MANIFEST_SCHEMA, RecordedRunnerExecution, RunnerManifest, read_runner_manifest,
    validate_runner_adoption,
};
use ah_session_supervision::runner_stop::{
    RecordedRunner, RunnerStopTimings, StopRefusal, retire_recorded_runner,
};

/// The session, epoch and execution the adoption cases' obligation records.
const SESSION: &str = "session:runner-identity";
const EPOCH: u64 = 3;
const EXECUTION: &str = "execution:runner-identity:3";

/// How long a stand-in runner lives when nothing stops it. Every case stops
/// or reaps it long before; a regression that leaves it running ends with
/// it instead of hanging.
const RUNNER_LIFETIME_SECS: &str = "30";

struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/runner-identity-contracts");
        fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

/// A stand-in runner this test spawned: killed and reaped when the test
/// ends, also when an assertion fails first. (`Child::kill` signals nothing
/// once the child was waited for, so a recycled PID is never hit.)
struct OwnChild(Child);

impl OwnChild {
    fn pid(&self) -> u32 {
        self.0.id()
    }
}

impl Drop for OwnChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Spawn `sleep` as a stand-in runner; with `ignore_sigterm`, it ignores
/// `SIGTERM` from its first instruction, as a runner that does not end on
/// `SIGTERM` would.
fn spawn_runner(ignore_sigterm: bool) -> OwnChild {
    let mut command = Command::new("sleep");
    command
        .arg(RUNNER_LIFETIME_SECS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    if ignore_sigterm {
        // SAFETY: the closure runs in the child between fork(2) and
        // execve(2) and calls only signal(2), which is async-signal-safe. A
        // signal set to be ignored stays ignored across execve(2), so `sleep`
        // ignores SIGTERM once it runs.
        unsafe {
            command.pre_exec(|| {
                if libc::signal(libc::SIGTERM, libc::SIG_IGN) == libc::SIG_ERR {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    OwnChild(command.spawn().expect("spawn the stand-in runner"))
}

/// What a runner's manifest records of the runner itself.
#[derive(Debug, Clone)]
struct ProcessIdentity {
    pid: u32,
    /// `proc(5)` field 22: clock ticks since boot.
    start_ticks: u64,
    executable: String,
}

/// The identity of `pid`, read from `/proc` as the runner reads its own.
fn identity_of(pid: u32) -> ProcessIdentity {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("read /proc/<pid>/stat");
    // The command name (field 2) may hold spaces and parentheses: the fields
    // after it start after the last ')', field 3 (the state) first, so field
    // 22 is the 20th of them (https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html).
    let (_, fields) = stat.rsplit_once(')').expect("a proc(5) stat line");
    let start_ticks = fields
        .split_whitespace()
        .nth(19)
        .and_then(|start| start.parse().ok())
        .expect("a start time");
    let executable = fs::read_link(format!("/proc/{pid}/exe"))
        .expect("read /proc/<pid>/exe")
        .to_string_lossy()
        .into_owned();
    ProcessIdentity {
        pid,
        start_ticks,
        executable,
    }
}

fn boot_id() -> String {
    fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .expect("read the boot id")
        .trim()
        .to_string()
}

/// The manifest the runner `identity` writes for [`SESSION`] at [`EPOCH`] in
/// boot `boot` (`write_runner_manifest`, `crates/ah-tui/src/record.rs`).
fn manifest_of(identity: &ProcessIdentity, boot: &str) -> RunnerManifest {
    RunnerManifest {
        schema: RUNNER_MANIFEST_SCHEMA.to_string(),
        pid: identity.pid,
        process_start_ticks: Some(identity.start_ticks),
        host_boot_id: Some(boot.to_string()),
        session_id: Some(SESSION.to_string()),
        execution_epoch: Some(EPOCH),
        execution_id: Some(EXECUTION.to_string()),
        executable: Some(identity.executable.clone()),
        containment: None,
    }
}

/// What the obligation of [`SESSION`] published for its runner: process
/// `process_id` started at `start_ticks`, in boot `boot`.
fn published(process_id: i64, start_ticks: u64, boot: &str) -> RecordedRunnerExecution {
    RecordedRunnerExecution {
        session_id: SESSION.to_string(),
        execution_epoch: EPOCH,
        execution_id: EXECUTION.to_string(),
        process_id,
        process_birth_identity: format!("{LINUX_STARTTIME_PREFIX}{start_ticks}"),
        host_boot_id: boot.to_string(),
    }
}

/// Write `contents` to a new owner-only file, as a runner writes its
/// manifest.
fn write_owner_only(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
    let path = dir.join(name);
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .expect("create the manifest");
    file.write_all(contents).expect("write the manifest");
    path
}

/// §4 step 3 and the `runner_adoption` module docs: a runner's manifest is
/// read when it is "within `MAX_RUNNER_MANIFEST_BYTES`", so one of exactly
/// that size is read whole, and one byte more is not a manifest. The
/// over-limit file is the at-limit one plus a trailing newline, so its first
/// `MAX_RUNNER_MANIFEST_BYTES` bytes still parse: only the size refuses it.
///
/// Kills runner_adoption.rs:276:23 (`>` → `>=` in `read_runner_manifest`):
/// the mutant refuses the manifest of exactly the limit as malformed.
#[test]
fn test_session_supervision_runner_manifest_at_the_size_limit_is_read() {
    let log = TestLog::new("test_session_supervision_runner_manifest_at_the_size_limit_is_read");
    let limit = usize::try_from(MAX_RUNNER_MANIFEST_BYTES).expect("the limit fits a usize");
    let dir = tempfile::tempdir().expect("tempdir");
    // The redacted agent arguments (`args`) are the part of a real manifest
    // that grows with the launch; here they bring it to exactly the limit.
    let head = format!(r#"{{"schema":"{RUNNER_MANIFEST_SCHEMA}","pid":4242,"args":[""#);
    let tail = r#""]}"#;
    let exact = format!(
        "{head}{}{tail}",
        "x".repeat(limit - head.len() - tail.len())
    );
    assert_eq!(exact.len(), limit, "the at-limit manifest is {limit} bytes");

    let at_limit = write_owner_only(dir.path(), "at-limit.json", exact.as_bytes());
    let read = read_runner_manifest(&at_limit);
    log.record(format!(
        "at the limit ({limit} bytes): {:?}",
        read.as_ref().map(|manifest| (manifest.pid, manifest.schema.clone()))
    ));
    assert!(
        matches!(&read, Ok(manifest) if manifest.pid == 4242
            && manifest.schema == RUNNER_MANIFEST_SCHEMA),
        "a manifest of exactly MAX_RUNNER_MANIFEST_BYTES is read whole; {}",
        log.hint()
    );

    let over = write_owner_only(
        dir.path(),
        "over-limit.json",
        format!("{exact}\n").as_bytes(),
    );
    let refused = read_runner_manifest(&over);
    log.record(format!("one byte over the limit: {refused:?}"));
    assert!(
        matches!(refused, Err(AdoptionRefusal::ManifestMalformed(_))),
        "a manifest larger than MAX_RUNNER_MANIFEST_BYTES is refused; {}",
        log.hint()
    );
}

/// §4 step 3 and "Validating a reconnecting runner": the live runner whose
/// manifest names the obligation's session, current epoch and execution,
/// whose PID and start time are the published ones and still those of the
/// process holding the PID, of this boot, running the executable the
/// manifest names, and attested on its connection, is adopted, keeping the
/// epoch and the execution identity.
///
/// Kills runner_adoption.rs:341:32 (`!=` → `==` on the PID comparison: the
/// mutant refuses the recorded runner as `NotTheRecordedRunner`) and
/// runner_adoption.rs:379:64 (`!=` → `==` on the live start time: the mutant
/// refuses the recorded runner, whose start time is unchanged, as
/// `PidReused`).
#[test]
fn test_session_supervision_runner_adoption_accepts_the_recorded_live_runner() {
    let log =
        TestLog::new("test_session_supervision_runner_adoption_accepts_the_recorded_live_runner");
    let runner = spawn_runner(false);
    let identity = identity_of(runner.pid());
    let boot = boot_id();
    let manifest = manifest_of(&identity, &boot);
    let recorded = published(i64::from(identity.pid), identity.start_ticks, &boot);
    log.record(format!("manifest: {manifest:?}\nrecorded: {recorded:?}"));

    let adopted = validate_runner_adoption(&manifest, &recorded, Some(identity.pid));
    log.record(format!("adoption: {adopted:?}"));
    assert_eq!(
        adopted,
        Ok(AdoptableRunner {
            pid: identity.pid,
            start_ticks: identity.start_ticks,
            execution_epoch: EPOCH,
            execution_id: EXECUTION.to_string(),
            containment: None,
        }),
        "the recorded live runner is adopted; {}",
        log.hint()
    );
}

/// §4 step 3: the published identity is the pair (PID, start time), and two
/// processes can start in the same clock tick. A manifest naming another PID
/// than the published one is not the runner, even with the published start
/// time, and although the process it names is live, of this boot, runs the
/// executable the manifest names and is the one attested on the connection.
///
/// Kills runner_adoption.rs:341:32 (`!=` → `==`): the mutant lets a manifest
/// whose PID is not the published one through, and adopts the process it
/// names.
#[test]
fn test_session_supervision_runner_adoption_refuses_a_manifest_naming_another_pid() {
    let log = TestLog::new(
        "test_session_supervision_runner_adoption_refuses_a_manifest_naming_another_pid",
    );
    let runner = spawn_runner(false);
    let identity = identity_of(runner.pid());
    let boot = boot_id();
    let manifest = manifest_of(&identity, &boot);
    let recorded = published(i64::from(identity.pid) + 1, identity.start_ticks, &boot);
    log.record(format!("manifest: {manifest:?}\nrecorded: {recorded:?}"));

    let refused = validate_runner_adoption(&manifest, &recorded, Some(identity.pid));
    log.record(format!("adoption: {refused:?}"));
    assert!(
        matches!(
            refused,
            Err(AdoptionRefusal::NotTheRecordedRunner { pid, start, .. })
                if pid == identity.pid && start == Some(identity.start_ticks)
        ),
        "a manifest naming another PID than the published one is not adopted; {}",
        log.hint()
    );
}

/// §4 step 3 ("Validate process start time ... before adoption") and the
/// `runner_adoption` module docs ("a reused PID is refused"): the obligation
/// and the manifest agree on the runner that held the PID when it started,
/// one tick before the process that holds the PID now. That process is not
/// the runner and is not adopted, although every recorded field agrees and
/// it is live, of this boot, runs the recorded executable and is the one
/// attested on the connection.
///
/// Kills runner_adoption.rs:379:64 (`!=` → `==`): the mutant adopts the
/// process now holding the PID.
#[test]
fn test_session_supervision_runner_adoption_refuses_a_reused_pid() {
    let log = TestLog::new("test_session_supervision_runner_adoption_refuses_a_reused_pid");
    let holder = spawn_runner(false);
    let now_holding = identity_of(holder.pid());
    let earlier = now_holding.start_ticks.checked_sub(1).expect("a process started after boot");
    let ended_runner = ProcessIdentity {
        start_ticks: earlier,
        ..now_holding.clone()
    };
    let boot = boot_id();
    let manifest = manifest_of(&ended_runner, &boot);
    let recorded = published(i64::from(ended_runner.pid), earlier, &boot);
    log.record(format!(
        "now holding the pid: {now_holding:?}\nmanifest: {manifest:?}\nrecorded: {recorded:?}"
    ));

    let refused = validate_runner_adoption(&manifest, &recorded, Some(ended_runner.pid));
    log.record(format!("adoption: {refused:?}"));
    assert_eq!(
        refused,
        Err(AdoptionRefusal::PidReused {
            pid: now_holding.pid,
            recorded: earlier,
            found: now_holding.start_ticks,
        }),
        "a PID held by a later process is not the runner; {}",
        log.hint()
    );
}

/// §4 step 6 and the `runner_stop` module docs: a runner that is not its own
/// unit is signalled `SIGTERM`, then `SIGKILL` after its grace
/// (`RunnerStopTimings::term_grace`: "how long a runner ... has to end after
/// `SIGTERM` before it is killed"). A runner that ignores `SIGTERM` is
/// therefore killed once its grace is over; with no grace it is killed at
/// once, never left to end on its own. Its end is read from its own wait
/// status: killed by `SIGKILL`.
///
/// Kills runner_stop.rs:186:27 (`>=` → `<` in `wait_until`): with the
/// mutant, a wait whose time is up keeps polling until the runner is gone,
/// so the zero-grace wait after `SIGTERM` lasts until the stand-in runner
/// ends by itself (its 30 s `sleep`), `SIGKILL` is never sent, and the
/// runner exits with status 0. The base outcome does not depend on timing: a
/// zero grace is over at its first reading. Also kills, by its first
/// assertion, runner_stop.rs:162:27 (`runner_runs` inverted: the live
/// runner is reported `AlreadyGone`) and runner_stop.rs:212:20 (the boot
/// comparison inverted: a runner of this boot is reported `OtherBoot`),
/// which the module's own unit tests already kill.
#[test]
fn test_session_supervision_runner_ignoring_sigterm_is_killed_after_its_grace() {
    let log =
        TestLog::new("test_session_supervision_runner_ignoring_sigterm_is_killed_after_its_grace");
    let mut runner = spawn_runner(true);
    let identity = identity_of(runner.pid());
    let recorded = RecordedRunner {
        pid: identity.pid,
        start_ticks: identity.start_ticks,
        boot_id: Some(boot_id()),
    };
    let timings = RunnerStopTimings {
        term_grace: Duration::ZERO,
        confirm_timeout: Duration::from_secs(10),
        poll: Duration::from_millis(10),
    };
    log.record(format!("runner: {recorded:?}\ntimings: {timings:?}"));

    let retired = retire_recorded_runner(&recorded, None, timings);
    log.record(format!("retired: {retired:?}"));
    assert_eq!(
        retired,
        Ok(ReplacementRunnerRetirement::Signalled),
        "the live runner of this boot is signalled and confirmed gone; {}",
        log.hint()
    );
    let status = runner.0.wait().expect("reap the runner");
    log.record(format!("the runner's end: {status:?}"));
    assert_eq!(
        status.signal(),
        Some(libc::SIGKILL),
        "a runner that ignores SIGTERM is killed once its grace is over: {status:?}; {}",
        log.hint()
    );
}

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

/// A managed admission of `session_id` (as
/// `tests/session_supervision_fenced_replacement_stop.rs` admits one).
fn admission(session_id: &str) -> NewSessionObligation {
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: Some(format!("branch:{session_id}")),
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:runner-identity".to_string(),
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
        capability_revision: "capability:fixture".to_string(),
        native_identities: NativeSessionIdentities::default(),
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

/// A recovering session whose generation's replacement launch has begun,
/// driven through the store's own calls; returns the claim and the
/// attempt's key.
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

async fn attempt_of(
    store: &SessionObligationStore,
    session_id: &str,
    key: &str,
) -> RecoveryAttempt {
    store
        .list_recovery_attempts(session_id)
        .await
        .expect("read the attempts")
        .into_iter()
        .find(|attempt| attempt.effect_idempotency_key == key)
        .expect("the attempt")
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

/// §8 SS-14 and the `replacement_stop` module docs, step 1: a stop acts only
/// on the durable stop intent recorded on the attempt. A stop of an attempt
/// with no recorded fence, or naming another fence than the recorded one, is
/// refused before anything is read or signalled. A stop naming the recorded
/// fence goes on to the replacement's runner: here no runner manifest exists
/// at the path given, so the runner cannot be told and the stop is refused as
/// unverifiable, recording nothing (and signalling nothing, also under a
/// mutant). An attempt already recorded stopped (the record stands in for an
/// earlier stop) is returned as it is, to the recorded fence only.
///
/// Kills replacement_stop.rs:115:48 (`!=` → `==` in
/// `stop_fenced_replacement`): the mutant lets a stop without the recorded
/// fence go on to the runner's manifest, refuses the stop naming the
/// recorded fence as `NotFenced`, and hands the recorded stop to a stop
/// naming another fence.
#[tokio::test]
async fn test_session_supervision_replacement_stop_acts_only_on_the_recorded_fence() {
    let log =
        TestLog::new("test_session_supervision_replacement_stop_acts_only_on_the_recorded_fence");
    let database = Database::open_in_memory().await.expect("open SQLite");
    let store = SessionObligationStore::new(database.pool(), &TenantContext::default());
    let session_id = "replacement-fence";
    let (authority, key) = launched_replacement(&store, session_id).await;
    let fence = format!("publisher-fence:{session_id}");
    let other_fence = format!("publisher-fence:{session_id}:other");
    let scratch = tempfile::tempdir().expect("tempdir");
    let manifest = scratch.path().join("runner-manifest.json");
    let timings = RunnerStopTimings::default();

    let unfenced = stop_fenced_replacement(
        &store,
        request(session_id, &key, &fence, &manifest),
        timings,
    )
    .await;
    log.record(format!("no fence recorded: {unfenced:?}"));
    assert!(
        matches!(
            &unfenced,
            Err(ReplacementStopError::NotFenced { recorded: None, .. })
        ),
        "a stop of an attempt with no recorded fence is refused; {}",
        log.hint()
    );

    store
        .fence_recovery_replacement(session_id, &key, &fence)
        .await
        .expect("record the stop intent");
    let other = stop_fenced_replacement(
        &store,
        request(session_id, &key, &other_fence, &manifest),
        timings,
    )
    .await;
    log.record(format!("another fence: {other:?}"));
    assert!(
        matches!(
            &other,
            Err(ReplacementStopError::NotFenced { recorded: Some(recorded), .. })
                if *recorded == fence
        ),
        "a stop naming another fence than the recorded one is refused; {}",
        log.hint()
    );

    let acted = stop_fenced_replacement(
        &store,
        request(session_id, &key, &fence, &manifest),
        timings,
    )
    .await;
    log.record(format!("the recorded fence, no runner manifest: {acted:?}"));
    assert!(
        matches!(
            &acted,
            Err(ReplacementStopError::Refused(StopRefusal::Unverifiable(_)))
        ),
        "a stop naming the recorded fence goes on to the runner, which cannot be told; {}",
        log.hint()
    );
    let attempt = attempt_of(&store, session_id, &key).await;
    assert_eq!(
        attempt.replacement_stop,
        None,
        "a refused stop recorded something; {}",
        log.hint()
    );

    let confirmation = ReplacementStopConfirmation {
        fence_id: fence.clone(),
        execution_epoch: authority.execution_epoch,
        runner_pid: 4242,
        runner_start_ticks: 4242,
        runner_boot_id: boot_id(),
        runner: ReplacementRunnerRetirement::AlreadyGone,
        execution: ReplacementExecutionAbsence::NotStarted,
    };
    store
        .record_replacement_stop(session_id, &key, &confirmation)
        .await
        .expect("record the earlier stop");
    let again = stop_fenced_replacement(
        &store,
        request(session_id, &key, &fence, &manifest),
        timings,
    )
    .await;
    log.record(format!("recorded stopped, the recorded fence: {again:?}"));
    assert!(
        matches!(&again, Ok(attempt) if attempt.replacement_stop.as_ref() == Some(&confirmation)),
        "an attempt recorded stopped is returned as it is to the recorded fence; {}",
        log.hint()
    );
    let other = stop_fenced_replacement(
        &store,
        request(session_id, &key, &other_fence, &manifest),
        timings,
    )
    .await;
    log.record(format!("recorded stopped, another fence: {other:?}"));
    assert!(
        matches!(&other, Err(ReplacementStopError::NotFenced { .. })),
        "a stop naming another fence is refused, also once the attempt is recorded stopped; {}",
        log.hint()
    );
}
