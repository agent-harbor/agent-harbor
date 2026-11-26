// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Regression coverage for loop-mode daemon namespace ownership.

use anyhow::{Context, Result};
use loop_modes_e2e::{LoopModeTest, workspace_root};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::Duration;
use sysinfo::{
    Pid as SysPid, ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind,
};
use uuid::Uuid;

const REMOVED_ENDPOINT_ALIASES: &[&str] = &[
    "AH_ACP_TEST_INPROC_DAEMON",
    "AH_ACTIVATION_STORE",
    "AH_DAEMON_CLIENT_NO_AUTOSPAWN",
    "AH_DAEMON_INPROC",
    "AH_DAEMON_PAYLOAD_ROOT",
    "AH_DAEMON_SOCKET",
    "AH_DAEMON_URL",
    "AH_FLEET_URL",
    "AH_NOTIFICATION_SOCKET",
    "AH_RECORDER_IPC_SOCKET",
    "AH_RECORDER_SOCKET",
    "AH_REMOTE_SERVER",
    "AH_REST_BASE_URL",
    "AH_REST_BEARER",
    "AH_REST_TOKEN",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_RUNTIME_VERSION",
    "AH_SDK_BASE_URL",
    "AH_SDK_TOKEN",
    "AH_SERVER_PORT",
    "AH_TASK_MANAGER_DIRECT_SOCKET",
    "AH_TASK_MANAGER_SOCKET",
];

/// Persistent full output for this process-heavy test.
///
/// A passing run stays silent. On failure, the test runner receives only this
/// file's path and size while the child output, daemon logs, endpoint identities,
/// and cleanup evidence remain available on disk.
struct TestLog {
    file: File,
    path: PathBuf,
}

impl TestLog {
    fn new(test_name: &str) -> Result<Self> {
        let directory = workspace_root().join("target/test-logs/loop-modes");
        fs::create_dir_all(&directory).with_context(|| {
            format!(
                "create loop-mode test log directory {}",
                directory.display()
            )
        })?;
        let path = directory.join(format!("{test_name}-{}.log", Uuid::new_v4()));
        let mut file = File::create(&path)
            .with_context(|| format!("create unique loop-mode test log {}", path.display()))?;
        writeln!(file, "test={test_name}")?;
        file.flush()?;
        Ok(Self { file, path })
    }

    fn append(&mut self, message: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", message.as_ref())
            .with_context(|| format!("append loop-mode test log {}", self.path.display()))?;
        self.file
            .flush()
            .with_context(|| format!("flush loop-mode test log {}", self.path.display()))
    }

    fn append_child_output(
        &mut self,
        label: &str,
        stdout: &str,
        stderr: &str,
        success: bool,
    ) -> Result<()> {
        self.append(format!(
            "=== {label} ===\nsuccess={success}\n--- stdout ---\n{stdout}\n--- stderr ---\n{stderr}\n=== end {label} ==="
        ))
    }

    fn append_file(&mut self, label: &str, path: &Path) -> Result<()> {
        let contents = fs::read_to_string(path)
            .unwrap_or_else(|error| format!("<could not read {}: {error}>", path.display()));
        self.append(format!(
            "=== {label}: {} ===\n{contents}\n=== end {label} ===",
            path.display()
        ))
    }

    fn failure_hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|metadata| metadata.len()).unwrap_or(0);
        format!("log={} size={} bytes", self.path.display(), size)
    }
}

