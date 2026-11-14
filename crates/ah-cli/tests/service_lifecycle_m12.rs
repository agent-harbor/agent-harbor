// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M12 — "install Agent Harbor as a Windows service" verification.
//!
//! Three things are under test:
//!
//! 1. **Lifecycle.** Install the enrollment-daemon service, confirm it
//!    reaches `RUNNING`, stop it, confirm it reaches `STOPPED` *and*
//!    that it removed its PID file. The PID-file assertion is the load-
//!    bearing one: an SCM stop arrives through the service control
//!    handler, not as a console control event, so the file only
//!    disappears if the handler routed the stop into the daemon's
//!    graceful drain rather than the SCM killing the process outright.
//!
//! 2. **Idempotence and clean removal.** A second `enable` reconciles
//!    rather than failing, and `disable` leaves no
//!    `HKLM\SYSTEM\CurrentControlSet\Services\<name>` key behind.
//!
//! 3. **On-demand activation.** A `GET /api/v1/sessions/{id}/diff` for
//!    an executor whose presence is unknown returns
//!    `503 executor_unreachable` when nothing can wake it, and succeeds
//!    once `WindowsScmActivator` — the M12 replacement for the LR1
//!    "not yet implemented" stub — starts the registered service.
//!
//! Registering a Windows service needs Administrator rights
//! (`OpenSCManagerW(SC_MANAGER_ALL_ACCESS)` fails with
//! `ERROR_ACCESS_DENIED` otherwise), which CI does not grant. Those
//! tests therefore skip through `ci-skip-tracker`, naming the missing
//! privilege, rather than passing vacuously.

#![allow(clippy::disallowed_methods)]

use ah_cli::enroll::paths::EnrollmentPaths;
use ah_cli::service::{self, ServiceState};
use ah_process_output::ReliableOutput;

/// Regression guard that runs on every platform, elevated or not:
/// `ah login service <verb>` must no longer be an M9 `TODO` print.
///
/// Deliberately makes no claim about the exit status — on a host with
/// no service supervisor at all (a bare container without systemd) the
/// honest outcome is a clear error, not success. What must never come
/// back is the stub text.
///
/// Unlike the [`scm`] tests below this one cannot use a throwaway
/// service name: `ah login service` has no `--service-name` flag, so
/// `enable`/`disable`/`restart` necessarily drive the *real*
/// per-host registration. It therefore refuses to run the mutating
/// verbs when that registration already exists — re-pointing a
/// developer's or a CI runner's live enrollment daemon at a tempdir and
/// then deleting it is not something a regression guard gets to do.
#[test]
fn enroll_daemon_subcommands_are_no_longer_m9_todo_stubs() {
    let ah = assert_cmd::cargo::cargo_bin("ah");
    let state = tempfile::tempdir().expect("state tempdir");

    // `status` is read-only and always safe; the other three register,
    // reconfigure and remove the real service.
    let mut verbs: Vec<&str> = vec!["status"];
    let host_service_is_installed = EnrollmentPaths::resolve(Some(state.path()), None)
        .ok()
        .and_then(|p| service::enrollment_daemon_spec(&p).ok())
        .and_then(|spec| service::status(&spec).ok())
        .is_some_and(|st| st != ServiceState::NotInstalled);
    if host_service_is_installed {
        ci_skip_tracker::record_skipped_test(
            "enroll_daemon_subcommands_are_no_longer_m9_todo_stubs::mutating_verbs",
            "a real enrollment-daemon service is registered on this host; enable/disable/\
             restart would clobber it, and `ah login service` has no throwaway-name flag",
        );
    } else {
        verbs.extend(["enable", "disable", "restart"]);
    }

    // The control socket too: its default directory is under
    // `$XDG_RUNTIME_DIR`, which `--state-dir` does not move.
    let control_socket = state.path().join("enrollment-daemon.ctl.sock");
    for verb in verbs {
        let out = std::process::Command::new(&ah)
            .args([
                "login",
                "--state-dir",
                &state.path().to_string_lossy(),
                "--control-socket",
                &control_socket.to_string_lossy(),
                "service",
                verb,
            ])
            .reliable_output()
            .unwrap_or_else(|e| panic!("spawn `ah login service {verb}`: {e}"));
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !combined.contains("TODO(M9)"),
            "`ah login service {verb}` still prints the M9 stub: {combined}"
        );
        // The stub check alone would also pass for a command line that no
        // longer parses; a usage error is not "a clear error from the
        // service manager".
        assert!(
            out.status.code() != Some(2) && !combined.contains("unrecognized subcommand"),
            "`ah login service {verb}` must reach the service manager, not fail to parse: \
             {combined}"
        );
    }
}

