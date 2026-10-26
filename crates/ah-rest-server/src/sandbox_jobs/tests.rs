// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Lifecycle tests for [`SandboxJobManager`].
//!
//! Test-double justification: these tests drive the manager with a
//! [`ProcessSubstrateBackend`] whose argv builder runs the job command
//! directly on the host instead of wrapping it in `ah sandbox`. That is
//! the production backend type with only the launcher prefix removed — real
//! processes, real signals, real files, a real ledger directory. The prefix is
//! dropped because this crate does not build the `ah` binary, and what is
//! under test here is the lifecycle (ledger, TTL, destroy, reconcile, tokens),
//! not isolation. The real `ah sandbox` launch path is covered
//! end-to-end by `ah-cli/tests/sandbox_jobs_rest.rs` (`t_ah_rest_direct_launch`).

// Linux only: the tests observe process liveness and pid reuse through
// `/proc/<pid>/stat` start times, which is also what the cleanup token relies
// on (other OSes tear down by live handle only).
#![cfg(target_os = "linux")]

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Duration;

use ah_rest_api_contract::sandbox_jobs::{
    CreateSandboxJobRequest, SandboxCleanupOutcome, SandboxJob, SandboxJobState, SandboxSubstrate,
    SandboxTerminationReason,
};

use super::process_backend::process_start_time;
use super::*;

const TENANT: &str = "tenant-a";

fn direct_backend() -> Arc<dyn SubstrateBackend> {
    Arc::new(
        ProcessSubstrateBackend::new(
            SandboxSubstrate::LocalSandbox,
            vec!["test-direct".into()],
            Arc::new(|spec: &SpawnSpec| Ok(spec.command.iter().map(Into::into).collect())),
        )
        .expect("backend"),
    )
}

struct Fixture {
    _dir: tempfile::TempDir,
    config: SandboxJobConfig,
    signer: CapabilitySigner,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut config = SandboxJobConfig::new(dir.path().join("ledger"));
        config.sweep_interval = Duration::from_millis(50);
        config.destroy_grace = Duration::from_secs(2);
        config.base_env = BTreeMap::from([(
            "PATH".to_string(),
            std::env::var("PATH").unwrap_or_default(),
        )]);
        let signer = CapabilitySigner::load_or_generate(&dir.path().join("cap.key")).unwrap();
        Self {
            _dir: dir,
            config,
            signer,
        }
    }

    async fn manager(&self) -> Arc<SandboxJobManager> {
        let m = SandboxJobManager::open(
            self.config.clone(),
            vec![direct_backend()],
            HashMap::from([(SandboxSubstrate::Vm, "needs AH1".to_string())]),
            self.signer.clone(),
        )
        .await
        .expect("open manager");
        m.spawn_sweeper();
        m
    }
}