/// Restore every ambient endpoint even when the test fails while its daemons
/// are live. This integration-test binary contains only this test, so changing
/// process-global environment cannot race another test thread.
struct AmbientEnvironment {
    original: Vec<(&'static str, Option<OsString>)>,
}

impl AmbientEnvironment {
    fn install(values: Vec<(&'static str, OsString)>) -> Self {
        let original = values.iter().map(|(key, _)| (*key, std::env::var_os(key))).collect();
        for (key, value) in values {
            std::env::set_var(key, value);
        }
        Self { original }
    }
}

impl Drop for AmbientEnvironment {
    fn drop(&mut self) {
        for (key, value) in self.original.drain(..).rev() {
            match value {
                Some(value) => std::env::set_var(key, value),
                None => std::env::remove_var(key),
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct ProcessIdentity {
    pid: u32,
    start_time: u64,
}

fn refresh_process(pid: u32) -> System {
    let mut system = System::new();
    let pids = [SysPid::from_u32(pid)];
    // Test: reads the daemon's environment and status (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::new(),
    );
    system
}

fn capture_process(pid: u32) -> Result<ProcessIdentity> {
    let system = refresh_process(pid);
    let process = system
        .process(SysPid::from_u32(pid))
        .with_context(|| format!("daemon process {pid} disappeared before identity capture"))?;
    anyhow::ensure!(
        process.status() != ProcessStatus::Zombie,
        "daemon process {pid} was already a zombie"
    );
    Ok(ProcessIdentity {
        pid,
        start_time: process.start_time(),
    })
}

fn process_identity_is_live(identity: ProcessIdentity) -> bool {
    let system = refresh_process(identity.pid);
    system.process(SysPid::from_u32(identity.pid)).is_some_and(|process| {
        process.start_time() == identity.start_time && process.status() != ProcessStatus::Zombie
    })
}

fn process_environment(pid: u32) -> Result<Vec<OsString>> {
    let mut system = System::new();
    let pids = [SysPid::from_u32(pid)];
    // Test: reads the daemon's environment and status (RA-M6).
    #[allow(clippy::disallowed_methods)]
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&pids),
        true,
        ProcessRefreshKind::new().with_environ(UpdateKind::Always),
    );
    let process = system
        .process(SysPid::from_u32(pid))
        .with_context(|| format!("daemon process {pid} disappeared before environment capture"))?;
    anyhow::ensure!(
        process.status() != ProcessStatus::Zombie,
        "daemon process {pid} became a zombie before environment capture"
    );
    Ok(process.environ().to_vec())
}

fn environment_assignment(key: &str, value: &OsStr) -> OsString {
    let mut assignment = OsString::from(key);
    assignment.push("=");
    assignment.push(value);
    assignment
}

fn environment_has_key(environment: &[OsString], key: &str) -> bool {
    let mut prefix = OsString::from(key);
    prefix.push("=");
    environment.iter().any(|entry| {
        entry
            .as_os_str()
            .as_encoded_bytes()
            .starts_with(prefix.as_os_str().as_encoded_bytes())
    })
}

fn ambient_path(root: &Path, name: &str) -> PathBuf {
    root.join(name)
}

fn run_regression(log: &mut TestLog) -> Result<()> {
    let ambient_root = tempfile::tempdir().context("create ambient suite namespace")?;
    let ambient_home = ambient_path(ambient_root.path(), "suite-ah-home");
    let ambient_socket_dir = ambient_path(ambient_root.path(), "suite-sockets");
    let ambient_runtime_dir = ambient_path(ambient_root.path(), "suite-runtime");
    fs::create_dir_all(&ambient_home)?;
    fs::create_dir_all(&ambient_socket_dir)?;
    fs::create_dir_all(&ambient_runtime_dir)?;

    // Holding the advertised ambient REST port makes inheritance decisive: a
    // child that fails to replace AH_REST_PORT cannot start even one daemon.
    let blocked_rest = TcpListener::bind(("127.0.0.1", 0))?;
    let blocked_rest_port = blocked_rest.local_addr()?.port();
    let ambient_pid = ambient_path(&ambient_home, "suite-server.pid");
    let ambient_control = ambient_path(&ambient_runtime_dir, "suite-daemon.sock");
    let ambient_db = ambient_path(&ambient_home, "suite-daemon.sqlite");
    let ambient_webui = ambient_path(&ambient_home, "suite-webui.pid");
    let ambient_log = ambient_path(&ambient_home, "suite-daemon.log");
    let ambient_recordings = ambient_path(&ambient_home, "suite-recordings");
    let ambient_safety = ambient_path(&ambient_home, "suite-safety-actions");
    let ambient_preferences = ambient_path(&ambient_home, "suite-preferences.json");
    let ambient_voice_artifacts = ambient_path(&ambient_home, "suite-voice-artifacts");
    let ambient_activation_store = ambient_path(ambient_root.path(), "suite-activation-store");
    let ambient_runtime_root = ambient_path(ambient_root.path(), "suite-runtime-root");
    let ambient_payload_root = ambient_path(ambient_root.path(), "suite-payload-root");
    let ambient_ah = ambient_path(ambient_root.path(), "suite-ah-must-not-run");
    let ambient_rest_server = ambient_path(ambient_root.path(), "suite-rest-server-must-not-run");
    let ambient_task_socket = ambient_path(&ambient_socket_dir, "suite-task-manager.sock");
    let ambient_notification = ambient_path(&ambient_socket_dir, "suite-notification.sock");
    let ambient_daemon_socket = ambient_path(&ambient_socket_dir, "suite-remote-daemon.sock");
    let ambient_recorder = ambient_path(&ambient_socket_dir, "suite-recorder.sock");
    let ambient_login_surfaces = ambient_path(ambient_root.path(), "suite-login-surfaces");
    let ambient_sandbox = ambient_path(ambient_root.path(), "suite-sandbox-chroot");
    let ambient_pipe = format!(
        r"\\.\pipe\agent-harbor-task-manager-suite-{}",
        Uuid::new_v4()
    );
    let _ambient = AmbientEnvironment::install(vec![
        ("AH_HOME", ambient_home.clone().into_os_string()),
        ("AH_DAEMON_PID_FILE", ambient_pid.clone().into_os_string()),
        (
            "AH_DAEMON_CONTROL_SOCK",
            ambient_control.clone().into_os_string(),
        ),
        ("AH_DAEMON_DB_PATH", ambient_db.clone().into_os_string()),
        ("AH_SOCKET_DIR", ambient_socket_dir.clone().into_os_string()),
        ("AH_TASK_MANAGER_PIPE", ambient_pipe.into()),
        (
            "AH_TASK_MANAGER_SOCKET",
            ambient_task_socket.clone().into_os_string(),
        ),
        ("AH_TASK_MANAGER_DIRECT_SOCKET", "1".into()),
        (
            "AH_NOTIFICATION_SOCKET",
            ambient_notification.clone().into_os_string(),
        ),
        (
            "AH_RECORDER_IPC_SOCKET",
            ambient_recorder.clone().into_os_string(),
        ),
        (
            "AH_RECORDER_SOCKET",
            ambient_recorder.clone().into_os_string(),
        ),
        (
            "AH_DAEMON_SOCKET",
            ambient_daemon_socket.clone().into_os_string(),
        ),
        ("AH_WEBUI_PID_FILE", ambient_webui.clone().into_os_string()),
        ("AH_LOG_FILE", ambient_log.clone().into_os_string()),
        (
            "AH_RECORDINGS_DIR",
            ambient_recordings.clone().into_os_string(),
        ),
        (
            "AH_SAFETY_ACTION_STORE_DIR",
            ambient_safety.clone().into_os_string(),
        ),
        (
            "AH_USER_PREFERENCES_PATH",
            ambient_preferences.clone().into_os_string(),
        ),
        (
            "AH_VOICE_REST_ARTIFACT_DIR",
            ambient_voice_artifacts.clone().into_os_string(),
        ),
        ("AH_BIN", ambient_ah.clone().into_os_string()),
        (
            "AH_LOOP_MODES_REST_SERVER_BIN",
            ambient_rest_server.clone().into_os_string(),
        ),
        ("AH_REST_HOST", "127.0.0.1".into()),
        ("AH_REST_PORT", blocked_rest_port.to_string().into()),
        ("AH_REMOTE_SERVER", "http://127.0.0.1:1".into()),
        ("AH_DAEMON_URL", "http://127.0.0.1:1".into()),
        ("AH_REST_BASE_URL", "http://127.0.0.1:1".into()),
        ("AH_REST_BEARER", "ambient-bearer-must-not-leak".into()),
        ("AH_REST_TOKEN", "ambient-token-must-not-leak".into()),
        ("AH_FLEET_URL", "https://127.0.0.1:1".into()),
        ("AH_SDK_BASE_URL", "http://127.0.0.1:1".into()),
        ("AH_SDK_TOKEN", "ambient-sdk-token-must-not-leak".into()),
        ("AH_SERVER_PORT", blocked_rest_port.to_string().into()),
        (
            "AH_ACTIVATION_STORE",
            ambient_activation_store.clone().into_os_string(),
        ),
        (
            "AH_RUNTIME_ROOT",
            ambient_runtime_root.clone().into_os_string(),
        ),
        (
            "AH_DAEMON_PAYLOAD_ROOT",
            ambient_payload_root.clone().into_os_string(),
        ),
        ("AH_RUNTIME_ROOT_CHANNEL", "ambient-channel".into()),
        ("AH_RUNTIME_VERSION", "ambient-runtime-version".into()),
        (
            "AH_RUNTIME_GC_ROOT",
            ambient_path(ambient_root.path(), "suite-gc-root").into_os_string(),
        ),
        ("AH_DAEMON_CLIENT_NO_AUTOSPAWN", "1".into()),
        ("AH_DAEMON_INPROC", "1".into()),
        ("AH_ACP_TEST_INPROC_DAEMON", "1".into()),
        (
            "AH_LOGIN_SURFACE_REGISTRY_DIR",
            ambient_login_surfaces.clone().into_os_string(),
        ),
        (
            "AH_SANDBOX_CHROOT_STAGING",
            ambient_sandbox.clone().into_os_string(),
        ),
    ]);
    log.append(format!(
        "ambient_root={} blocked_rest_port={blocked_rest_port}",
        ambient_root.path().display()
    ))?;

    let first = LoopModeTest::new("claude", "spec-new-quick.yaml")?;
    let second = LoopModeTest::new("claude", "spec-new-quick.yaml")?;
    let outcome = (|| -> Result<()> {
        let first_args = [
            "spec",
            "new",
            "--quick",
            "--only-agents",
            "--include",
            "claude",
            "--project-name",
            "namespace-alpha",
            "Build the alpha namespace task manager",
        ];
        let second_args = [
            "spec",
            "new",
            "--quick",
            "--only-agents",
            "--include",
            "claude",
            "--project-name",
            "namespace-beta",
            "Build the beta namespace task manager",
        ];

        let (first_output, second_output) = std::thread::scope(|scope| -> Result<_> {
            let first_run = scope.spawn(|| first.run_ah(&first_args));
            let second_run = scope.spawn(|| second.run_ah(&second_args));
            let first_output = first_run
                .join()
                .map_err(|_| anyhow::anyhow!("first production ah child panicked"))?;
            let second_output = second_run
                .join()
                .map_err(|_| anyhow::anyhow!("second production ah child panicked"))?;
            Ok((first_output, second_output))
        })?;
        log.append_child_output(
            "namespace-alpha ah",
            &first_output.0,
            &first_output.1,
            first_output.2,
        )?;
        log.append_child_output(
            "namespace-beta ah",
            &second_output.0,
            &second_output.1,
            second_output.2,
        )?;
        anyhow::ensure!(
            first_output.2,
            "namespace-alpha production ah command failed"
        );
        anyhow::ensure!(
            second_output.2,
            "namespace-beta production ah command failed"
        );

        let first_pid_file = first.daemon_pid_file()?;
        let second_pid_file = second.daemon_pid_file()?;
        log.append(format!(
        "first_paths pid={} control={} db={} sockets={} task_pipe={} webui={} log={} recordings={} safety={} preferences={} login={} sandbox={} voice_artifacts={} rest_binary={:?}\nsecond_paths pid={} control={} db={} sockets={} task_pipe={} webui={} log={} recordings={} safety={} preferences={} login={} sandbox={} voice_artifacts={} rest_binary={:?}\nfirst_pid_file={first_pid_file:#?}\nsecond_pid_file={second_pid_file:#?}",
        first.daemon_pid_file_path().display(),
        first.daemon_control_socket().display(),
        first.daemon_db_path().display(),
        first.socket_dir().display(),
        first.task_manager_pipe().display(),
        first.webui_pid_file().display(),
        first.daemon_log_file().display(),
        first.recordings_dir().display(),
        first.safety_action_store().display(),
        first.user_preferences_file().display(),
        first.login_surface_registry().display(),
        first.sandbox_chroot_staging().display(),
        first.voice_rest_artifact_dir().display(),
        first.private_rest_server_binary(),
        second.daemon_pid_file_path().display(),
        second.daemon_control_socket().display(),
        second.daemon_db_path().display(),
        second.socket_dir().display(),
        second.task_manager_pipe().display(),
        second.webui_pid_file().display(),
        second.daemon_log_file().display(),
        second.recordings_dir().display(),
        second.safety_action_store().display(),
        second.user_preferences_file().display(),
        second.login_surface_registry().display(),
        second.sandbox_chroot_staging().display(),
        second.voice_rest_artifact_dir().display(),
        second.private_rest_server_binary(),
    ))?;

        anyhow::ensure!(first.ah_home() != second.ah_home(), "AH_HOME was shared");
        anyhow::ensure!(
            first.daemon_pid_file_path() != second.daemon_pid_file_path(),
            "daemon PID path was shared"
        );
        anyhow::ensure!(
            first.daemon_control_socket() != second.daemon_control_socket(),
            "daemon control endpoint was shared"
        );
        anyhow::ensure!(
            first.daemon_db_path() != second.daemon_db_path(),
            "daemon database path was shared"
        );
        anyhow::ensure!(
            first.socket_dir() != second.socket_dir(),
            "socket directory was shared"
        );
        anyhow::ensure!(
            first.task_manager_pipe() != second.task_manager_pipe(),
            "task-manager pipe was shared"
        );
        anyhow::ensure!(
            first.webui_pid_file() != second.webui_pid_file(),
            "WebUI PID path was shared"
        );
        anyhow::ensure!(
            first.daemon_log_file() != second.daemon_log_file(),
            "daemon log path was shared"
        );
        anyhow::ensure!(
            first.recordings_dir() != second.recordings_dir(),
            "recordings root was shared"
        );
        anyhow::ensure!(
            first.safety_action_store() != second.safety_action_store(),
            "safety-action store was shared"
        );
        anyhow::ensure!(
            first.user_preferences_file() != second.user_preferences_file(),
            "preferences path was shared"
        );
        anyhow::ensure!(
            first.login_surface_registry() != second.login_surface_registry(),
            "login-surface registry was shared"
        );
        anyhow::ensure!(
            first.sandbox_chroot_staging() != second.sandbox_chroot_staging(),
            "sandbox staging path was shared"
        );
        anyhow::ensure!(
            first.voice_rest_artifact_dir() != second.voice_rest_artifact_dir(),
            "REST voice artifact path was shared"
        );
        anyhow::ensure!(
            first_pid_file.pid != second_pid_file.pid,
            "daemon PID was shared"
        );
        anyhow::ensure!(
            first_pid_file.control_sock == first.daemon_control_socket(),
            "first daemon advertised the wrong control endpoint"
        );
        anyhow::ensure!(
            second_pid_file.control_sock == second.daemon_control_socket(),
            "second daemon advertised the wrong control endpoint"
        );
        anyhow::ensure!(
            first_pid_file.acp_sock != second_pid_file.acp_sock,
            "ACP endpoint was shared"
        );
        anyhow::ensure!(
            first_pid_file.task_manager_sock != second_pid_file.task_manager_sock,
            "task-manager endpoint was shared"
        );
        let first_rest =
            first_pid_file.rest.as_ref().context("first daemon has no REST endpoint")?;
        let second_rest =
            second_pid_file.rest.as_ref().context("second daemon has no REST endpoint")?;
        anyhow::ensure!(
            first_rest.port != 0 && second_rest.port != 0,
            "REST port was not allocated"
        );
        anyhow::ensure!(first_rest != second_rest, "REST endpoint was shared");

        // Inspect the live production daemon rather than trusting the command
        // builder. This proves the detached process inherited every private
        // path and none of the ambient endpoint aliases that can bypass local
        // discovery.
        let first_environment = process_environment(first_pid_file.pid)?;
        let second_environment = process_environment(second_pid_file.pid)?;
        for (key, first_value, second_value) in [
            ("AH_HOME", first.ah_home(), second.ah_home()),
            (
                "AH_DAEMON_PID_FILE",
                first.daemon_pid_file_path(),
                second.daemon_pid_file_path(),
            ),
            (
                "AH_DAEMON_CONTROL_SOCK",
                first.daemon_control_socket(),
                second.daemon_control_socket(),
            ),
            (
                "AH_DAEMON_DB_PATH",
                first.daemon_db_path(),
                second.daemon_db_path(),
            ),
            ("AH_SOCKET_DIR", first.socket_dir(), second.socket_dir()),
            (
                "AH_TASK_MANAGER_PIPE",
                first.task_manager_pipe(),
                second.task_manager_pipe(),
            ),
            (
                "AH_WEBUI_PID_FILE",
                first.webui_pid_file(),
                second.webui_pid_file(),
            ),
            (
                "AH_LOG_FILE",
                first.daemon_log_file(),
                second.daemon_log_file(),
            ),
            (
                "AH_RECORDINGS_DIR",
                first.recordings_dir(),
                second.recordings_dir(),
            ),
            (
                "AH_SAFETY_ACTION_STORE_DIR",
                first.safety_action_store(),
                second.safety_action_store(),
            ),
            (
                "AH_USER_PREFERENCES_PATH",
                first.user_preferences_file(),
                second.user_preferences_file(),
            ),
            (
                "AH_LOGIN_SURFACE_REGISTRY_DIR",
                first.login_surface_registry(),
                second.login_surface_registry(),
            ),
            (
                "AH_SANDBOX_CHROOT_STAGING",
                first.sandbox_chroot_staging(),
                second.sandbox_chroot_staging(),
            ),
            (
                "AH_VOICE_REST_ARTIFACT_DIR",
                first.voice_rest_artifact_dir(),
                second.voice_rest_artifact_dir(),
            ),
        ] {
            anyhow::ensure!(
                first_environment.contains(&environment_assignment(key, first_value.as_os_str())),
                "first daemon did not inherit private {key}"
            );
            anyhow::ensure!(
                second_environment.contains(&environment_assignment(key, second_value.as_os_str())),
                "second daemon did not inherit private {key}"
            );
        }
        for (label, environment) in [
            ("first", &first_environment),
            ("second", &second_environment),
        ] {
            for (key, value) in [("AH_REST_HOST", "127.0.0.1"), ("AH_REST_PORT", "0")] {
                anyhow::ensure!(
                    environment.contains(&environment_assignment(key, OsStr::new(value))),
                    "{label} daemon did not inherit private {key}={value}"
                );
            }
            for key in REMOVED_ENDPOINT_ALIASES {
                anyhow::ensure!(
                    !environment_has_key(environment, key),
                    "{label} daemon retained ambient endpoint alias {key}"
                );
            }
        }
        for (label, harness, environment) in [
            ("first", &first, &first_environment),
            ("second", &second, &second_environment),
        ] {
            if let Some(rest_binary) = harness.private_rest_server_binary() {
                anyhow::ensure!(
                    rest_binary.is_file(),
                    "{label} private REST server binary is absent"
                );
                anyhow::ensure!(
                    environment.contains(&environment_assignment(
                        "AH_LOOP_MODES_REST_SERVER_BIN",
                        rest_binary.as_os_str(),
                    )),
                    "{label} daemon did not inherit the private REST server identity"
                );
            } else {
                anyhow::ensure!(
                    !environment_has_key(environment, "AH_LOOP_MODES_REST_SERVER_BIN"),
                    "{label} daemon retained an ambient REST server binary override"
                );
            }
        }
        log.append(format!(
            "verified_private_environment_keys={} removed_aliases={}",
            16,
            REMOVED_ENDPOINT_ALIASES.len()
        ))?;

        anyhow::ensure!(
            first.daemon_db_path().is_file(),
            "first private DB is absent"
        );
        anyhow::ensure!(
            second.daemon_db_path().is_file(),
            "second private DB is absent"
        );
        anyhow::ensure!(
            first.webui_pid_file().is_file(),
            "first private WebUI PID is absent"
        );
        anyhow::ensure!(
            second.webui_pid_file().is_file(),
            "second private WebUI PID is absent"
        );
        for ambient_artifact in [
            &ambient_pid,
            &ambient_control,
            &ambient_db,
            &ambient_webui,
            &ambient_log,
            &ambient_recordings,
            &ambient_safety,
            &ambient_preferences,
            &ambient_voice_artifacts,
            &ambient_activation_store,
            &ambient_runtime_root,
            &ambient_payload_root,
            &ambient_ah,
            &ambient_rest_server,
            &ambient_task_socket,
            &ambient_notification,
            &ambient_daemon_socket,
            &ambient_recorder,
            &ambient_login_surfaces,
            &ambient_sandbox,
        ] {
            anyhow::ensure!(
                !ambient_artifact.exists(),
                "child wrote ambient suite artifact {}",
                ambient_artifact.display()
            );
        }
        anyhow::ensure!(
            fs::read_dir(&ambient_socket_dir)?.next().is_none(),
            "child populated the ambient suite socket directory"
        );

        // `specs/<Project>/`, the layout `specs/CLI.md` and
        // `ah-lib/specs/Feature-Catalog.md` describe and which `--output-dir`
        // defaults to since M31; it used to default to a bare `specs/`. The
        // prefix is incidental to what this test pins — that each namespace
        // wrote its OWN project and only its own — so both halves stay: the
        // positive proves the suite landed, the negative proves it did not
        // land in the other namespace's workspace.
        anyhow::ensure!(first.exists("specs/namespace-alpha/Spec.md"));
        anyhow::ensure!(!first.exists("specs/namespace-beta/Spec.md"));
        anyhow::ensure!(second.exists("specs/namespace-beta/Spec.md"));
        anyhow::ensure!(!second.exists("specs/namespace-alpha/Spec.md"));
        let first_trace = first.prompt_trace();
        let second_trace = second.prompt_trace();
        log.append(format!(
            "=== first prompt trace ===\n{first_trace}\n=== second prompt trace ===\n{second_trace}"
        ))?;
        anyhow::ensure!(
            first_trace.contains("Build the alpha namespace task manager")
                && !first_trace.contains("Build the beta namespace task manager"),
            "first provider trace was empty or crossed namespaces"
        );
        anyhow::ensure!(
            second_trace.contains("Build the beta namespace task manager")
                && !second_trace.contains("Build the alpha namespace task manager"),
            "second provider trace was empty or crossed namespaces"
        );
        anyhow::ensure!(
            first.agent_runs_containing("Build the alpha namespace task manager") == 1,
            "first private provider did not receive exactly one opening turn"
        );
        anyhow::ensure!(
            second.agent_runs_containing("Build the beta namespace task manager") == 1,
            "second private provider did not receive exactly one opening turn"
        );

        let first_tasks = first.try_workflow_tasks()?;
        let second_tasks = second.try_workflow_tasks()?;
        log.append(format!(
            "first_tasks={first_tasks:#?}\nsecond_tasks={second_tasks:#?}"
        ))?;
        anyhow::ensure!(
            first_tasks.len() == 1,
            "first daemon did not expose exactly one task"
        );
        anyhow::ensure!(
            second_tasks.len() == 1,
            "second daemon did not expose exactly one task"
        );
        anyhow::ensure!(
            first_tasks[0].prompt.contains("namespace-alpha")
                && !first_tasks[0].prompt.contains("namespace-beta"),
            "first daemon exposed crossed task state"
        );
        anyhow::ensure!(
            second_tasks[0].prompt.contains("namespace-beta")
                && !second_tasks[0].prompt.contains("namespace-alpha"),
            "second daemon exposed crossed task state"
        );
        anyhow::ensure!(
            first_tasks[0].id != second_tasks[0].id,
            "task identity was shared"
        );

        let first_identity = capture_process(first_pid_file.pid)?;
        let second_identity = capture_process(second_pid_file.pid)?;
        anyhow::ensure!(process_identity_is_live(first_identity));
        anyhow::ensure!(process_identity_is_live(second_identity));

        let first_terminated = first.cleanup()?;
        log.append(format!("first_cleanup={first_terminated:?}"))?;
        anyhow::ensure!(
            first_terminated.contains(&first_identity.pid),
            "first cleanup did not capture its daemon identity"
        );
        anyhow::ensure!(!process_identity_is_live(first_identity));
        anyhow::ensure!(
            process_identity_is_live(second_identity),
            "first cleanup crossed into the second live namespace"
        );
        anyhow::ensure!(
            second.try_workflow_tasks()? == second_tasks,
            "second daemon state changed when the first namespace was cleaned"
        );

        let second_terminated = second.cleanup()?;
        log.append(format!("second_cleanup={second_terminated:?}"))?;
        anyhow::ensure!(
            second_terminated.contains(&second_identity.pid),
            "second cleanup did not capture its daemon identity"
        );
        std::thread::sleep(Duration::from_millis(350));
        anyhow::ensure!(!process_identity_is_live(first_identity));
        anyhow::ensure!(!process_identity_is_live(second_identity));
        anyhow::ensure!(
            first.cleanup()?.is_empty(),
            "first namespace did not remain quiescent"
        );
        anyhow::ensure!(
            second.cleanup()?.is_empty(),
            "second namespace did not remain quiescent"
        );

        log.append(format!(
            "cleanup_verified first={first_identity:?} second={second_identity:?}"
        ))?;
        Ok(())
    })();

    // Preserve both private daemon logs before propagating a lifecycle or
    // isolation assertion. The harnesses still own their temporary roots here.
    let first_log = log.append_file("first daemon log", first.daemon_log_file());
    let second_log = log.append_file("second daemon log", second.daemon_log_file());
    outcome?;
    first_log?;
    second_log?;
    drop(blocked_rest);
    Ok(())
}

#[test]
fn ambient_suite_endpoints_do_not_cross_concurrent_loop_daemon_namespaces() -> Result<()> {
    let mut log =
        TestLog::new("ambient-suite-endpoints-do-not-cross-concurrent-loop-daemon-namespaces")?;
    match run_regression(&mut log) {
        Ok(()) => Ok(()),
        Err(error) => {
            let _ = log.append(format!("failure={error:#}"));
            Err(anyhow::anyhow!(log.failure_hint()))
        }
    }
}