// ---------------------------------------------------------------------
// Windows SCM end-to-end
// ---------------------------------------------------------------------

#[cfg(windows)]
mod scm {
    use super::*;

    // Kept local to this module so a non-Windows build of this file does
    // not trip `unused_imports`.
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use ah_cli::service::{ServiceSpec, windows_scm};

    /// Reason recorded through `ci-skip-tracker` when the session is
    /// not elevated. Concrete about *which* privilege is missing so a
    /// CI reader can act on it.
    const NEEDS_ADMIN: &str = "requires Administrator rights: CreateServiceW/DeleteService need \
         OpenSCManagerW(SC_MANAGER_ALL_ACCESS)";

    /// A throwaway SCM service name, unique per test *and* per process,
    /// so the suite never touches a real `ah-enrollment-daemon`
    /// installation on the host it runs on.
    fn throwaway_service_name(tag: &str) -> String {
        format!("ah-m12-{tag}-{}", std::process::id())
    }

    /// Removes the service on drop so a panicking assertion cannot
    /// leave an SCM registration (or a running LocalSystem process)
    /// behind on the developer's machine.
    struct ServiceGuard {
        spec: ServiceSpec,
    }

    impl Drop for ServiceGuard {
        fn drop(&mut self) {
            let _ = service::disable(&self.spec);
        }
    }

    /// Build a spec for a throwaway service backed by a fresh state
    /// directory. Returns the guard, the spec, and the tempdir (which
    /// must outlive the service).
    fn stage(tag: &str) -> (ServiceGuard, ServiceSpec, tempfile::TempDir) {
        let tmp = tempfile::tempdir().expect("state tempdir");
        let name = throwaway_service_name(tag);
        // The control socket is an `ah-ipc` named pipe on Windows, so
        // its "path" is a pipe name rather than a filesystem path; make
        // it unique per test the same way the service name is.
        let paths = EnrollmentPaths {
            state_dir: tmp.path().to_path_buf(),
            control_socket: PathBuf::from(format!(r"\\.\pipe\{name}.ctl")),
        };
        let mut spec = service::build_spec(&name, &paths).expect("build service spec");
        // `build_spec` resolves `current_exe()`, which inside an
        // integration test is the *test* binary. Point it at the real
        // `ah` the SCM must run.
        spec.program = assert_cmd::cargo::cargo_bin("ah");
        // Nothing else needs adjusting: `args` never mentions the
        // program path, and `command_line()` reads `program` fresh.
        (ServiceGuard { spec: spec.clone() }, spec, tmp)
    }

    fn wait_for<F: Fn() -> bool>(what: &str, timeout: Duration, pred: F) {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if pred() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out after {timeout:?} waiting for {what}"
            );
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// Ask the registry directly whether the SCM key still exists.
    /// `ServiceState::NotInstalled` already proves the SCM forgot the
    /// service; this proves the *registry* did too, which is the
    /// "removal leaves no registry residue" deliverable.
    fn registry_key_exists(name: &str) -> bool {
        use ah_process_output::ReliableOutput;
        let out = std::process::Command::new("reg")
            .args([
                "query",
                &format!(r"HKLM\SYSTEM\CurrentControlSet\Services\{name}"),
            ])
            .reliable_output()
            .expect("spawn reg.exe");
        out.status.success()
    }