fn req(name: &str, argv: &[&str]) -> CreateSandboxJobRequest {
    CreateSandboxJobRequest {
        name: name.into(),
        substrate: SandboxSubstrate::LocalSandbox,
        command: argv.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

async fn wait_state(
    m: &Arc<SandboxJobManager>,
    id: &str,
    pred: impl Fn(&SandboxJob) -> bool,
) -> SandboxJob {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let job = m.get(TENANT, id).expect("job");
        if pred(&job) {
            return job;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out; last: {job:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn read_log(m: &SandboxJobManager, id: &str, stream: &str) -> String {
    std::fs::read_to_string(m.log_path(TENANT, id, stream).unwrap()).unwrap_or_default()
}

fn pid_of(job: &SandboxJob) -> u32 {
    let (_, payload) = super::parse_token(&job.cleanup_token).expect("token");
    payload["pid"].as_u64().expect("pid") as u32
}

fn alive(pid: u32) -> bool {
    process_start_time(pid).is_some()
}

#[tokio::test]
#[serial_test::serial(env)]
async fn job_runs_to_completion_with_stdin_env_and_exit_code() {
    let _env = crate::test_env::EnvSnapshot::take();
    let fx = Fixture::new();
    let m = fx.manager().await;
    // SAFETY-irrelevant: a var the server has but did not allow-list.
    std::env::set_var("AH_TEST_SERVER_SECRET", "must-not-leak");
    let mut r = req(
        "echo-job",
        &[
            "sh",
            "-c",
            "cat; echo \"env=$JOB_VAR id=$AH_SANDBOX_JOB_ID secret=${AH_TEST_SERVER_SECRET:-none}\"; echo err >&2; exit 7",
        ],
    );
    r.stdin = Some("from-stdin\n".into());
    r.env.insert("JOB_VAR".into(), "v1".into());
    let created = m.create(TENANT, None, r).await.expect("create");
    assert!(!created.replayed);
    let job = wait_state(&m, &created.job.id, |j| j.state == SandboxJobState::Exited).await;
    assert_eq!(job.exit_code, Some(7));
    assert_eq!(
        job.termination_reason,
        Some(SandboxTerminationReason::Completed)
    );
    let out = read_log(&m, &job.id, "stdout");
    assert_eq!(
        out,
        format!("from-stdin\nenv=v1 id={} secret=none\n", job.id),
        "stdin must be delivered, request env visible, server env not leaked"
    );
    assert_eq!(read_log(&m, &job.id, "stderr"), "err\n");
    // R2: the server-owned working dir is freed on completion.
    assert!(!fx.config.ledger_dir.join(&job.id).join("work").exists());
}

/// A backend whose launcher follows the real launcher's status contract:
/// it exits 0/1 and records the command's own status in
/// `spec.command_status_path` (what `ah agent sandbox --command-status-file`
/// does), unless the command is `skip-record` (a launcher that died first).
fn status_recording_backend() -> Arc<dyn SubstrateBackend> {
    const LAUNCHER: &str = r#"
status_file="$1"; shift
if [ "$1" = skip-record ]; then exit 1; fi
"$@"; rc=$?
if [ "$rc" -gt 128 ]; then
  printf '{"signal":%d}' "$((rc - 128))" > "$status_file"
else
  printf '{"exitCode":%d}' "$rc" > "$status_file"
fi
[ "$rc" -eq 0 ]
"#;
    Arc::new(
        ProcessSubstrateBackend::new(
            SandboxSubstrate::LocalSandbox,
            vec!["test-launcher".into()],
            Arc::new(|spec: &SpawnSpec| {
                let mut argv: Vec<std::ffi::OsString> =
                    vec!["sh".into(), "-c".into(), LAUNCHER.into(), "launcher".into()];
                argv.push(spec.command_status_path.clone().into_os_string());
                argv.extend(spec.command.iter().map(Into::into));
                Ok(argv)
            }),
        )
        .expect("backend"),
    )
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn command_status_is_reported_apart_from_the_launcher_status() {
    let fx = Fixture::new();
    let m = SandboxJobManager::open(
        fx.config.clone(),
        vec![status_recording_backend()],
        HashMap::new(),
        fx.signer.clone(),
    )
    .await
    .expect("open manager");
    for (name, argv, expected) in [
        ("clean", &["true"][..], (Some(0), Some(0), None)),
        (
            "fails",
            &["sh", "-c", "exit 7"][..],
            (Some(1), Some(7), None),
        ),
        (
            "signalled",
            &["sh", "-c", "kill -TERM $$"][..],
            (Some(1), None, Some(15)),
        ),
        // No record: the command's status is unknown, not success.
        ("no-record", &["skip-record"][..], (Some(1), None, None)),
    ] {
        let created = m.create(TENANT, None, req(name, argv)).await.expect("create");
        let job = wait_state(&m, &created.job.id, |j| j.state == SandboxJobState::Exited).await;
        assert_eq!(
            (job.exit_code, job.command_exit_code, job.command_signal),
            expected,
            "{name}"
        );
        // The status survives a ledger reload (it is part of the record).
        let reloaded: SandboxJob =
            serde_json::from_value(serde_json::to_value(&job).unwrap()).unwrap();
        assert_eq!(reloaded, job);
    }
    // Records written before the field existed still deserialize.
    let mut legacy = serde_json::to_value(m.get(TENANT, "clean").unwrap()).unwrap();
    legacy.as_object_mut().unwrap().remove("commandExitCode");
    legacy.as_object_mut().unwrap().remove("commandSignal");
    let legacy: SandboxJob = serde_json::from_value(legacy).unwrap();
    assert_eq!(
        (legacy.command_exit_code, legacy.command_signal),
        (None, None)
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn destroy_kills_process_tree_and_is_idempotent() {
    let fx = Fixture::new();
    let m = fx.manager().await;
    let created = m
        .create(
            TENANT,
            None,
            req("sleeper", &["sh", "-c", "sleep 300 & sleep 300"]),
        )
        .await
        .unwrap();
    let job = wait_state(&m, &created.job.id, |j| j.state == SandboxJobState::Running).await;
    let pid = pid_of(&job);
    assert!(alive(pid));
    let destroyed = m.destroy(TENANT, "sleeper", true).await.expect("destroy by name");
    assert_eq!(destroyed.state, SandboxJobState::Destroyed);
    assert_eq!(
        destroyed.termination_reason,
        Some(SandboxTerminationReason::Destroyed)
    );
    assert!(destroyed.tombstone_expires_at.is_some());
    assert!(!alive(pid), "launcher must be gone");
    assert!(
        super::process_backend::process_start_time(pid).is_none(),
        "no residue"
    );
    // R7: second destroy is a no-op success.
    let again = m.destroy(TENANT, &job.id, true).await.expect("idempotent");
    assert_eq!(again.state, SandboxJobState::Destroyed);
    // Tombstones are hidden from the default list, visible on request.
    assert!(m.list(TENANT, &[], None, None, false).is_empty());
    assert_eq!(m.list(TENANT, &[], None, None, true).len(), 1);
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn ttl_and_idle_timeout_destroy_jobs_without_the_caller() {
    let fx = Fixture::new();
    let m = fx.manager().await;
    let mut ttl = req("ttl", &["sleep", "300"]);
    ttl.ttl_seconds = Some(1);
    let ttl = m.create(TENANT, None, ttl).await.unwrap().job;
    let mut idle = req("idle", &["sleep", "300"]);
    idle.idle_timeout_seconds = Some(1);
    let idle = m.create(TENANT, None, idle).await.unwrap().job;
    let ttl = wait_state(&m, &ttl.id, |j| j.state == SandboxJobState::Destroyed).await;
    assert_eq!(
        ttl.termination_reason,
        Some(SandboxTerminationReason::TtlExpired)
    );
    let idle = wait_state(&m, &idle.id, |j| j.state == SandboxJobState::Destroyed).await;
    assert_eq!(
        idle.termination_reason,
        Some(SandboxTerminationReason::IdleTimeout)
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn name_conflict_idempotency_capacity_and_tenancy() {
    let mut fx = Fixture::new();
    fx.config.max_concurrent_jobs = 1;
    let m = fx.manager().await;
    let first = m
        .create(
            TENANT,
            Some("key-1".into()),
            req("runner-1", &["sleep", "300"]),
        )
        .await
        .unwrap();
    // Idempotent replay: same job, no second launch.
    let replay = m
        .create(
            TENANT,
            Some("key-1".into()),
            req("runner-1", &["sleep", "300"]),
        )
        .await
        .unwrap();
    assert!(replay.replayed);
    assert_eq!(replay.job.id, first.job.id);
    // Same name without the key → 409 with the existing id.
    let conflict = m.create(TENANT, None, req("runner-1", &["true"])).await.unwrap_err();
    assert_eq!(
        conflict,
        SandboxJobError::NameConflict {
            existing_job_id: first.job.id.clone()
        }
    );
    assert_eq!(conflict.status(), 409);
    // Capacity 1 reached.
    let full = m.create(TENANT, None, req("runner-2", &["true"])).await.unwrap_err();
    assert_eq!(full.code(), "capacity-exhausted");
    // Another tenant cannot see, destroy, or reap it.
    assert_eq!(m.get("tenant-b", &first.job.id).unwrap_err().status(), 404);
    assert_eq!(
        m.destroy("tenant-b", &first.job.id, true).await.unwrap_err().status(),
        404
    );
    assert_eq!(
        m.cleanup_token("tenant-b", &first.job.cleanup_token)
            .await
            .unwrap_err()
            .status(),
        404
    );
    m.destroy(TENANT, &first.job.id, true).await.unwrap();
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn unavailable_substrate_is_rejected_before_anything_is_recorded() {
    let fx = Fixture::new();
    let m = fx.manager().await;
    for substrate in [SandboxSubstrate::Vm, SandboxSubstrate::CloudVm] {
        let mut r = req("vm-job", &["true"]);
        r.substrate = substrate;
        let err = m.create(TENANT, None, r).await.unwrap_err();
        assert_eq!(err.status(), 501);
        assert_eq!(err.code(), "substrate-unavailable");
    }
    let records = std::fs::read_dir(&fx.config.ledger_dir).unwrap().count();
    assert_eq!(records, 0, "a 501 must not write a ledger record");
    let mut bad = req("x", &["true"]);
    bad.sandbox.mode = Some("dynamic".into());
    assert_eq!(m.create(TENANT, None, bad).await.unwrap_err().status(), 422);
    let mut ttl = req("x", &["true"]);
    ttl.ttl_seconds = Some(fx.config.max_ttl_seconds + 1);
    assert_eq!(m.create(TENANT, None, ttl).await.unwrap_err().status(), 422);
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn launch_failure_is_a_recorded_failed_job() {
    let fx = Fixture::new();
    let m = fx.manager().await;
    let job = m
        .create(TENANT, None, req("broken", &["/nonexistent/launcher"]))
        .await
        .expect("a spawn failure is still a created (failed) job")
        .job;
    assert_eq!(job.state, SandboxJobState::Failed);
    assert_eq!(
        job.termination_reason,
        Some(SandboxTerminationReason::LaunchFailed)
    );
    assert!(job.error.is_some());
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn restart_reconcile_frees_jobs_left_live_by_a_crashed_server() {
    let fx = Fixture::new();
    let first = fx.manager().await;
    let job = first
        .create(TENANT, None, req("survivor", &["sleep", "300"]))
        .await
        .unwrap()
        .job;
    let pid = pid_of(&job);
    assert!(alive(pid));
    // Simulate a crash: the manager goes away without tearing anything down.
    // (The launcher's parent-death signal is tied to the *process*, which is
    // this test binary, so the job keeps running exactly as it would after a
    // server crash that the kernel did not notice.)
    std::mem::forget(first);
    let second = fx.manager().await;
    let job = second.get(TENANT, &job.id).expect("record survives restart");
    assert_eq!(job.state, SandboxJobState::Destroyed);
    assert_eq!(
        job.termination_reason,
        Some(SandboxTerminationReason::ServerRestart)
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!alive(pid), "R4: the orphaned process must be freed");
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn cleanup_token_frees_a_job_whose_ledger_is_lost() {
    let fx = Fixture::new();
    let m = fx.manager().await;
    let job = m.create(TENANT, None, req("lost", &["sleep", "300"])).await.unwrap().job;
    let pid = pid_of(&job);
    // A different server instance with the same identity but an empty ledger.
    let mut other_cfg = fx.config.clone();
    other_cfg.ledger_dir = fx.config.ledger_dir.with_file_name("other-ledger");
    let other = SandboxJobManager::open(
        other_cfg,
        vec![direct_backend()],
        HashMap::new(),
        fx.signer.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        other.cleanup_token(TENANT, &job.cleanup_token).await.unwrap(),
        SandboxCleanupOutcome::Freed
    );
    assert!(!alive(pid));
    assert_eq!(
        other.cleanup_token(TENANT, &job.cleanup_token).await.unwrap(),
        SandboxCleanupOutcome::AlreadyFreed,
        "R7: redeeming twice is a no-op"
    );
    assert_eq!(
        other.cleanup_token(TENANT, "garbage").await.unwrap_err().status(),
        400
    );
    // A server with a different identity refuses the token.
    let stranger_dir = tempfile::tempdir().unwrap();
    let stranger = SandboxJobManager::open(
        SandboxJobConfig::new(stranger_dir.path().join("l")),
        vec![direct_backend()],
        HashMap::new(),
        CapabilitySigner::load_or_generate(&stranger_dir.path().join("k")).unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(
        stranger.cleanup_token(TENANT, &job.cleanup_token).await.unwrap_err().status(),
        404
    );
}

#[tokio::test]
#[serial_test::parallel(env)]
async fn capability_manifest_is_signed_and_labels_follow_availability() {
    let fx = Fixture::new();
    let m = fx.manager().await;
    let signed = m.capabilities().unwrap();
    let pinned = fx.signer.verifying_key();
    let manifest = verify_signed_manifest(&signed, &pinned, chrono::Utc::now()).expect("verifies");
    assert!(manifest.labels.contains(&"ah-substrate-local-sandbox".to_string()));
    assert!(!manifest.labels.iter().any(|l| l == "ah-substrate-vm"));
    let vm = manifest.substrates.iter().find(|s| s.name == SandboxSubstrate::Vm).unwrap();
    assert!(!vm.available);
    assert_eq!(vm.reason.as_deref(), Some("needs AH1"));
    // Tampering with the payload breaks verification.
    let mut tampered = signed.clone();
    let forged = manifest.clone();
    let mut forged = forged;
    forged.labels.push("gpu".into());
    use base64::Engine as _;
    tampered.payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&forged).unwrap());
    assert!(verify_signed_manifest(&tampered, &pinned, chrono::Utc::now()).is_err());
    // Another key is rejected even with a valid signature of its own.
    let other = CapabilitySigner::from_key(ed25519_dalek::SigningKey::from_bytes(&[7u8; 32]));
    assert!(verify_signed_manifest(&signed, &other.verifying_key(), chrono::Utc::now()).is_err());
    // Expired manifests are rejected.
    assert!(
        verify_signed_manifest(
            &signed,
            &pinned,
            manifest.expires_at + chrono::Duration::seconds(1)
        )
        .is_err()
    );
}

mod starting_points;
mod starting_points_agentharborfs;
