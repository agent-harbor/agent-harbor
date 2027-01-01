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

/// The job command, with the workload environment laid over the launcher's by
/// `env NAME=VALUE…`: the part of the real launcher's work a lifecycle test
/// observes (`ah sandbox --workload-env-file`).
fn direct_backend() -> Arc<dyn SubstrateBackend> {
    Arc::new(
        ProcessSubstrateBackend::new(
            SandboxSubstrate::LocalSandbox,
            vec!["test-direct".into()],
            Arc::new(|spec: &SpawnSpec| {
                let mut argv: Vec<std::ffi::OsString> = vec!["env".into()];
                argv.extend(spec.workload_env.iter().map(|(k, v)| format!("{k}={v}").into()));
                argv.extend(spec.command.iter().map(Into::into));
                Ok(argv)
            }),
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

/// A job does not run in the directory of the server's own job records.
/// The gate here admits every directory, so a refusal is the server's own.
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_job_does_not_run_where_the_jobs_are_kept() {
    let mut fx = Fixture::new();
    fx.config.working_directory_gate = Some(opening_gate());
    let m = fx.manager().await;
    let ledger = fx.config.ledger_dir.clone();
    let inside = ledger.join("folder");
    std::fs::create_dir(&inside).unwrap();
    let mut refused = vec![ledger.clone(), inside, ledger.join("../ledger")];
    {
        let link = fx._dir.path().join("link");
        std::os::unix::fs::symlink(&ledger, &link).unwrap();
        refused.push(link);
    }
    for dir in refused {
        let mut request = req("job", &["true"]);
        request.working_directory = Some(dir.to_string_lossy().into_owned());
        let answer = m.create(TENANT, None, request).await;
        assert!(
            matches!(
                &answer,
                Err(SandboxJobError::InvalidRequest { field, detail })
                    if field == "workingDirectory" && detail.contains("keeps its sandbox jobs")
            ),
            "{}: {answer:?}",
            dir.display()
        );
    }
    let beside = fx._dir.path().join("ledger-2");
    std::fs::create_dir(&beside).unwrap();
    let mut request = req("job", &["true"]);
    request.working_directory = Some(beside.to_string_lossy().into_owned());
    assert!(m.create(TENANT, None, request).await.is_ok());
}

/// A folder counts as the ledger's unless it is known to lie elsewhere.
#[test]
#[serial_test::parallel(env)]
fn a_folder_that_cannot_be_resolved_counts_as_the_ledgers() {
    let dir = tempfile::tempdir().unwrap();
    let ledger = super::ledger::Ledger::open(dir.path().join("ledger")).unwrap();
    assert!(ledger.holds(&dir.path().join("missing")));
    assert!(ledger.holds(&dir.path().join("ledger")));
    assert!(!ledger.holds(dir.path()));
}

/// A job's launcher runs with the server's environment, never the request's:
/// the request's variables reach it only in the workload environment file,
/// which is private (0600), leaves the pinned daemon-identity names to the
/// daemon, and is gone once the launcher has exited (Direct-Sandbox-Launch.md
/// § The launcher's environment). The launcher here is a real `sh` that
/// records its own environment and the file it was given.
///
/// Fails if any of the request's variables is in the launcher's
/// environment, if the launcher's `HOME` or pinned values are not the
/// daemon's, or if the file is missing, readable by others, holds a pinned
/// name or outlives the launcher.
///
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_jobs_launcher_never_runs_with_a_request_variable() {
    const LAUNCHER: &str = r#"
env > "$2.env"
stat -c %a "$1" > "$2.mode" 2>/dev/null
cat "$1" > "$2.json" 2>/dev/null
exit 0
"#;
    let mut fx = Fixture::new();
    fx.config.base_env.insert("HOME".into(), "/daemon/home".into());
    fx.config.pinned_env = BTreeMap::from([
        ("AH_HOME".to_string(), Some("/daemon/ah-home".to_string())),
        ("AH_DAEMON_PID_FILE".to_string(), None),
    ]);
    let capture = fx._dir.path().join("capture");
    let capture_for_launcher = capture.clone();
    let backend: Arc<dyn SubstrateBackend> = Arc::new(
        ProcessSubstrateBackend::new(
            SandboxSubstrate::LocalSandbox,
            vec!["test-recording-launcher".into()],
            Arc::new(move |spec: &SpawnSpec| {
                Ok(vec![
                    "sh".into(),
                    "-c".into(),
                    LAUNCHER.into(),
                    "launcher".into(),
                    spec.workload_env_path.clone().into_os_string(),
                    capture_for_launcher.clone().into_os_string(),
                ])
            }),
        )
        .expect("backend"),
    );
    let m = SandboxJobManager::open(
        fx.config.clone(),
        vec![backend],
        HashMap::new(),
        fx.signer.clone(),
    )
    .await
    .expect("open manager");

    let request_only = [
        ("HOME", "/job/home"),
        ("XDG_CONFIG_HOME", "/job/config"),
        ("AH_USER_CONFIG_LOCATION", "/job/config/ah.toml"),
        ("AH_UI_THEME", "job-theme"),
        ("LD_LIBRARY_PATH", "/job/lib"),
        ("JOB_VAR", "v1"),
    ];
    let mut r = req("launcher-env", &["true"]);
    for (k, v) in request_only {
        r.env.insert(k.into(), v.into());
    }
    r.env.insert("AH_HOME".into(), "/job/ah-home".into());
    r.env.insert("AH_DAEMON_PID_FILE".into(), "/job/pid".into());
    let created = m.create(TENANT, None, r).await.expect("create");
    let job = wait_state(&m, &created.job.id, |j| j.state == SandboxJobState::Exited).await;

    let launcher_env = std::fs::read_to_string(capture.with_extension("env"))
        .expect("the launcher ran and recorded its environment");
    let launcher_env: BTreeMap<&str, &str> =
        launcher_env.lines().filter_map(|l| l.split_once('=')).collect();
    assert_eq!(
        launcher_env.get("HOME"),
        Some(&"/daemon/home"),
        "{launcher_env:?}"
    );
    assert_eq!(
        launcher_env.get("AH_HOME"),
        Some(&"/daemon/ah-home"),
        "{launcher_env:?}"
    );
    assert_eq!(
        launcher_env.get("AH_DAEMON_PID_FILE"),
        None,
        "{launcher_env:?}"
    );
    assert_eq!(
        launcher_env.get(JOB_ID_ENV),
        Some(&job.id.as_str()),
        "the launcher keeps the owner tag: {launcher_env:?}"
    );
    for (k, _) in request_only.iter().filter(|(k, _)| *k != "HOME") {
        assert!(
            !launcher_env.contains_key(k),
            "the launcher ran with the request's {k}: {launcher_env:?}"
        );
    }

    assert_eq!(
        std::fs::read_to_string(capture.with_extension("mode"))
            .unwrap_or_default()
            .trim(),
        "600",
        "the workload environment file must be private"
    );
    let workload: BTreeMap<String, String> = serde_json::from_str(
        &std::fs::read_to_string(capture.with_extension("json")).unwrap_or_default(),
    )
    .expect("the launcher was given a workload environment file");
    let mut expected: BTreeMap<String, String> =
        request_only.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    expected.insert(JOB_ID_ENV.into(), job.id.clone());
    expected.insert(JOB_NAME_ENV.into(), "launcher-env".into());
    assert_eq!(workload, expected, "pinned names stay the daemon's");
    assert!(
        !fx.config.ledger_dir.join(&job.id).join(WORKLOAD_ENV_FILE_NAME).exists(),
        "the workload environment file must be gone once the launcher exited"
    );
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
    // The launcher itself can't be started; `direct_backend`'s always can.
    let backend = ProcessSubstrateBackend::new(
        SandboxSubstrate::LocalSandbox,
        Vec::new(),
        Arc::new(|_| Ok(vec!["/nonexistent/launcher".into()])),
    )
    .expect("backend");
    let m = SandboxJobManager::open(
        fx.config.clone(),
        vec![Arc::new(backend)],
        HashMap::new(),
        fx.signer.clone(),
    )
    .await
    .expect("open manager");
    let job = m
        .create(TENANT, None, req("broken", &["true"]))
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

/// A server whose own places forbid it creates no job on any substrate: `501`
/// with the setting's name, and nothing is recorded.
///
/// Falsifying mutation: `create` does not ask `launch_refusal`.
#[tokio::test]
#[serial_test::serial(env)]
async fn a_job_is_refused_for_the_servers_places() {
    let _env = crate::test_env::EnvSnapshot::take();
    let fx = Fixture::new();
    std::env::set_var("AH_HOME", fx._dir.path());
    for name in [
        "XDG_CONFIG_HOME",
        "AH_USER_CONFIG_LOCATION",
        "AH_CHAT_HISTORY_KEY_FILE",
        "AH_RECORDINGS_DIR",
    ] {
        std::env::remove_var(name);
    }
    let m = fx.manager().await;
    let recorded = || std::fs::read_dir(&fx.config.ledger_dir).unwrap().count();
    let before = recorded();
    std::env::set_var("AH_RECORDINGS_DIR", fx._dir.path().join("recordings"));
    for substrate in [SandboxSubstrate::LocalSandbox, SandboxSubstrate::Vm] {
        let mut request = req("refused", &["true"]);
        request.substrate = substrate;
        let refused = m.create(TENANT, None, request).await.expect_err("the job is refused");
        assert_eq!(refused.status(), 501, "{refused:?}");
        assert!(
            refused.detail().contains("AH_RECORDINGS_DIR is set"),
            "{refused:?}"
        );
    }
    assert_eq!(recorded(), before, "a refused job was recorded");

    std::env::remove_var("AH_RECORDINGS_DIR");
    let job = m.create(TENANT, None, req("refused", &["true"])).await.expect("control").job;
    wait_state(&m, &job.id, |j| j.state == SandboxJobState::Exited).await;
}

mod starting_points;
mod starting_points_agentharborfs;

/// A launcher's record is the command's only where it agrees with the
/// launcher's own exit status, which is 0 only when the command succeeded: a
/// job that can reach the record's folder and keeps the launcher from writing
/// cannot have a success it planted there taken for its command's.
///
/// Falsifying mutation: the job's exit takes the record whatever the
/// launcher's status.
#[test]
fn a_record_that_disagrees_with_its_launcher_is_not_the_commands() {
    use std::os::unix::process::ExitStatusExt as _;
    let dir = tempfile::tempdir().unwrap();
    let record = dir.path().join("command-status.json");
    let (succeeded, failed) = (
        std::process::ExitStatus::from_raw(0),
        std::process::ExitStatus::from_raw(1 << 8),
    );
    std::fs::write(&record, br#"{"exitCode":0}"#).unwrap();
    assert_eq!(super::CommandStatus::read_beside(&record, failed), None);
    assert_eq!(
        super::CommandStatus::read_beside(&record, succeeded).and_then(|s| s.exit_code),
        Some(0)
    );
    std::fs::write(&record, br#"{"signal":9}"#).unwrap();
    assert_eq!(super::CommandStatus::read_beside(&record, succeeded), None);
    assert_eq!(
        super::CommandStatus::read_beside(&record, failed).and_then(|s| s.signal),
        Some(9)
    );
}

/// A test gate that admits every directory: it opens the one it is given.
fn opening_gate() -> WorkingDirectoryGate {
    WorkingDirectoryGate(Arc::new(|requested: &std::path::Path| {
        let opened = std::fs::File::open(requested).map_err(|e| e.to_string())?;
        Ok(OpenedWorkingDirectory {
            fd: Arc::new(std::os::fd::OwnedFd::from(opened)),
            path: requested.to_path_buf(),
        })
    }))
}

/// A test gate that opens the directory it is given, then renames it away
/// and puts a link to `swap_to` at its path, so that the path names another
/// directory by the time the job starts.
fn swapping_gate(swap_to: std::path::PathBuf) -> WorkingDirectoryGate {
    WorkingDirectoryGate(Arc::new(move |requested: &std::path::Path| {
        let opened = std::fs::File::open(requested).map_err(|e| e.to_string())?;
        let moved = requested.with_extension("moved");
        std::fs::rename(requested, &moved).map_err(|e| e.to_string())?;
        std::os::unix::fs::symlink(&swap_to, requested).map_err(|e| e.to_string())?;
        Ok(OpenedWorkingDirectory {
            fd: Arc::new(std::os::fd::OwnedFd::from(opened)),
            path: requested.to_path_buf(),
        })
    }))
}

/// The job's launcher starts in the directory the gate opened, not at its
/// path, which by then names another directory (Direct-Sandbox-Launch.md,
/// `workingDirectory`). The launcher here is `env`; the real one then
/// refuses to start because the path no longer names its directory
/// (`ah_cli::sandbox_job_workspace::check_path_names_directory`). Control: a
/// process started by the same path after the same swap is in the other
/// directory.
#[tokio::test]
async fn a_job_starts_in_the_directory_the_gate_opened_whatever_its_path_now_names() {
    let mut fx = Fixture::new();
    let base = fx._dir.path().join("wd");
    let (checked, other) = (base.join("checked"), base.join("other"));
    for (dir, marker) in [(&checked, "checked"), (&other, "other")] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("marker"), marker).unwrap();
    }
    fx.config.working_directory_gate = Some(swapping_gate(other.clone()));
    let m = fx.manager().await;
    let mut r = req("opened-directory", &["sh", "-c", "cat marker"]);
    r.working_directory = Some(checked.to_string_lossy().into_owned());
    let created = m.create(TENANT, None, r).await.expect("create");
    let job = wait_state(&m, &created.job.id, |j| j.state.is_terminal()).await;
    assert_eq!(job.exit_code, Some(0), "{job:?}");
    assert_eq!(
        read_log(&m, &job.id, "stdout"),
        "checked",
        "the job must run in the directory the gate opened, not where its path now leads"
    );
    let mut by_path = std::process::Command::new("sh");
    ah_core::server_secrets::scrub_std(&mut by_path);
    by_path.args(["-c", "cat marker"]).current_dir(&checked);
    let by_path =
        ah_process_output::ReliableOutput::reliable_output(&mut by_path).expect("control process");
    assert_eq!(
        String::from_utf8_lossy(&by_path.stdout),
        "other",
        "control: after the swap the path leads to the other directory"
    );
}

/// Without a gate every `workingDirectory` of a local-sandbox job is refused,
/// with nothing recorded; a gate's refusal is a 400 naming the field.
#[tokio::test]
async fn a_working_directory_is_refused_without_a_gate_and_when_the_gate_refuses() {
    let fx = Fixture::new();
    let dir = fx._dir.path().join("wd");
    std::fs::create_dir_all(&dir).unwrap();
    let m = fx.manager().await;
    let mut r = req("no-gate", &["true"]);
    r.working_directory = Some(dir.to_string_lossy().into_owned());
    match m.create(TENANT, None, r).await {
        Err(SandboxJobError::InvalidRequest { field, .. }) => assert_eq!(field, "workingDirectory"),
        other => panic!("a server without a gate must refuse a workingDirectory: {other:?}"),
    }
    assert!(
        m.list(TENANT, &[], None, None, true).is_empty(),
        "nothing is recorded for a refused job"
    );

    let mut fx = Fixture::new();
    fx.config.working_directory_gate =
        Some(WorkingDirectoryGate(Arc::new(|_: &std::path::Path| {
            Err("is not inside a workspace root".to_string())
        })));
    let m = fx.manager().await;
    let mut r = req("gate-refuses", &["true"]);
    r.working_directory = Some(dir.to_string_lossy().into_owned());
    match m.create(TENANT, None, r).await {
        Err(SandboxJobError::InvalidRequest { field, detail }) => {
            assert_eq!(field, "workingDirectory");
            assert!(detail.contains("workspace root"), "{detail}");
        }
        other => panic!("the gate's refusal must reach the caller: {other:?}"),
    }
}

/// A replayed Idempotency-Key returns the original job before the
/// working-directory gate runs: the replay gets its job even when the gate
/// would refuse the directory now, and the gate opens nothing for it.
///
/// Falsifying mutation: `if let Some(job) = idempotency_key.as_ref().and_then(|key| {` -> `if let Some(job) = idempotency_key.as_ref().filter(|_| false).and_then(|key| {`
///
/// @tag unit
#[tokio::test]
#[serial_test::parallel(env)]
async fn a_replayed_idempotency_key_returns_its_job_before_the_gate_runs() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let mut fx = Fixture::new();
    let dir = fx._dir.path().join("wd");
    std::fs::create_dir_all(&dir).unwrap();
    let calls = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&calls);
    fx.config.working_directory_gate = Some(WorkingDirectoryGate(Arc::new(
        move |requested: &std::path::Path| {
            if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                return Err("is not inside a workspace root".to_string());
            }
            let opened = std::fs::File::open(requested).map_err(|e| e.to_string())?;
            Ok(OpenedWorkingDirectory {
                fd: Arc::new(std::os::fd::OwnedFd::from(opened)),
                path: requested.to_path_buf(),
            })
        },
    )));
    let m = fx.manager().await;
    let request = || {
        let mut r = req("replayed", &["true"]);
        r.working_directory = Some(dir.to_string_lossy().into_owned());
        r
    };
    let first = m.create(TENANT, Some("key-replay".into()), request()).await.expect("create");
    let replay = m
        .create(TENANT, Some("key-replay".into()), request())
        .await
        .expect("a replay must return the original job, not the gate's refusal");
    assert!(replay.replayed);
    assert_eq!(replay.job.id, first.job.id);
    assert_eq!(
        calls.load(Ordering::SeqCst),
        1,
        "a replay must not run the gate"
    );
}

/// The workload environment file is always created new and never through a
/// link: a file already at its path, a link there to a file and a link to
/// nothing each make the write fail, and what was there or where the link
/// leads is left untouched (Direct-Sandbox-Launch.md § The launcher's
/// environment). Control: at a free path the file is written, private
/// (0600), with the variables it was given.
///
/// Falsifying mutation: `options.write(true).create_new(true);` -> `options.write(true).create(true).truncate(true);`
///
/// @tag unit
#[test]
fn a_workload_env_file_is_never_written_over_a_planted_file_or_through_a_link() {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().expect("tempdir");
    let env = BTreeMap::from([("JOB_VAR".to_string(), "v".to_string())]);
    let write = |path: &std::path::Path| process_backend::write_workload_env(path, &env);
    let target = dir.path().join("target");
    std::fs::write(&target, "untouched").unwrap();

    let planted = dir.path().join("planted.json");
    std::fs::write(&planted, "planted").unwrap();
    assert!(
        write(&planted).is_err(),
        "a file already at the path must make the write fail"
    );
    assert_eq!(
        std::fs::read_to_string(&planted).unwrap(),
        "planted",
        "the planted file must be left untouched"
    );

    let link = dir.path().join("link.json");
    std::os::unix::fs::symlink(&target, &link).unwrap();
    assert!(
        write(&link).is_err(),
        "a link at the path must make the write fail"
    );
    assert_eq!(
        std::fs::read_to_string(&target).unwrap(),
        "untouched",
        "the link's target must be left untouched"
    );

    let dangling = dir.path().join("dangling.json");
    let would_be = dir.path().join("would-be-created");
    std::os::unix::fs::symlink(&would_be, &dangling).unwrap();
    assert!(
        write(&dangling).is_err(),
        "a link to nothing at the path must make the write fail"
    );
    assert!(
        !would_be.exists(),
        "nothing may be created where the link leads"
    );

    let fresh = dir.path().join("fresh.json");
    write(&fresh).expect("control: a free path is written");
    let mode = std::fs::metadata(&fresh).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600, "the file must be private");
    let written: BTreeMap<String, String> =
        serde_json::from_str(&std::fs::read_to_string(&fresh).unwrap()).unwrap();
    assert_eq!(written, env);
}