    fn pid_file_pid(path: &Path) -> Option<u32> {
        let text = std::fs::read_to_string(path).ok()?;
        let v: serde_json::Value = serde_json::from_str(&text).ok()?;
        v.get("pid")?.as_u64().map(|p| p as u32)
    }

    /// Deliverables: `enable` registers and starts the service; the
    /// daemon reports RUNNING through the SCM dispatcher; an SCM stop
    /// drains it the way a console control event does (proved by the
    /// PID file being removed rather than orphaned).
    #[test]
    fn scm_service_reaches_running_then_stops_and_cleans_its_pid_file() {
        if !windows_scm::has_service_control_rights() {
            ci_skip_tracker::skip_void!(NEEDS_ADMIN);
        }
        let (_guard, spec, _tmp) = stage("lifecycle");

        service::enable(&spec).expect("enable the throwaway enrollment-daemon service");
        assert_eq!(
            service::status(&spec).expect("query status"),
            ServiceState::Running,
            "the service must report RUNNING after `enable`"
        );

        // The daemon reports SERVICE_RUNNING only after its sockets are
        // bound, and it publishes the PID file before that, so the file
        // is already there.
        wait_for(
            "the service PID file to appear",
            Duration::from_secs(20),
            || spec.pid_file.exists(),
        );
        let pid = pid_file_pid(&spec.pid_file).expect("PID file must be well-formed JSON");
        assert!(pid > 0, "PID file recorded pid {pid}");

        // An SCM stop is delivered through the service control handler,
        // not as a console control event.
        windows_scm::stop(&spec).expect("stop the service through the SCM");
        assert_eq!(
            service::status(&spec).expect("query status"),
            ServiceState::Stopped,
            "the service must report STOPPED after the SCM stop"
        );
        assert!(
            !spec.pid_file.exists(),
            "the SCM stop must drain the daemon the way a console control event does; \
             a leftover PID file at {} means the process was killed instead",
            spec.pid_file.display()
        );
    }

    /// Deliverable: install is idempotent, and removal leaves no
    /// registry residue.
    #[test]
    fn scm_registration_is_idempotent_and_removal_leaves_no_registry_residue() {
        if !windows_scm::has_service_control_rights() {
            ci_skip_tracker::skip_void!(NEEDS_ADMIN);
        }
        let (_guard, spec, _tmp) = stage("idempotent");

        service::enable(&spec).expect("first enable");
        assert!(registry_key_exists(&spec.name), "SCM key must exist");

        // Second enable must reconcile, not fail with ERROR_SERVICE_EXISTS.
        service::enable(&spec).expect("second enable must be idempotent");
        assert_eq!(
            service::status(&spec).expect("query status"),
            ServiceState::Running
        );

        // `restart` on a registered service is a stop-then-start.
        service::restart(&spec).expect("restart");
        assert_eq!(
            service::status(&spec).expect("query status"),
            ServiceState::Running
        );

        service::disable(&spec).expect("disable");
        assert_eq!(
            service::status(&spec).expect("query status"),
            ServiceState::NotInstalled
        );
        wait_for(
            "the SCM registry key to disappear",
            Duration::from_secs(15),
            || !registry_key_exists(&spec.name),
        );

        // Disabling twice is a no-op success, not an error.
        service::disable(&spec).expect("second disable must be idempotent");
    }

    /// Deliverable: `WindowsScmActivator::activate` starts the executor
    /// service instead of returning "not yet implemented".
    ///
    /// Verification: with the service registered but stopped, a
    /// `GET /api/v1/sessions/{id}/diff` first returns
    /// `503 executor_unreachable` (nothing brings the executor back),
    /// and then succeeds once the activator has started the service and
    /// the executor is present.
    #[tokio::test(flavor = "multi_thread")]
    async fn executor_dispatch_succeeds_once_the_scm_service_is_activated() {
        if !windows_scm::has_service_control_rights() {
            ci_skip_tracker::skip_void!(NEEDS_ADMIN);
        }

        let (_guard, spec, _tmp) = stage("activate");
        let executor_id = spec.name.clone();
        let session_id = format!("sess-{executor_id}");

        // Register + start, then stop: the service must exist and be
        // STOPPED so the activator is the only thing that can bring it
        // back.
        tokio::task::block_in_place(|| {
            service::enable(&spec).expect("register the throwaway service");
            windows_scm::stop(&spec).expect("stop it so the activator has work to do");
        });
        assert!(!spec.pid_file.exists(), "the daemon must be stopped");

        let harness = harness::spawn(&session_id, &executor_id, Duration::from_millis(400)).await;

        // Baseline: nothing can make this executor present inside a
        // 400 ms activation wait, so the dispatch surfaces the
        // structured 503 the milestone names.
        let resp = harness.get_diff().await;
        assert_eq!(
            resp.0,
            reqwest::StatusCode::SERVICE_UNAVAILABLE,
            "expected the executor_unreachable 503 baseline, got {}: {}",
            resp.0,
            resp.1
        );
        let body: serde_json::Value = serde_json::from_str(&resp.1).expect("503 body is JSON");
        assert_eq!(
            body.get("code").and_then(|v| v.as_str()),
            Some("executor_unreachable"),
            "{body}"
        );

        // Now give the dispatcher a realistic activation window and a
        // stand-in for the QUIC heartbeat: the moment the *real*
        // service has started (proved by its PID file appearing,
        // which only the daemon writes) the executor is registered
        // present, exactly as a `Hello` + heartbeat would.
        let harness = harness::spawn(&session_id, &executor_id, Duration::from_secs(25)).await;
        let presence = harness.presence.clone();
        let pid_file = spec.pid_file.clone();
        let exec = executor_id.clone();
        let heartbeat = tokio::spawn(async move {
            // Wait for the activator's effect, not for a fixed delay.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(24);
            while !pid_file.exists() {
                if tokio::time::Instant::now() >= deadline {
                    return false;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            // Keep heartbeating: a single registration goes `degraded`
            // then `lost` under `PresenceConfig::tight_for_tests`.
            loop {
                presence.register(&exec, &exec, std::time::Instant::now()).await;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });

        let resp = harness.get_diff().await;
        heartbeat.abort();

        assert_eq!(
            resp.0,
            reqwest::StatusCode::OK,
            "the dispatch must succeed once the SCM activator started the executor \
             service; body: {}",
            resp.1
        );
        assert!(
            resp.1.contains("snap-head"),
            "the successful dispatch must carry the pull-RPC payload: {}",
            resp.1
        );

        // And the activation really did start the service.
        let state = tokio::task::block_in_place(|| service::status(&spec).expect("query status"));
        assert!(
            state.is_live(),
            "the SCM activator should have left the service running, saw {state}"
        );
        assert!(
            spec.pid_file.exists(),
            "the activated service should have published its PID file"
        );
    }

    /// Minimal REST harness: the same shape as
    /// `crates/ah-rest-server/tests/executor_activation.rs`, but with
    /// the *real* [`ah_cli::server::service_activator::WindowsScmActivator`]
    /// installed instead of `MockActivator`.
    mod harness {
        use std::sync::Arc;
        use std::time::Duration;

        use ah_executor_control_proto::{
            PullRpcError, PullRpcRequest, PullRpcResponse, SessionDiffPayload,
        };
        use ah_local_db::test_insert_minimal_session_row;
        use ah_rest_server::{
            Server, ServerConfig,
            dependencies::DefaultServerDependencies,
            executor_presence::{ExecutorPresenceRegistry, PresenceConfig},
            executor_routing::{
                ExecutorPullClient, ExecutorSessionRouter, PullClientError, StaticExecutorRouter,
            },
        };
        use async_trait::async_trait;

        struct StubPullClient {
            diff: SessionDiffPayload,
        }

        #[async_trait]
        impl ExecutorPullClient for StubPullClient {
            async fn call(
                &self,
                request: PullRpcRequest,
            ) -> Result<PullRpcResponse, PullClientError> {
                match request {
                    PullRpcRequest::GetSessionDiff { .. } => {
                        Ok(PullRpcResponse::SessionDiff(self.diff.clone()))
                    }
                    _ => Ok(PullRpcResponse::Error(PullRpcError::not_implemented(
                        "M12 test wires get_session_diff only",
                    ))),
                }
            }
        }

        pub struct Harness {
            base_url: String,
            session_id: String,
            pub presence: Arc<ExecutorPresenceRegistry>,
            _tmp: tempfile::TempDir,
        }

        impl Harness {
            /// `GET /api/v1/sessions/{id}/diff` → `(status, body)`.
            pub async fn get_diff(&self) -> (reqwest::StatusCode, String) {
                let url = format!("{}/api/v1/sessions/{}/diff", self.base_url, self.session_id);
                let resp = reqwest::Client::new().get(&url).send().await.expect("GET session diff");
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                (status, body)
            }
        }

        fn fixture_diff(session_id: &str) -> SessionDiffPayload {
            SessionDiffPayload {
                session_id: session_id.to_string(),
                from_snapshot_id: "snap-base".into(),
                to_snapshot_id: "snap-head".into(),
                diff: "diff --git a/x b/x\n".into(),
                stat: " x | 1 +-".into(),
                files_changed: 1,
                lines_added: 1,
                lines_removed: 0,
                files: Vec::new(),
            }
        }

        pub async fn spawn(
            session_id: &str,
            executor_id: &str,
            activation_wait: Duration,
        ) -> Harness {
            let tmp = tempfile::tempdir().expect("rest tempdir");
            let config = ServerConfig {
                bind_addr: "127.0.0.1:0".parse().expect("ephemeral bind address"),
                database_path: tmp.path().join("rest.sqlite").to_string_lossy().into_owned(),
                recordings_dir: Some(tmp.path().join("recordings")),
                enable_cors: true,
                ..Default::default()
            };
            let deps = DefaultServerDependencies::new_read_only(config.clone())
                .await
                .expect("server deps");
            let (mut state, mut abort_handles) = deps.into_state_with_abort_handles();

            let presence = Arc::new(ExecutorPresenceRegistry::new(
                PresenceConfig::tight_for_tests(),
            ));
            state.executor_presence = presence.clone();

            // The whole point of the test: the production Windows
            // activator, not a mock.
            let activator: Arc<dyn ah_rest_server::service_activator::ServiceActivator> =
                Arc::new(ah_cli::server::service_activator::WindowsScmActivator::new());
            state.executor_activator = activator.clone();
            state.executor_activation_wait = activation_wait;
            state.executor_presence.set_activator(activator).await;

            let pull: Arc<dyn ExecutorPullClient> = Arc::new(StubPullClient {
                diff: fixture_diff(session_id),
            });
            let router = Arc::new(StaticExecutorRouter::new());
            router
                .set_executor_route(session_id.to_string(), executor_id.to_string(), pull)
                .await;
            state.executor_session_router = Some(router as Arc<dyn ExecutorSessionRouter>);

            test_insert_minimal_session_row(
                state.db.pool(),
                session_id,
                "00000000-0000-0000-0000-000000000000",
            )
            .await
            .expect("seed session row");

            let server = Server::with_state(config, state).await.expect("server");
            let bound = server.bind().await.expect("bind server");
            let base_url = format!("http://{}", bound.local_addr());
            tokio::spawn(async move {
                bound.serve().await.expect("serve M12 test requests");
                for abort in abort_handles.drain(..) {
                    abort.abort();
                }
            });

            let healthz = format!("{base_url}/api/v1/healthz");
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                if let Ok(r) = reqwest::Client::new().get(&healthz).send().await {
                    if r.status().is_success() {
                        break;
                    }
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "REST server never became healthy at {healthz}"
                );
                tokio::time::sleep(Duration::from_millis(50)).await;
            }

            Harness {
                base_url,
                session_id: session_id.to_string(),
                presence,
                _tmp: tmp,
            }
        }
    }
}
