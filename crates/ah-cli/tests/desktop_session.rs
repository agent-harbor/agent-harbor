// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]
// tests write compact diagnostics and logs
// Every test in this file is `#[cfg(target_os = "linux")]` (desktop sessions —
// sway / wayvnc / at-spi — are Linux-only), so gate the whole file to Linux;
// otherwise its shared imports and helpers are unused on macOS.
#![cfg(target_os = "linux")]

use ah_process_output::ReliableOutput;
#[cfg(target_os = "linux")]
use ah_process_output::ReliableWaitWithOutput;
#[path = "common/env_snapshot.rs"]
mod env_snapshot;

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ah_automation_sessions::{EntityKind, NewEntity, Registry, read_process_info};
use ah_domain_types::desktop_session::{
    DesktopSession, DesktopSessionState, ExecutionMode, RemoteView, RemoteViewState,
};
use serde_json::Value;
use tempfile::TempDir;

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

/// These are the native desktop-session tests (Agent Harbor's own sway
/// bootstrap, its `mock` backend, Appium endpoints): they select the native
/// substrate explicitly, because GuiAssert is the Linux default (GA5a) and
/// refuses the `mock` backend. The GuiAssert session tests are
/// `desktop_guiassert_routing.rs`.
const NATIVE: (&str, &str) = ("AH_DESKTOP_SUBSTRATE", "native");

struct TestEnv {
    _tmp: TempDir,
    runtime_dir: PathBuf,
    ah_home: PathBuf,
    ah_bin: PathBuf,
    log_path: PathBuf,
}

impl TestEnv {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let runtime_dir = tmp.path().join("runtime");
        let ah_home = tmp.path().join("ah-home");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        fs::create_dir_all(&ah_home).expect("AH_HOME dir");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("desktop-session");
        fs::create_dir_all(&log_dir).expect("log dir");
        let ordinal = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let log_path = log_dir.join(format!(
            "{}-{}-{}.log",
            test_name,
            std::process::id(),
            ordinal
        ));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");

        Self {
            _tmp: tmp,
            runtime_dir,
            ah_home,
            ah_bin: assert_cmd::cargo::cargo_bin("ah"),
            log_path,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DESKTOP_SESSION_BACKEND", "mock")
            .env(NATIVE.0, NATIVE.1)
            .env_remove("AH_DESKTOP_SESSION");
        cmd
    }

    fn real_desktop_command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env_remove("AH_DESKTOP_SESSION_BACKEND")
            .env(NATIVE.0, NATIVE.1)
            .env_remove("AH_DESKTOP_SESSION");
        cmd
    }

    fn output(&self, label: &str, args: &[&str]) -> Output {
        let output = self
            .command()
            .args(args)
            .reliable_output()
            .unwrap_or_else(|err| panic!("spawn ah {}: {err}", args.join(" ")));
        self.log_output(label, args, &output);
        output
    }

    fn log_output(&self, label: &str, args: &[&str], output: &Output) {
        let mut file = OpenOptions::new().append(true).open(&self.log_path).expect("open log");
        writeln!(file, "\n== {label}: ah {} ==", args.join(" ")).unwrap();
        writeln!(file, "status={}", output.status).unwrap();
        writeln!(file, "-- stdout --").unwrap();
        file.write_all(&output.stdout).unwrap();
        writeln!(file, "\n-- stderr --").unwrap();
        file.write_all(&output.stderr).unwrap();
        writeln!(file).unwrap();
    }

    fn log_child_line(&self, label: &str, line: &str) {
        let mut file = OpenOptions::new().append(true).open(&self.log_path).expect("open log");
        writeln!(file, "\n== {label} ==").unwrap();
        writeln!(file, "{line}").unwrap();
    }

    fn assert_success(&self, label: &str, output: &Output) {
        if !output.status.success() {
            panic!(
                "{label} failed; log={} size={} bytes\nstdout:\n{}\nstderr:\n{}",
                self.log_path.display(),
                fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }

    fn failure_context(&self) -> String {
        format!(
            "log={} size={} bytes",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|metadata| metadata.len()).unwrap_or(0)
        )
    }

    fn registration_path(&self, session_id: &str) -> PathBuf {
        self.runtime_dir.join("desktop-entities").join(format!("{session_id}.json"))
    }

    fn registration_json(&self, session_id: &str) -> Value {
        let path = self.registration_path(session_id);
        serde_json::from_slice(
            &fs::read(&path)
                .unwrap_or_else(|err| panic!("read registration {} failed: {err}", path.display())),
        )
        .unwrap_or_else(|err| panic!("parse registration {} failed: {err}", path.display()))
    }

    fn make_shell_command(&self, script: &Path) -> Command {
        let mut cmd = Command::new("/bin/sh");
        cmd.arg(script)
            .env("AH_BIN", &self.ah_bin)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_DESKTOP_SESSION_BACKEND", "mock")
            .env(NATIVE.0, NATIVE.1)
            .env_remove("AH_DESKTOP_SESSION")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    }

    #[cfg(target_os = "linux")]
    fn register_mock_desktop_session(&self, label: &str) -> (String, Child) {
        let session_host = Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn fake desktop session host");
        let session_host_pid = session_host.id();
        let session_host_info = wait_for_process_info(session_host_pid)
            .expect("fake desktop session host should be visible");
        let owner_process = read_process_info(std::process::id())
            .expect("read current process")
            .expect("current process alive");

        let ordinal = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let session_id = format!("d-{label}-{}-{ordinal}", std::process::id());
        with_automation_sessions_dir(&self.runtime_dir, || {
            let registry = Registry::open(EntityKind::Desktop).expect("desktop registry");
            registry
                .register(NewEntity {
                    id: session_id.clone(),
                    name: None,
                    profile: "local".to_string(),
                    pid: session_host_info.pid,
                    pid_start_time: session_host_info.start_time,
                    owner_pid: owner_process.pid,
                    owner_pid_start_time: owner_process.start_time,
                    rpc_endpoint: Some("mock:http://127.0.0.1:4723".to_string()),
                    idle_timeout: Duration::from_secs(1800),
                })
                .expect("register mock desktop session");
        });

        (session_id, session_host)
    }

    #[cfg(target_os = "linux")]
    fn register_real_desktop_session(&self, label: &str, endpoint: &str) -> (String, Child) {
        let session_host = Command::new("sleep")
            .arg("60")
            .spawn()
            .expect("spawn fake real desktop session host");
        let session_host_pid = session_host.id();
        let session_host_info = wait_for_process_info(session_host_pid)
            .expect("fake real desktop session host should be visible");
        let owner_process = read_process_info(std::process::id())
            .expect("read current process")
            .expect("current process alive");

        let ordinal = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let session_id = format!("d-{label}-{}-{ordinal}", std::process::id());
        with_automation_sessions_dir(&self.runtime_dir, || {
            let registry = Registry::open(EntityKind::Desktop).expect("desktop registry");
            registry
                .register(NewEntity {
                    id: session_id.clone(),
                    name: None,
                    profile: "local".to_string(),
                    pid: session_host_info.pid,
                    pid_start_time: session_host_info.start_time,
                    owner_pid: owner_process.pid,
                    owner_pid_start_time: owner_process.start_time,
                    rpc_endpoint: Some(format!("appium:{endpoint}")),
                    idle_timeout: Duration::from_secs(1800),
                })
                .expect("register real desktop session");
        });

        (session_id, session_host)
    }

    /// Bind — and return — a listener on the Wayland socket a session's
    /// `displayHandle` names, so the session has a display that is actually
    /// there.
    ///
    /// Needed because `session::load_metadata` suppresses a handle whose
    /// display is provably gone: without this, a test that plants an absolute
    /// Wayland path and never creates it is planting a session whose compositor
    /// has died, and the managed pointer path refuses it — correctly. The
    /// returned listener must be held for as long as the `ah` child runs.
    fn live_wayland_socket(&self, path: &Path) -> UnixListener {
        UnixListener::bind(path).expect("bind the session's Wayland socket")
    }

    fn write_desktop_metadata(
        &self,
        session_id: &str,
        endpoint: &str,
        display_handle: &str,
        accessibility_handle: &str,
    ) -> PathBuf {
        let metadata_dir = self._tmp.path().join(format!("metadata-{session_id}"));
        fs::create_dir_all(&metadata_dir).expect("metadata dir");
        let metadata = DesktopSession {
            session_id: session_id.to_string(),
            host_id: "test-host".to_string(),
            execution_mode: ExecutionMode::IsolatedExecutorSession,
            owner_account: "agent".to_string(),
            display_handle: display_handle.to_string(),
            accessibility_handle: accessibility_handle.to_string(),
            appium_endpoint: endpoint.to_string(),
            remote_view: RemoteView {
                provider: "rustdesk".to_string(),
                state: RemoteViewState::Stopped,
            },
            artifacts_dir: self._tmp.path().display().to_string(),
            state: DesktopSessionState::Ready,
            platform_account: None,
            platform_bindings: Vec::new(),
            fingerprint: None,
        };
        fs::write(
            metadata_dir.join(format!("{session_id}.json")),
            serde_json::to_vec_pretty(&metadata).expect("metadata json"),
        )
        .expect("write metadata");
        metadata_dir
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = self.command().args(["desktop", "session", "kill", "--all"]).reliable_output();
    }
}

/// SEC-498: a verb that finds no desktop session must not start one implicitly
/// when it would drive the operator's own login session (`local` backend,
/// the only backend on macOS). At the base `ah desktop tree` spawned a
/// lifecycle host for one — on macOS an unauthenticated Appium in the real
/// login session — with no request from the operator. Control: an
/// on-demand `mock` session is still created implicitly.
#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_verb_does_not_implicitly_start_a_login_session_desktop() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_verb_does_not_implicitly_start_a_login_session_desktop");
    let tmpdir = env._tmp.path().join("tmpdir");
    fs::create_dir_all(&tmpdir).expect("TMPDIR");
    let lifecycle_logs = tmpdir.join("ah-desktop-lifecycle-logs");

    let mut local = env.command();
    local
        .env("AH_DESKTOP_SESSION_BACKEND", "local")
        .env("TMPDIR", &tmpdir)
        // Whatever happens, never reach the desktop of whoever runs the suite.
        .env_remove("WAYLAND_DISPLAY")
        .env_remove("DISPLAY")
        .args(["desktop", "tree", "--json"]);
    let refused = local.reliable_output().expect("run ah desktop tree");
    env.log_output("tree-local", &["desktop", "tree", "--json"], &refused);
    let stderr = String::from_utf8_lossy(&refused.stderr);

    assert!(
        !refused.status.success(),
        "the verb must fail without a session"
    );
    assert!(
        stderr.contains("ah desktop session new"),
        "the refusal must name the explicit command; stderr: {stderr}"
    );
    assert!(
        !lifecycle_logs.exists(),
        "a lifecycle host was spawned for an implicit login-session desktop; {}",
        env.failure_context()
    );
    let registry = env.runtime_dir.join("desktop-entities");
    let registered = fs::read_dir(&registry).map(|d| d.count()).unwrap_or(0);
    assert_eq!(
        registered, 0,
        "a login-session desktop was registered implicitly"
    );

    // Control: the mock backend still creates its session on demand.
    let mut mock = env.command();
    mock.env("TMPDIR", &tmpdir).args(["desktop", "tree", "--json"]);
    let created = mock.reliable_output().expect("run ah desktop tree (mock)");
    env.log_output("tree-mock", &["desktop", "tree", "--json"], &created);
    env.assert_success("mock tree", &created);
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_session_attach_handoff() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_session_attach_handoff");

    let first = env.output(
        "new-first",
        &["desktop", "session", "new", "--idle-timeout", "0"],
    );
    env.assert_success("new first", &first);
    let first_id = String::from_utf8(first.stdout).unwrap().trim().to_string();

    let second = env.output(
        "new-second",
        &["desktop", "session", "new", "--idle-timeout", "0"],
    );
    env.assert_success("new second", &second);
    let second_id = String::from_utf8(second.stdout).unwrap().trim().to_string();

    let shell_script = env._tmp.path().join("attach-shell.sh");
    let tree_json = env._tmp.path().join("attach-tree.json");
    fs::write(
        &shell_script,
        format!(
            "#!/bin/sh\nset -eu\n\"$AH_BIN\" desktop session attach \"$TARGET_SESSION\"\n\"$AH_BIN\" desktop tree --json > '{}'\n",
            tree_json.display()
        ),
    )
    .expect("shell script");

    let mut cmd = env.make_shell_command(&shell_script);
    cmd.env("TARGET_SESSION", &first_id);
    let output = cmd.reliable_output().expect("run attach shell");
    env.log_output("attach-shell", &["/bin/sh", "attach-shell.sh"], &output);
    env.assert_success("attach shell", &output);

    let tree: Value =
        serde_json::from_str(&fs::read_to_string(&tree_json).expect("tree json")).unwrap();
    assert_eq!(
        tree["name"],
        format!("Mock Desktop Session {first_id}"),
        "tree should resolve the session attached by shell B"
    );

    let kill_first = env.output("kill-first", &["desktop", "session", "kill", &first_id]);
    env.assert_success("kill first", &kill_first);
    let kill_second = env.output("kill-second", &["desktop", "session", "kill", &second_id]);
    env.assert_success("kill second", &kill_second);
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_session_idle_reaped_at_default() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_session_idle_reaped_at_default");

    let mut cmd = env.command();
    cmd.env("AH_DESKTOP_TEST_DEFAULT_IDLE_TIMEOUT_SECS", "1");
    let output = cmd.args(["desktop", "session", "new"]).reliable_output().expect("session new");
    env.log_output("new-default-short", &["desktop", "session", "new"], &output);
    env.assert_success("new default short", &output);
    let session_id = String::from_utf8(output.stdout).unwrap().trim().to_string();
    let registration = env.registration_path(&session_id);
    assert!(registration.exists(), "registration should exist after new");
    assert_eq!(
        env.registration_json(&session_id)["idle_timeout_seconds"],
        1,
        "test hook should shorten the default timeout without passing --idle-timeout"
    );

    assert!(
        wait_until(Duration::from_secs(5), || !registration.exists()),
        "registration should be removed by the idle reaper; log={} path={}",
        env.log_path.display(),
        registration.display()
    );

    let tree = env.output(
        "tree-reaped-explicit",
        &["desktop", "tree", "--session", &session_id, "--json"],
    );
    assert_eq!(
        tree.status.code(),
        Some(69),
        "explicit --session to a reaped session should exit EX_UNAVAILABLE; log={}",
        env.log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_session_agent_owned_not_reaped() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_session_agent_owned_not_reaped");

    let mut child = env.command();
    child
        .args([
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "acp",
            "--non-interactive",
            "--prompt",
            "probe desktop session",
            "--with-desktop",
        ])
        .env("AH_AGENT_START_WITH_DESKTOP_PROBE", "1")
        .env("AH_AGENT_START_WITH_DESKTOP_PROBE_HOLD_MS", "2000")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = child.spawn().expect("spawn agent start probe");
    let session_id = read_first_stdout_line(&mut child, &env);
    env.log_child_line("agent-probe-session", &session_id);
    let registration = env.registration_json(&session_id);
    assert_eq!(
        registration["idle_timeout_seconds"], 0,
        "agent-owned desktop sessions must disable idle reaping"
    );

    let output = child.reliable_wait_with_output().expect("wait agent start probe");
    env.log_output(
        "agent-start-probe",
        &[
            "agent",
            "start",
            "--no-sandbox",
            "--agent",
            "acp",
            "--with-desktop",
        ],
        &output,
    );
    env.assert_success("agent start probe", &output);
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_session_ancestor_walk_resolves() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_session_ancestor_walk_resolves");

    let other = env.output(
        "new-other",
        &["desktop", "session", "new", "--idle-timeout", "0"],
    );
    env.assert_success("new other", &other);
    let other_id = String::from_utf8(other.stdout).unwrap().trim().to_string();

    let shell_script = env._tmp.path().join("ancestor-shell.sh");
    let session_file = env._tmp.path().join("ancestor-session.txt");
    let tree_json = env._tmp.path().join("ancestor-tree.json");
    let screenshot_json = env._tmp.path().join("ancestor-screenshot.json");
    let screenshot_png = env._tmp.path().join("ancestor.png");
    fs::write(
        &shell_script,
        format!(
            "#!/bin/sh\nset -eu\nsid=$(\"$AH_BIN\" desktop session new --idle-timeout 0)\nprintf '%s\\n' \"$sid\" > '{}'\n\"$AH_BIN\" desktop tree --json > '{}'\n\"$AH_BIN\" desktop screenshot --json --output '{}' > '{}'\n",
            session_file.display(),
            tree_json.display(),
            screenshot_png.display(),
            screenshot_json.display(),
        ),
    )
    .expect("shell script");

    let output = env
        .make_shell_command(&shell_script)
        .reliable_output()
        .expect("run ancestor shell");
    env.log_output("ancestor-shell", &["/bin/sh", "ancestor-shell.sh"], &output);
    env.assert_success("ancestor shell", &output);

    let session_id = fs::read_to_string(&session_file).expect("session file").trim().to_string();
    let tree: Value =
        serde_json::from_str(&fs::read_to_string(&tree_json).expect("tree json")).unwrap();
    assert_eq!(
        tree["name"],
        format!("Mock Desktop Session {session_id}"),
        "tree should resolve via ancestor walk, not unique fallback"
    );
    let screenshot: Value =
        serde_json::from_str(&fs::read_to_string(&screenshot_json).expect("screenshot json"))
            .unwrap();
    assert_eq!(
        screenshot["sessionId"], session_id,
        "screenshot should resolve the same ancestor-owned session"
    );

    let kill_session = env.output("kill-session", &["desktop", "session", "kill", &session_id]);
    env.assert_success("kill session", &kill_session);
    let kill_other = env.output("kill-other", &["desktop", "session", "kill", &other_id]);
    env.assert_success("kill other", &kill_other);
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_lifecycle_host_detaches_from_invoking_shell_process_group() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_lifecycle_host_detaches_from_invoking_shell_process_group");

    let shell_script = env._tmp.path().join("detached-shell.sh");
    let shell_pgrp_file = env._tmp.path().join("shell-pgrp.txt");
    let session_file = env._tmp.path().join("session.txt");
    fs::write(
        &shell_script,
        format!(
            "#!/bin/sh\nset -eu\nawk '{{print $5}}' /proc/$$/stat > '{}'\n\"$AH_BIN\" desktop session new --idle-timeout 0 > '{}'\n",
            shell_pgrp_file.display(),
            session_file.display(),
        ),
    )
    .expect("shell script");

    let output = env
        .make_shell_command(&shell_script)
        .reliable_output()
        .expect("run detached shell");
    env.log_output("detached-shell", &["/bin/sh", "detached-shell.sh"], &output);
    env.assert_success("detached shell", &output);

    let session_id = fs::read_to_string(&session_file).expect("session file").trim().to_string();
    let shell_pgrp: u32 = fs::read_to_string(&shell_pgrp_file)
        .expect("shell pgrp")
        .trim()
        .parse()
        .expect("parse shell pgrp");
    let registration = env.registration_json(&session_id);
    let host_pid = registration["pid"].as_u64().expect("host pid") as u32;
    let host_pgrp = read_process_group(host_pid);

    assert_ne!(
        host_pgrp,
        shell_pgrp,
        "desktop lifecycle host must not inherit the invoking shell process group; log={}",
        env.log_path.display()
    );
    assert_eq!(
        host_pgrp, host_pid,
        "process_group(0) should make the desktop lifecycle host the leader of its own group"
    );

    let kill = env.output(
        "kill-detached",
        &["desktop", "session", "kill", &session_id],
    );
    env.assert_success("kill detached", &kill);
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_lifecycle_host_reuses_existing_atspi_bus_for_webdriver() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_lifecycle_host_reuses_existing_atspi_bus_for_webdriver");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let webdriver_env_log = env._tmp.path().join("webdriver-env.log");
    let host_runtime_sentinel = env.runtime_dir.join("host-runtime-sentinel");
    fs::write(&host_runtime_sentinel, "host-owned").expect("host runtime sentinel");
    let mut host_bus_process = Command::new("sleep").arg("30").spawn().expect("host bus stand-in");
    let host_bus_pid = host_bus_process.id();
    write_executable(
        &fake_bin.join("selenium-webdriver-at-spi-run"),
        "#!/bin/sh\nset -eu\nprintf 'custom_bus=%s\\ndbus=%s\\nwayland=%s\\n' \"${CUSTOM_BUS-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${WAYLAND_DISPLAY-unset}\" > \"$FAKE_WEBDRIVER_ENV_LOG\"\npython3 - <<'PY'\nimport os, socket, time\nsock = socket.socket()\nsock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\nsock.bind(('127.0.0.1', int(os.environ['FLASK_PORT'])))\nsock.listen(1)\ntime.sleep(30)\nPY\n",
    );

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args(["desktop", "session", "new", "--json", "--idle-timeout", "5"])
        .env("PATH", &path)
        .env("FAKE_WEBDRIVER_ENV_LOG", &webdriver_env_log)
        .env("AH_DESKTOP_REUSE_HOST_DISPLAY", "1")
        .env("AH_DESKTOP_REUSE_HOST_DBUS", "1")
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/tmp/ah-test-existing-bus",
        )
        .reliable_output()
        .expect("run desktop session new");
    env.log_output(
        "desktop-session-existing-atspi-bus",
        &["desktop", "session", "new", "--json", "--idle-timeout", "5"],
        &output,
    );
    env.assert_success("desktop lifecycle existing AT-SPI bus", &output);

    let session: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "session output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    let session_id = session["id"].as_str().expect("session id");
    let webdriver_env = fs::read_to_string(&webdriver_env_log).expect("webdriver env log");
    assert!(
        webdriver_env.contains("custom_bus=1"),
        "lifecycle host must prevent selenium-webdriver-at-spi-run from creating a second DBus session; log={webdriver_env}"
    );
    assert!(
        webdriver_env.contains("dbus=unix:path=/tmp/ah-test-existing-bus"),
        "webdriver should inherit the selected session bus; log={webdriver_env}"
    );
    assert!(
        webdriver_env.contains("wayland=wayland-test"),
        "webdriver should inherit the selected Wayland display; log={webdriver_env}"
    );

    let kill_started = Instant::now();
    let kill = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", session_id])
        .reliable_output()
        .expect("kill reused-host desktop session");
    env.log_output(
        "kill-desktop-session-existing-atspi-bus",
        &["desktop", "session", "kill", session_id],
        &kill,
    );
    env.assert_success("kill reused-host desktop session", &kill);
    assert!(
        kill_started.elapsed() < Duration::from_secs(2),
        "graceful termination must not wait on a zombie owned by another parent; elapsed={:?} {}",
        kill_started.elapsed(),
        env.failure_context()
    );
    assert!(
        host_runtime_sentinel.exists(),
        "explicitly reused host runtime must not be removed; {}",
        env.failure_context()
    );
    assert!(
        read_process_info(host_bus_pid).ok().flatten().is_some(),
        "explicitly reused host D-Bus stand-in must not be terminated; {}",
        env.failure_context()
    );
    let _ = host_bus_process.kill();
    let _ = host_bus_process.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_sessions_isolate_runtime_and_reap_owned_processes() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_sessions_isolate_runtime_and_reap_owned_processes");
    let fake_bin = env._tmp.path().join("fake-managed-stack");
    let metadata_dir = env._tmp.path().join("metadata");
    let process_log = env._tmp.path().join("managed-processes.jsonl");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    fs::create_dir_all(&metadata_dir).expect("metadata dir");
    install_fake_managed_desktop_stack(&fake_bin);
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let create = |name: &str| {
        let output = env
            .real_desktop_command()
            .args([
                "desktop",
                "session",
                "new",
                "--json",
                "--name",
                name,
                "--idle-timeout",
                "0",
            ])
            .env("PATH", &path)
            .env("XDG_RUNTIME_DIR", &env.runtime_dir)
            .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
            .env("FAKE_MANAGED_PROCESS_LOG", &process_log)
            .env_remove("AH_DESKTOP_REUSE_HOST_DISPLAY")
            .env_remove("AH_DESKTOP_REUSE_HOST_DBUS")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AT_SPI_BUS_ADDRESS")
            .reliable_output()
            .expect("create managed desktop session");
        env.log_output(
            &format!("create-{name}"),
            &["desktop", "session", "new", "--json", "--name", name],
            &output,
        );
        env.assert_success(&format!("create {name}"), &output);
        let report: Value = serde_json::from_slice(&output.stdout).expect("session JSON");
        report["id"].as_str().expect("session id").to_string()
    };

    let first_id = create("isolated-runtime-first");
    let second_id = create("isolated-runtime-second");
    let read_metadata = |session_id: &str| -> DesktopSession {
        serde_json::from_slice(
            &fs::read(metadata_dir.join(format!("{session_id}.json")))
                .expect("read managed session metadata"),
        )
        .expect("parse managed session metadata")
    };
    let first_metadata = read_metadata(&first_id);
    let second_metadata = read_metadata(&second_id);
    let first_display = PathBuf::from(&first_metadata.display_handle);
    let second_display = PathBuf::from(&second_metadata.display_handle);
    let first_runtime = first_display.parent().expect("first runtime").to_path_buf();
    let second_runtime = second_display.parent().expect("second runtime").to_path_buf();
    let first_dbus = first_runtime.join("dbus-session-bus");
    let second_dbus = second_runtime.join("dbus-session-bus");
    let first_atspi = first_runtime.join("at-spi/bus");
    let second_atspi = second_runtime.join("at-spi/bus");
    let first_ipc = find_runtime_socket(&first_runtime, "-ipc").expect("first Sway IPC");
    let second_ipc = find_runtime_socket(&second_runtime, "-ipc").expect("second Sway IPC");

    assert_ne!(
        first_runtime, second_runtime,
        "simultaneous sessions need unique runtimes"
    );
    assert_eq!(
        first_runtime.metadata().expect("first runtime metadata").permissions().mode() & 0o777,
        0o700
    );
    assert_eq!(
        second_runtime.metadata().expect("second runtime metadata").permissions().mode() & 0o777,
        0o700
    );
    for socket in [
        &first_display,
        &second_display,
        &first_dbus,
        &second_dbus,
        &first_atspi,
        &second_atspi,
        &first_ipc,
        &second_ipc,
    ] {
        assert!(
            socket.exists(),
            "managed socket must exist at {}; {}",
            socket.display(),
            env.failure_context()
        );
    }
    assert_ne!(first_display, second_display);
    assert_ne!(first_dbus, second_dbus);
    assert_ne!(first_atspi, second_atspi);

    let observations = fs::read_to_string(&process_log).expect("managed process log");
    env.log_child_line("managed stack environments", &observations);
    let records: Vec<Value> = observations
        .lines()
        .map(|line| serde_json::from_str(line).expect("managed process record"))
        .collect();
    for runtime in [&first_runtime, &second_runtime] {
        let runtime = runtime.display().to_string();
        for kind in ["dbus", "sway", "webdriver"] {
            assert!(
                records
                    .iter()
                    .any(|record| { record["kind"] == kind && record["runtime"] == runtime }),
                "{kind} must receive private XDG_RUNTIME_DIR {runtime}; records={records:#?} {}",
                env.failure_context()
            );
        }
    }
    let first_pids: Vec<u32> = records
        .iter()
        .filter(|record| record["runtime"] == first_runtime.display().to_string())
        .map(|record| record["pid"].as_u64().expect("managed pid") as u32)
        .collect();
    let second_pids: Vec<u32> = records
        .iter()
        .filter(|record| record["runtime"] == second_runtime.display().to_string())
        .map(|record| record["pid"].as_u64().expect("managed pid") as u32)
        .collect();

    let kill_first = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &first_id])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .reliable_output()
        .expect("kill first managed session");
    env.log_output(
        "kill-first-managed",
        &["desktop", "session", "kill", &first_id],
        &kill_first,
    );
    env.assert_success("kill first managed session", &kill_first);
    assert!(
        wait_until(Duration::from_secs(5), || {
            !first_runtime.exists()
                && first_pids.iter().all(|pid| read_process_info(*pid).ok().flatten().is_none())
        }),
        "first runtime and owned processes must be removed; pids={first_pids:?} {}",
        env.failure_context()
    );
    assert!(
        second_runtime.exists(),
        "terminating one session must preserve the other runtime"
    );
    assert!(
        second_pids.iter().all(|pid| read_process_info(*pid).ok().flatten().is_some()),
        "second session processes must remain healthy; pids={second_pids:?} {}",
        env.failure_context()
    );
    assert!(env.registration_path(&second_id).exists());

    let kill_second = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &second_id])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .reliable_output()
        .expect("kill second managed session");
    env.log_output(
        "kill-second-managed",
        &["desktop", "session", "kill", &second_id],
        &kill_second,
    );
    env.assert_success("kill second managed session", &kill_second);
    assert!(
        wait_until(Duration::from_secs(5), || {
            !second_runtime.exists()
                && second_pids.iter().all(|pid| read_process_info(*pid).ok().flatten().is_none())
        }),
        "second runtime and owned processes must be removed; pids={second_pids:?} {}",
        env.failure_context()
    );
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_lifecycle_registration_timeout_terminates_process_group() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_lifecycle_registration_timeout_terminates_process_group");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let webdriver_pid_file = env._tmp.path().join("webdriver.pid");
    let detached_pid_file = env._tmp.path().join("webdriver-detached.pid");
    write_executable(
        &fake_bin.join("selenium-webdriver-at-spi-run"),
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$$\" > \"$FAKE_WEBDRIVER_PID_FILE\"\nsetsid sleep 30 &\nprintf '%s\\n' \"$!\" > \"$FAKE_WEBDRIVER_DETACHED_PID_FILE\"\ntrap 'exit 0' TERM INT\nwhile :; do sleep 1; done\n",
    );

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args(["desktop", "session", "new", "--json", "--idle-timeout", "5"])
        .env("PATH", &path)
        .env("FAKE_WEBDRIVER_PID_FILE", &webdriver_pid_file)
        .env("FAKE_WEBDRIVER_DETACHED_PID_FILE", &detached_pid_file)
        .env("AH_DESKTOP_SESSION_REGISTRATION_TIMEOUT_SECS", "1")
        .env("AH_DESKTOP_REUSE_HOST_DISPLAY", "1")
        .env("AH_DESKTOP_REUSE_HOST_DBUS", "1")
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/tmp/ah-test-existing-bus",
        )
        .reliable_output()
        .expect("run desktop session new");
    env.log_output(
        "desktop-session-registration-timeout",
        &["desktop", "session", "new", "--json", "--idle-timeout", "5"],
        &output,
    );

    assert!(
        !output.status.success(),
        "desktop session creation should fail when WebDriver never opens its endpoint; log={}",
        env.log_path.display()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("timed out waiting for desktop session registration"),
        "timeout should explain the failed lifecycle registration; log={} stderr={stderr}",
        env.log_path.display()
    );
    assert!(
        wait_until(Duration::from_secs(2), || {
            webdriver_pid_file.exists() && detached_pid_file.exists()
        }),
        "fake WebDriver and its detached child should have launched before timeout; log={}",
        env.log_path.display()
    );
    let webdriver_pid: u32 = fs::read_to_string(&webdriver_pid_file)
        .expect("read fake WebDriver pid")
        .trim()
        .parse()
        .expect("parse fake WebDriver pid");
    let detached_pid: u32 = fs::read_to_string(&detached_pid_file)
        .expect("read detached WebDriver child pid")
        .trim()
        .parse()
        .expect("parse detached WebDriver child pid");
    env.log_child_line(
        "registration-timeout managed pids",
        &format!("webdriver={webdriver_pid} detached={detached_pid}"),
    );
    assert!(
        wait_until(Duration::from_secs(5), || {
            [webdriver_pid, detached_pid]
                .iter()
                .all(|pid| read_process_info(*pid).ok().flatten().is_none())
        }),
        "registration timeout must terminate the lifecycle process tree, including fake WebDriver pid {webdriver_pid} and detached pid {detached_pid}; log={}",
        env.log_path.display()
    );
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_json_timeout_exits_nonzero() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_json_timeout_exits_nonzero");
    let (session_id, mut session_host) = env.register_mock_desktop_session("launch-timeout");

    let output = env.output(
        "launch-timeout-json",
        &[
            "desktop",
            "launch",
            "--json",
            "--session",
            &session_id,
            "--timeout",
            "0",
            "true",
        ],
    );
    assert!(
        !output.status.success(),
        "JSON launch timeout must exit nonzero; log={}",
        env.log_path.display()
    );

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "launch timeout output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["command"], "desktop_launch");
    assert_eq!(report["success"], false);
    assert_eq!(report["error"]["code"], "LAUNCH_TIMEOUT");

    let _ = session_host.kill();
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_find_scopes_friendly_running_app_without_launching_it() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_find_scopes_friendly_running_app_without_launching_it");
    let (endpoint, server) = spawn_running_app_webdriver_server();
    let (session_id, mut session_host) =
        env.register_real_desktop_session("find-running-app", &endpoint);

    let output = env.output(
        "find-friendly-running-app",
        &[
            "desktop",
            "find",
            "--session",
            &session_id,
            "--app",
            "Chromium",
            "--name",
            "sole implementation agent",
            "--json",
        ],
    );
    env.assert_success("desktop find scoped to running Chromium", &output);

    let matches: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "find output should be JSON ({error}); {}\nstdout:\n{}",
            env.failure_context(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    let matches = matches.as_array().expect("find result array");
    assert_eq!(
        matches.len(),
        1,
        "the friendly app name must scope the result to Chromium; {}",
        env.failure_context()
    );
    assert_eq!(matches[0]["name"], "sole implementation agent");

    let requests = server.join().expect("join fake WebDriver").expect("server ok");
    for (index, request) in requests.iter().enumerate() {
        env.log_child_line(
            &format!("webdriver request {index}"),
            &format!("{request:?}"),
        );
    }
    assert_eq!(requests.len(), 9, "unexpected requests: {requests:#?}");
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", "/status")
    );

    let root_create: Value =
        serde_json::from_str(&requests[1].body).expect("root create-session body JSON");
    assert_eq!(
        root_create
            .pointer("/capabilities/alwaysMatch/appium:app")
            .and_then(Value::as_str),
        Some("Root"),
        "a friendly accessibility name must first be resolved against the running desktop"
    );
    assert_eq!(requests[2].path, "/session/root-1/source");
    assert_eq!(requests[3].path, "/session/root-1/element");
    let find_app: Value =
        serde_json::from_str(&requests[3].body).expect("find-application body JSON");
    assert_eq!(
        find_app,
        serde_json::json!({"using": "xpath", "value": "/desktop_frame/application[2]"}),
        "the resolver must select the Chromium accessibility application, not the first app"
    );
    assert_eq!(requests[4].path, "/session/root-1/element/running-app/rect");
    assert_eq!(
        (requests[5].method.as_str(), requests[5].path.as_str()),
        ("DELETE", "/session/root-1")
    );

    let scoped_create: Value =
        serde_json::from_str(&requests[6].body).expect("scoped create-session body JSON");
    assert_eq!(
        scoped_create
            .pointer("/capabilities/alwaysMatch/appium:app")
            .and_then(Value::as_str),
        Some("4242"),
        "the scoped session must attach by PID instead of executing the friendly name"
    );
    assert_ne!(
        scoped_create
            .pointer("/capabilities/alwaysMatch/appium:app")
            .and_then(Value::as_str),
        Some("Chromium"),
        "the running app's accessibility name must never be sent as a launch program"
    );
    assert_eq!(requests[7].path, "/session/scoped-1/source");
    assert_eq!(
        (requests[8].method.as_str(), requests[8].path.as_str()),
        ("DELETE", "/session/scoped-1")
    );

    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_real_session_spawns_with_session_metadata_env() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_real_session_spawns_with_session_metadata_env");
    let (endpoint, server) = spawn_tree_webdriver_server("Chromium");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_log = env._tmp.path().join("launch-env.log");
    let dbus_send_log = env._tmp.path().join("dbus-send.log");
    let dbus_send_fail_once = env._tmp.path().join("dbus-send-failed-once");
    let fake_app = fake_bin.join("chromium");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\nprintf 'pid=%s\\nargs=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\natspi=%s\\nxdg=%s\\naccessibility_enabled=%s\\n' \"$$\" \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${AT_SPI_BUS_ADDRESS-unset}\" \"${XDG_SESSION_TYPE-unset}\" \"${ACCESSIBILITY_ENABLED-unset}\" > \"$FAKE_LAUNCH_LOG\"\nsleep 5\n",
    );
    install_fake_atspi_bus_query(&fake_bin);
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let mut session_host = Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn fake desktop session host");
    let session_host_pid = session_host.id();
    let session_host_info = wait_for_process_info(session_host_pid)
        .expect("fake desktop session host should be visible");
    let owner_process = read_process_info(std::process::id())
        .expect("read current process")
        .expect("current process alive");
    let session_id = format!("d-real-launch-{}", std::process::id());
    with_automation_sessions_dir(&env.runtime_dir, || {
        Registry::open(EntityKind::Desktop)
            .expect("desktop registry")
            .register(NewEntity {
                id: session_id.clone(),
                name: None,
                profile: "local".to_string(),
                pid: session_host_info.pid,
                pid_start_time: session_host_info.start_time,
                owner_pid: owner_process.pid,
                owner_pid_start_time: owner_process.start_time,
                rpc_endpoint: Some(format!("appium:{endpoint}")),
                idle_timeout: Duration::from_secs(1800),
            })
            .expect("register real-mode desktop session");
    });
    let metadata_dir = env._tmp.path().join("metadata");
    fs::create_dir_all(&metadata_dir).expect("metadata dir");
    let metadata = DesktopSession {
        session_id: session_id.clone(),
        host_id: "test-host".to_string(),
        execution_mode: ExecutionMode::IsolatedExecutorSession,
        owner_account: "agent".to_string(),
        display_handle: "wayland-launch-test".to_string(),
        accessibility_handle: "unix:path=/tmp/ah-launch-at-spi-bus".to_string(),
        appium_endpoint: endpoint.clone(),
        remote_view: RemoteView {
            provider: "rustdesk".to_string(),
            state: RemoteViewState::Stopped,
        },
        artifacts_dir: env._tmp.path().display().to_string(),
        state: DesktopSessionState::Ready,
        platform_account: None,
        platform_bindings: Vec::new(),
        fingerprint: None,
    };
    fs::write(
        metadata_dir.join(format!("{session_id}.json")),
        serde_json::to_vec_pretty(&metadata).expect("metadata json"),
    )
    .expect("write metadata");

    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--json",
            "--session",
            &session_id,
            fake_app.to_str().expect("fake app path utf8"),
            "--",
            "--flag",
            "value with spaces",
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_LOG", &launch_log)
        .env("FAKE_DBUS_SEND_LOG", &dbus_send_log)
        .env("FAKE_DBUS_SEND_FAIL_ONCE_FILE", &dbus_send_fail_once)
        .env(
            "FAKE_AT_SPI_BUS_ADDRESS",
            "unix:path=/tmp/ah-launch-private-at-spi-bus,guid=0123456789abcdef",
        )
        .env("PATH", &path)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .env("AT_SPI_BUS_ADDRESS", "unix:path=/tmp/host-at-spi-bus")
        .reliable_output()
        .expect("run desktop launch");
    env.log_output(
        "launch-real-session-metadata-env",
        &["desktop", "launch", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop launch with session metadata env", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "launch output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["sessionId"], session_id);
    assert_eq!(report["success"], true);
    assert_eq!(report["data"]["app_name"], "Chromium");
    assert_eq!(report["data"]["launch_method"], "direct");
    assert!(report["data"]["pid"].is_u64());
    assert_eq!(report["data"]["args"][0], "--flag");
    assert_eq!(report["data"]["args"][1], "value with spaces");

    let requests = server.join().expect("join fake WebDriver").expect("server ok");
    assert_eq!(requests.len(), 4, "unexpected requests: {requests:#?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/status");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/session");
    let create_body: Value = serde_json::from_str(&requests[1].body).expect("create body JSON");
    assert_eq!(
        create_body
            .pointer("/capabilities/alwaysMatch/appium:app")
            .and_then(Value::as_str),
        Some("Root"),
        "desktop launch should observe the existing tree instead of delegating process launch to WebDriver"
    );
    assert_eq!(requests[2].method, "GET");
    assert_eq!(requests[2].path, "/session/tree-1/source");
    assert_eq!(requests[3].method, "DELETE");
    assert_eq!(requests[3].path, "/session/tree-1");

    let launch_env = fs::read_to_string(&launch_log).expect("launch env log");
    env.log_child_line("launched app environment", &launch_env);
    assert_eq!(
        launch_env.matches("--force-renderer-accessibility").count(),
        1,
        "direct Chromium launch must add the renderer accessibility switch exactly once; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("args=--force-renderer-accessibility --flag value with spaces"),
        "injected Chromium switch must preserve caller argument order and contents; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("wayland=wayland-launch-test"),
        "launched app should receive session WAYLAND_DISPLAY; log={launch_env}"
    );
    assert!(
        launch_env.contains("display=unset"),
        "launched app should not inherit host DISPLAY for Wayland sessions; log={launch_env}"
    );
    assert!(
        launch_env.contains("dbus=unix:path=/tmp/ah-launch-at-spi-bus"),
        "launched app should receive session DBUS_SESSION_BUS_ADDRESS; log={launch_env}"
    );
    assert!(
        launch_env.contains("atspi=unix:path=/tmp/ah-launch-private-at-spi-bus"),
        "launched app should receive AT_SPI_BUS_ADDRESS discovered from the managed session bus; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        !launch_env.contains("atspi=unix:path=/tmp/host-at-spi-bus"),
        "host AT_SPI_BUS_ADDRESS must not leak into the managed session; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("xdg=wayland"),
        "launched app should receive Wayland session type; log={launch_env}"
    );
    assert!(
        launch_env.contains("accessibility_enabled=1"),
        "Chromium must opt into the Linux AT-SPI platform bridge; launch_env={launch_env} {}",
        env.failure_context()
    );

    let dbus_send = fs::read_to_string(&dbus_send_log).unwrap_or_else(|error| {
        panic!(
            "managed AT-SPI query was not recorded ({error}); {}",
            env.failure_context()
        )
    });
    env.log_child_line("managed AT-SPI bus query", &dbus_send);
    assert!(
        dbus_send.contains("--bus=unix:path=/tmp/ah-launch-at-spi-bus"),
        "AT-SPI discovery must query the persisted managed session bus; query={dbus_send} {}",
        env.failure_context()
    );
    assert!(
        dbus_send.contains("org.a11y.Bus.GetAddress"),
        "AT-SPI discovery must call org.a11y.Bus.GetAddress; query={dbus_send} {}",
        env.failure_context()
    );
    assert!(
        dbus_send.contains("dbus=unix:path=/tmp/ah-launch-at-spi-bus")
            && dbus_send.contains("atspi=unset"),
        "AT-SPI discovery must use only managed session environment; query={dbus_send} {}",
        env.failure_context()
    );
    assert_eq!(
        dbus_send.matches("org.a11y.Bus.GetAddress").count(),
        2,
        "AT-SPI discovery should retry one transient service race and then succeed; query={dbus_send} {}",
        env.failure_context()
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if let Some(pid) = report["data"]["pid"].as_u64() {
        let _ = Command::new("kill").arg(pid.to_string()).reliable_output();
    }
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_tree_timeout_succeeds_when_process_is_running() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_tree_timeout_succeeds_when_process_is_running");
    let (endpoint, server) = spawn_empty_tree_webdriver_server();
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_log = env._tmp.path().join("launch-env.log");
    let dbus_send_log = env._tmp.path().join("dbus-send.log");
    let fake_app = fake_bin.join("fake-long-running-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\nprintf 'pid=%s\\nargs=%s\\nwayland=%s\\ndisplay=%s\\naccessibility_enabled=%s\\n' \"$$\" \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${ACCESSIBILITY_ENABLED-unset}\" > \"$FAKE_LAUNCH_LOG\"\nsleep 5\n",
    );
    install_fake_atspi_bus_query(&fake_bin);
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("launch-tree-unavailable", &endpoint);
    let metadata_dir = env._tmp.path().join("metadata");
    fs::create_dir_all(&metadata_dir).expect("metadata dir");
    let metadata = DesktopSession {
        session_id: session_id.clone(),
        host_id: "test-host".to_string(),
        execution_mode: ExecutionMode::IsolatedExecutorSession,
        owner_account: "agent".to_string(),
        display_handle: "wayland-launch-timeout-test".to_string(),
        accessibility_handle: "unix:path=/tmp/ah-launch-timeout-at-spi-bus".to_string(),
        appium_endpoint: endpoint.clone(),
        remote_view: RemoteView {
            provider: "rustdesk".to_string(),
            state: RemoteViewState::Stopped,
        },
        artifacts_dir: env._tmp.path().display().to_string(),
        state: DesktopSessionState::Ready,
        platform_account: None,
        platform_bindings: Vec::new(),
        fingerprint: None,
    };
    fs::write(
        metadata_dir.join(format!("{session_id}.json")),
        serde_json::to_vec_pretty(&metadata).expect("metadata json"),
    )
    .expect("write metadata");

    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--json",
            "--session",
            &session_id,
            "--timeout",
            "0",
            fake_app.to_str().expect("fake app path utf8"),
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_LOG", &launch_log)
        .env("FAKE_DBUS_SEND_LOG", &dbus_send_log)
        .env(
            "FAKE_AT_SPI_BUS_ADDRESS",
            "unix:path=/tmp/ah-launch-timeout-private-at-spi-bus,guid=0123456789abcdef",
        )
        .env("PATH", &path)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .reliable_output()
        .expect("run desktop launch");
    env.log_output(
        "launch-tree-timeout-running-process",
        &["desktop", "launch", "--json", "--timeout", "0"],
        &output,
    );
    env.assert_success(
        "desktop launch should not fail for running app hidden from tree",
        &output,
    );

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "launch output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], true);
    assert_eq!(report["data"]["tree_confirmed"], false);
    assert_eq!(report["data"]["launch_method"], "direct");
    let pid = report["data"]["pid"].as_u64().expect("running launch should report pid");
    assert!(
        wait_until(Duration::from_secs(2), || launch_log.exists()),
        "fake app should have started and written launch log; log={}",
        env.log_path.display()
    );
    let launch_env = fs::read_to_string(&launch_log).expect("launch env log");
    env.log_child_line("launched app environment", &launch_env);
    assert!(
        launch_env.contains("args=\n"),
        "unrelated application arguments must remain unchanged; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        !launch_env.contains("--force-renderer-accessibility"),
        "unrelated applications must not receive Chromium-specific switches; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("accessibility_enabled=unset"),
        "unrelated applications must not receive Chromium-specific accessibility environment; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("wayland=wayland-launch-timeout-test"),
        "fallback success must still launch inside the target desktop session; log={launch_env}"
    );
    let dbus_send = fs::read_to_string(&dbus_send_log).unwrap_or_else(|error| {
        panic!(
            "managed AT-SPI query was not recorded ({error}); {}",
            env.failure_context()
        )
    });
    env.log_child_line("managed AT-SPI bus query", &dbus_send);

    let requests = server.join().expect("join fake WebDriver").expect("server ok");
    assert_eq!(requests.len(), 4, "unexpected requests: {requests:#?}");

    let _ = Command::new("kill").arg(pid.to_string()).reliable_output();
    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_uses_sway_exec_for_managed_session() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_uses_sway_exec_for_managed_session");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_log = env._tmp.path().join("launch-env.log");
    let sway_log = env._tmp.path().join("launch-swaymsg.log");
    let dbus_send_log = env._tmp.path().join("dbus-send.log");
    let shell_injection_marker = env._tmp.path().join("shell-injection-ran");
    let shell_injection_arg = format!("$(touch {})", shell_injection_marker.display());
    let fake_app = fake_bin.join("electron32");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\natspi=%s\\nxdg=%s\\naccessibility_enabled=%s\\n' \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${AT_SPI_BUS_ADDRESS-unset}\" \"${XDG_SESSION_TYPE-unset}\" \"${ACCESSIBILITY_ENABLED-unset}\" > \"$FAKE_LAUNCH_LOG\"\nsleep 5\n",
    );
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'swaysock=%s\\nargs=%s\\n' \"${SWAYSOCK-unset}\" \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\nif [ \"$*\" = '-t get_tree' ]; then\n  printf '{\"nodes\":[{\"type\":\"output\",\"nodes\":[{\"type\":\"workspace\",\"nodes\":[{\"type\":\"con\",\"name\":\"Electron\",\"app_id\":\"electron32\",\"pid\":123,\"focused\":true,\"visible\":true,\"nodes\":[]}]}]}]}'\n  exit 0\nfi\nif [ \"${1-}\" = exec ]; then\n  shift\n  sh -c \"$1\" >/dev/null 2>&1 &\nfi\nprintf '[{\"success\":true}]\\n'\n",
    );
    install_fake_atspi_bus_query(&fake_bin);

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-launch", "http://127.0.0.1:9");
    let registration = env.registration_json(&session_id);
    let session_pid = registration["pid"].as_u64().expect("session pid") as u32;
    let metadata_dir = env._tmp.path().join("metadata");
    fs::create_dir_all(&metadata_dir).expect("metadata dir");
    let metadata = DesktopSession {
        session_id: session_id.clone(),
        host_id: "test-host".to_string(),
        execution_mode: ExecutionMode::IsolatedExecutorSession,
        owner_account: "agent".to_string(),
        display_handle: "wayland-managed-test".to_string(),
        accessibility_handle: "unix:path=/tmp/ah-managed-at-spi-bus".to_string(),
        appium_endpoint: "http://127.0.0.1:9".to_string(),
        remote_view: RemoteView {
            provider: "rustdesk".to_string(),
            state: RemoteViewState::Stopped,
        },
        artifacts_dir: env._tmp.path().display().to_string(),
        state: DesktopSessionState::Ready,
        platform_account: None,
        platform_bindings: Vec::new(),
        fingerprint: None,
    };
    fs::write(
        metadata_dir.join(format!("{session_id}.json")),
        serde_json::to_vec_pretty(&metadata).expect("metadata json"),
    )
    .expect("write metadata");
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{session_pid}-test-ipc"));
    fs::write(&sway_socket, "").expect("fake sway IPC socket marker");
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--json",
            "--session",
            &session_id,
            fake_app.to_str().expect("fake app path utf8"),
            "--",
            "--flag",
            "value with spaces",
            &shell_injection_arg,
            "--force-renderer-accessibility",
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_LOG", &launch_log)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_DBUS_SEND_LOG", &dbus_send_log)
        .env(
            "FAKE_AT_SPI_BUS_ADDRESS",
            "unix:path=/tmp/ah-managed-private-at-spi-bus,guid=0123456789abcdef",
        )
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .env("AT_SPI_BUS_ADDRESS", "unix:path=/tmp/host-at-spi-bus")
        .reliable_output()
        .expect("run desktop launch");
    env.log_output(
        "launch-managed-session-swaymsg",
        &["desktop", "launch", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop launch managed sway fallback", &output);
    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "launch output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], true);
    assert_eq!(report["data"]["launch_method"], "swaymsg");
    assert!(report["data"]["pid"].is_u64());
    assert_eq!(report["data"]["app_name"], "Electron");
    assert_eq!(report["data"]["app_id"], "electron32");
    assert_eq!(report["data"]["app_role"], "application");

    assert!(
        wait_until(Duration::from_secs(2), || launch_log.exists()),
        "fake app should be started through swaymsg; log={}",
        env.log_path.display()
    );
    let launch_env = fs::read_to_string(&launch_log).expect("launch env log");
    let sway_calls = fs::read_to_string(&sway_log).expect("swaymsg log");
    env.log_child_line("sway-launched app environment", &launch_env);
    env.log_child_line("swaymsg calls", &sway_calls);
    assert!(
        sway_calls.contains(&format!("swaysock={}", sway_socket.display())),
        "desktop launch should target the managed sway IPC socket; log={sway_calls}"
    );
    assert!(
        sway_calls.contains("args=exec env -u DISPLAY -u NO_AT_BRIDGE -u GTK_A11Y"),
        "desktop launch should use swaymsg exec with explicit env; log={sway_calls}"
    );
    assert!(
        sway_calls.contains("-u AT_SPI_BUS_ADDRESS -u GDK_BACKEND -u QT_QPA_PLATFORM "),
        "a caller's X11 toolkit pins must not reach an app in the Wayland session; \
         log={sway_calls}"
    );
    assert!(
        sway_calls.contains("'value with spaces'"),
        "desktop launch should shell-quote application arguments passed through sway; log={sway_calls}"
    );
    assert_eq!(
        launch_env.matches("--force-renderer-accessibility").count(),
        1,
        "versioned Electron launch must preserve a caller-supplied renderer accessibility switch without duplication; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains(&shell_injection_arg),
        "sway launch must pass shell metacharacters literally; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        !shell_injection_marker.exists(),
        "sway launch shell quoting must prevent command substitution; {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("wayland=wayland-managed-test"),
        "sway-launched app should receive session WAYLAND_DISPLAY; log={launch_env}"
    );
    assert!(
        launch_env.contains("display=unset"),
        "sway-launched app should not inherit host DISPLAY; log={launch_env}"
    );
    assert!(
        launch_env.contains("dbus=unix:path=/tmp/ah-managed-at-spi-bus"),
        "sway-launched app should receive session DBUS_SESSION_BUS_ADDRESS; log={launch_env}"
    );
    assert!(
        launch_env.contains("atspi=unix:path=/tmp/ah-managed-private-at-spi-bus"),
        "sway-launched app should receive AT_SPI_BUS_ADDRESS discovered from the managed session bus; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        !launch_env.contains("atspi=unix:path=/tmp/host-at-spi-bus"),
        "host AT_SPI_BUS_ADDRESS must not leak into the sway-launched app; launch_env={launch_env} {}",
        env.failure_context()
    );
    assert!(
        launch_env.contains("accessibility_enabled=1"),
        "Electron must opt into the Linux AT-SPI platform bridge; launch_env={launch_env} {}",
        env.failure_context()
    );

    let dbus_send = fs::read_to_string(&dbus_send_log).unwrap_or_else(|error| {
        panic!(
            "managed AT-SPI query was not recorded ({error}); {}",
            env.failure_context()
        )
    });
    env.log_child_line("managed AT-SPI bus query", &dbus_send);
    assert!(
        dbus_send.contains("--bus=unix:path=/tmp/ah-managed-at-spi-bus"),
        "AT-SPI discovery must query the persisted managed session bus; query={dbus_send} {}",
        env.failure_context()
    );
    assert!(
        dbus_send.contains("org.a11y.Bus.GetAddress"),
        "AT-SPI discovery must call org.a11y.Bus.GetAddress; query={dbus_send} {}",
        env.failure_context()
    );
    assert!(
        dbus_send.contains("dbus=unix:path=/tmp/ah-managed-at-spi-bus")
            && dbus_send.contains("atspi=unset"),
        "AT-SPI discovery must use only managed session environment; query={dbus_send} {}",
        env.failure_context()
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if let Some(pid) = report["data"]["pid"].as_u64() {
        let _ = Command::new("kill").arg(pid.to_string()).reliable_output();
    }
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_fails_closed_when_atspi_service_is_unavailable() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_fails_closed_when_atspi_service_is_unavailable");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_marker = env._tmp.path().join("app-launched");
    let dbus_send_log = env._tmp.path().join("dbus-send.log");
    let fake_app = fake_bin.join("fake-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\n: > \"$FAKE_LAUNCH_MARKER\"\nsleep 5\n",
    );
    write_executable(
        &fake_bin.join("dbus-send"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\ndbus=%s\\natspi=%s\\n' \"$*\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${AT_SPI_BUS_ADDRESS-unset}\" >> \"$FAKE_DBUS_SEND_LOG\"\nprintf 'org.a11y.Bus is unavailable\\n' >&2\nexit 42\n",
    );

    let endpoint = "http://127.0.0.1:9";
    let (session_id, mut session_host) =
        env.register_real_desktop_session("atspi-unavailable", endpoint);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        "wayland-atspi-unavailable",
        "unix:path=/tmp/ah-unavailable-managed-bus",
    );
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let started = Instant::now();
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--session",
            &session_id,
            "--timeout",
            "0",
            fake_app.to_str().expect("fake app path utf8"),
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_MARKER", &launch_marker)
        .env("FAKE_DBUS_SEND_LOG", &dbus_send_log)
        .env("PATH", &path)
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .env("AT_SPI_BUS_ADDRESS", "unix:path=/tmp/host-atspi")
        .reliable_output()
        .expect("run desktop launch");
    let elapsed = started.elapsed();
    env.log_output(
        "launch-atspi-service-unavailable",
        &["desktop", "launch", "--session", &session_id],
        &output,
    );
    env.log_child_line("AT-SPI unavailable elapsed", &format!("{elapsed:?}"));

    assert!(
        !output.status.success(),
        "launch must fail when managed AT-SPI discovery fails; {}",
        env.failure_context()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("org.a11y.Bus.GetAddress remained unavailable")
            && stderr.contains("org.a11y.Bus is unavailable"),
        "launch error must preserve actionable managed-bus failure context; stderr={stderr} {}",
        env.failure_context()
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "unavailable AT-SPI service must fail within the bounded retry window; elapsed={elapsed:?} {}",
        env.failure_context()
    );
    assert!(
        !launch_marker.exists(),
        "application must not start without the managed AT-SPI address; {}",
        env.failure_context()
    );
    let query_log = fs::read_to_string(&dbus_send_log).expect("dbus-send log");
    env.log_child_line("unavailable AT-SPI queries", &query_log);
    assert!(
        query_log.matches("org.a11y.Bus.GetAddress").count() >= 2
            && query_log.contains("dbus=unix:path=/tmp/ah-unavailable-managed-bus")
            && query_log.contains("atspi=unset")
            && !query_log.contains("dbus=host-dbus"),
        "AT-SPI retries must stay on the managed bus with host AT-SPI removed; query={query_log} {}",
        env.failure_context()
    );

    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_rejects_non_unix_atspi_address_before_spawn() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_rejects_non_unix_atspi_address_before_spawn");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_marker = env._tmp.path().join("app-launched");
    let dbus_send_log = env._tmp.path().join("dbus-send.log");
    let fake_app = fake_bin.join("fake-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\n: > \"$FAKE_LAUNCH_MARKER\"\nsleep 5\n",
    );
    install_fake_atspi_bus_query(&fake_bin);

    let endpoint = "http://127.0.0.1:9";
    let (session_id, mut session_host) =
        env.register_real_desktop_session("invalid-atspi-address", endpoint);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        "wayland-invalid-atspi",
        "unix:path=/tmp/ah-invalid-address-managed-bus",
    );
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--session",
            &session_id,
            fake_app.to_str().expect("fake app path utf8"),
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_MARKER", &launch_marker)
        .env("FAKE_DBUS_SEND_LOG", &dbus_send_log)
        .env("FAKE_AT_SPI_BUS_ADDRESS", "tcp:host=127.0.0.1,port=1")
        .env("PATH", &path)
        .reliable_output()
        .expect("run desktop launch");
    env.log_output(
        "launch-invalid-atspi-address",
        &["desktop", "launch", "--session", &session_id],
        &output,
    );

    assert!(
        !output.status.success(),
        "launch must reject a non-Unix AT-SPI bus; {}",
        env.failure_context()
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("invalid private Unix D-Bus address"),
        "invalid AT-SPI output should produce a precise error; stderr={stderr} {}",
        env.failure_context()
    );
    assert!(
        !launch_marker.exists(),
        "application must not start with an invalid AT-SPI address; {}",
        env.failure_context()
    );

    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_terminates_timed_out_atspi_queries() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_launch_terminates_timed_out_atspi_queries");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_marker = env._tmp.path().join("app-launched");
    let dbus_send_pid_log = env._tmp.path().join("dbus-send-pids.log");
    let fake_app = fake_bin.join("fake-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\n: > \"$FAKE_LAUNCH_MARKER\"\nsleep 5\n",
    );
    write_executable(
        &fake_bin.join("dbus-send"),
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$$\" >> \"$FAKE_DBUS_SEND_PID_LOG\"\nexec sleep 30\n",
    );

    let endpoint = "http://127.0.0.1:9";
    let (session_id, mut session_host) =
        env.register_real_desktop_session("atspi-query-timeout", endpoint);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        "wayland-atspi-query-timeout",
        "unix:path=/tmp/ah-timeout-managed-bus",
    );
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let started = Instant::now();
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--session",
            &session_id,
            fake_app.to_str().expect("fake app path utf8"),
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_MARKER", &launch_marker)
        .env("FAKE_DBUS_SEND_PID_LOG", &dbus_send_pid_log)
        .env("PATH", &path)
        .reliable_output()
        .expect("run desktop launch");
    let elapsed = started.elapsed();
    env.log_output(
        "launch-atspi-query-timeout",
        &["desktop", "launch", "--session", &session_id],
        &output,
    );
    env.log_child_line("AT-SPI timeout elapsed", &format!("{elapsed:?}"));

    assert!(
        !output.status.success(),
        "launch must fail when AT-SPI queries hang; {}",
        env.failure_context()
    );
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("query process exceeded 1000ms"),
        "timeout error must identify the terminated query process; {}",
        env.failure_context()
    );
    assert!(
        elapsed < Duration::from_secs(6),
        "hung dbus-send processes must respect the total timeout; elapsed={elapsed:?} {}",
        env.failure_context()
    );
    assert!(
        !launch_marker.exists(),
        "application must not start after AT-SPI query timeout; {}",
        env.failure_context()
    );
    let pid_log = fs::read_to_string(&dbus_send_pid_log).expect("dbus-send pid log");
    env.log_child_line("timed-out dbus-send pids", &pid_log);
    let query_pids: Vec<u32> =
        pid_log.lines().map(|line| line.parse().expect("dbus-send pid")).collect();
    assert!(
        query_pids.len() >= 2,
        "timeout path should retry within the bounded window; pids={query_pids:?} {}",
        env.failure_context()
    );
    assert!(
        wait_until(Duration::from_secs(2), || query_pids
            .iter()
            .all(|pid| { read_process_info(*pid).ok().flatten().is_none() })),
        "every timed-out dbus-send process must be reaped; pids={query_pids:?} {}",
        env.failure_context()
    );

    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_action_uses_fresh_tree_path_without_synthesized_ancestor_indices() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new(
        "e2e_desktop_action_uses_fresh_tree_path_without_synthesized_ancestor_indices",
    );
    let tree_path = "/desktop_frame/application/frame/panel/panel/panel/panel/panel/panel/document_web/section/landmark/landmark/landmark/article/section/entry[0]";
    let expected_xpath = "/desktop_frame/application/frame/panel/panel/panel/panel/panel/panel/document_web/section/landmark/landmark/landmark/article/section/entry[1]";
    let (endpoint, server) =
        spawn_element_action_webdriver_server(expected_xpath.to_string(), ["value", "clear"]);
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":0,\"devices\":[]}]\\n' ;;\nesac\n",
    );
    let (session_id, mut session_host) =
        env.register_real_desktop_session("tree-path-action", &endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        &endpoint,
        "wayland-action-test",
        "unix:path=/tmp/ah-action-session-bus",
    );
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let mut command = env.real_desktop_command();
    command
        .args([
            "desktop",
            "action",
            tree_path,
            "set_value",
            "--value",
            "review credentials boundary",
            "--session",
            &session_id,
            "--json",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus");
    let output = command.reliable_output().expect("run desktop action with fresh tree path");
    env.log_output(
        "desktop-action-fresh-tree-path",
        &[
            "desktop",
            "action",
            tree_path,
            "set_value",
            "--session",
            &session_id,
            "--json",
        ],
        &output,
    );
    env.assert_success("desktop action fresh tree path", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "action output should be JSON ({error}); stdout={} {}",
            String::from_utf8_lossy(&output.stdout),
            env.failure_context()
        )
    });
    assert_eq!(
        report["success"],
        true,
        "the strict WebDriver rejects the old ancestor-[1] XPath; report={report} {}",
        env.failure_context()
    );

    let mut clear_command = env.real_desktop_command();
    clear_command
        .args([
            "desktop",
            "action",
            tree_path,
            "clear",
            "--session",
            &session_id,
            "--json",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus");
    let clear_output =
        clear_command.reliable_output().expect("run desktop clear with fresh tree path");
    env.log_output(
        "desktop-clear-fresh-tree-path",
        &[
            "desktop",
            "action",
            tree_path,
            "clear",
            "--session",
            &session_id,
            "--json",
        ],
        &clear_output,
    );
    env.assert_success("desktop clear fresh tree path", &clear_output);
    let clear_report: Value =
        serde_json::from_slice(&clear_output.stdout).unwrap_or_else(|error| {
            panic!(
                "clear output should be JSON ({error}); stdout={} {}",
                String::from_utf8_lossy(&clear_output.stdout),
                env.failure_context()
            )
        });
    assert_eq!(
        clear_report["success"],
        true,
        "clear must use the exact tree path; report={clear_report} {}",
        env.failure_context()
    );

    let requests = server.join().expect("join fake WebDriver").unwrap_or_else(|error| {
        panic!("fake WebDriver failed: {error}; {}", env.failure_context())
    });
    for (index, request) in requests.iter().enumerate() {
        env.log_child_line(
            &format!("WebDriver request {index}"),
            &format!("{} {}\n{}", request.method, request.path, request.body),
        );
    }
    assert_eq!(
        request_routes(&requests),
        [
            "GET /status",
            "POST /session",
            "POST /session/actions-1/element",
            "POST /session/actions-1/element/-org-a11y-atspi-accessible-266/value",
            "DELETE /session/actions-1",
            "GET /status",
            "POST /session",
            "POST /session/actions-1/element",
            "POST /session/actions-1/element/-org-a11y-atspi-accessible-266/clear",
            "DELETE /session/actions-1",
        ],
        "set_value and clear should resolve the path, update the exact element, and clean up; {}",
        env.failure_context()
    );
    let find_body: Value = serde_json::from_str(&requests[2].body).expect("find-element JSON");
    assert_eq!(
        find_body,
        serde_json::json!({"using": "xpath", "value": expected_xpath}),
        "the exact tree path must preserve every omitted ancestor index; {}",
        env.failure_context()
    );
    let value_body: Value = serde_json::from_str(&requests[3].body).expect("element value JSON");
    assert_eq!(
        value_body,
        serde_json::json!({"text": "review credentials boundary"}),
        "set_value payload changed; {}",
        env.failure_context()
    );
    let clear_find_body: Value =
        serde_json::from_str(&requests[7].body).expect("clear find-element JSON");
    assert_eq!(
        clear_find_body,
        serde_json::json!({"using": "xpath", "value": expected_xpath}),
        "clear must preserve every omitted ancestor index; {}",
        env.failure_context()
    );
    let clear_body: Value = serde_json::from_str(&requests[8].body).expect("element clear JSON");
    assert_eq!(
        clear_body,
        serde_json::json!({}),
        "clear payload changed; {}",
        env.failure_context()
    );
    assert!(
        !sway_log.exists(),
        "editable AT-SPI actions must not require an unrelated compositor input preflight; {}",
        env.failure_context()
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_uses_virtual_pointer_for_managed_session() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_click_uses_virtual_pointer_for_managed_session");
    let endpoint = "http://127.0.0.1:9";
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    let wlrctl_log = env._tmp.path().join("wlrctl.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_outputs '*) printf '[{\"name\":\"HEADLESS-1\",\"active\":true,\"rect\":{\"x\":0,\"y\":0,\"width\":1920,\"height\":1080}}]\\n' ;;\nesac\n",
    );
    write_executable(
        &fake_bin.join("wlrctl"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nxdg=%s\\nwayland=%s\\ndisplay=%s\\n' \"$*\" \"${XDG_RUNTIME_DIR-unset}\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" >> \"$FAKE_WLRCTL_LOG\"\n",
    );

    let (session_id, mut session_host) = env.register_real_desktop_session("sway-click", endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let display_handle = env.runtime_dir.join("wayland-pointer-test");
    let _display_socket = env.live_wayland_socket(&display_handle);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        &display_handle.display().to_string(),
        "unix:path=/tmp/fake-at-spi",
    );

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "click",
            "--json",
            "--session",
            &session_id,
            "12",
            "34",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .env("DISPLAY", ":99")
        .reliable_output()
        .expect("run desktop click");
    env.log_output(
        "desktop-click-virtual-pointer",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop click sway fallback", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "click output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], true);

    assert_managed_pointer_call(
        &env,
        &sway_log,
        &wlrctl_log,
        &sway_socket,
        &env.runtime_dir,
        "wayland-pointer-test",
        "pointer click-at 12 34 1920 1080 left 1",
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_element_click_uses_geometry_then_virtual_pointer() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_element_click_uses_geometry_then_virtual_pointer");
    let element_path = "/desktop_frame/application/frame/panel/panel/button[0]";
    let expected_xpath = "/desktop_frame/application/frame/panel/panel/button[1]".to_string();
    let (endpoint, server) = spawn_element_action_webdriver_server(expected_xpath, ["rect"]);
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    let wlrctl_log = env._tmp.path().join("wlrctl.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_outputs '*) printf '[{\"name\":\"HEADLESS-1\",\"active\":true,\"rect\":{\"x\":50,\"y\":30,\"width\":1920,\"height\":1080}}]\\n' ;;\n  *' -t get_tree '*) printf '{\"nodes\":[{\"pid\":4242,\"name\":\"Fixture Window\",\"visible\":true,\"rect\":{\"x\":170,\"y\":110,\"width\":800,\"height\":600},\"window_rect\":{\"x\":3,\"y\":20,\"width\":794,\"height\":577},\"nodes\":[],\"floating_nodes\":[]}],\"floating_nodes\":[]}\\n' ;;\nesac\n",
    );
    write_executable(
        &fake_bin.join("wlrctl"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nxdg=%s\\nwayland=%s\\ndisplay=%s\\n' \"$*\" \"${XDG_RUNTIME_DIR-unset}\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" >> \"$FAKE_WLRCTL_LOG\"\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("element-pointer", &endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let display_handle = env.runtime_dir.join("wayland-element-pointer");
    let _display_socket = env.live_wayland_socket(&display_handle);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        &endpoint,
        &display_handle.display().to_string(),
        "unix:path=/tmp/fake-at-spi",
    );
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "action",
            "--json",
            "--session",
            &session_id,
            element_path,
            "click",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .env("DISPLAY", ":99")
        .reliable_output()
        .expect("run desktop element click");
    env.log_output(
        "desktop-element-click-virtual-pointer",
        &["desktop", "action", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop element click virtual pointer", &output);
    let report: Value = serde_json::from_slice(&output.stdout).expect("element click JSON");
    assert_eq!(
        report["success"],
        true,
        "report={report}; {}",
        env.failure_context()
    );

    let requests = server.join().expect("join fake WebDriver").unwrap_or_else(|error| {
        panic!("fake WebDriver failed: {error}; {}", env.failure_context())
    });
    assert_eq!(
        request_routes(&requests),
        [
            "GET /status",
            "POST /session",
            "POST /session/actions-1/element",
            "GET /session/actions-1/element/-org-a11y-atspi-accessible-266/rect",
            "DELETE /session/actions-1",
        ],
        "managed element click must use WebDriver only for geometry; {}",
        env.failure_context()
    );
    let sway_calls = fs::read_to_string(&sway_log).expect("read sway log");
    assert_eq!(
        sway_calls.lines().collect::<Vec<_>>(),
        [
            format!("args=-s {} -t get_outputs", sway_socket.display()),
            format!("args=-s {} -t get_tree", sway_socket.display()),
        ],
        "managed semantic click must resolve pointer output and target window origin; {}",
        env.failure_context()
    );
    let wlrctl_calls = fs::read_to_string(&wlrctl_log).expect("read wlrctl log");
    let expected_runtime = format!("xdg={}", env.runtime_dir.display());
    assert_eq!(
        wlrctl_calls.lines().collect::<Vec<_>>(),
        [
            "args=pointer click-at 194 319 1920 1080 left 1",
            expected_runtime.as_str(),
            "wayland=wayland-element-pointer",
            "display=unset",
        ],
        "window-relative element center must include the compositor window origin and remove the output origin; {}",
        env.failure_context()
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_propagates_virtual_pointer_failure() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_click_propagates_virtual_pointer_failure");
    let endpoint = "http://127.0.0.1:9";
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    let wlrctl_log = env._tmp.path().join("wlrctl.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_outputs '*) printf '[{\"name\":\"HEADLESS-1\",\"active\":true,\"rect\":{\"x\":0,\"y\":0,\"width\":1920,\"height\":1080}}]\\n' ;;\nesac\n",
    );
    write_executable(
        &fake_bin.join("wlrctl"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nxdg=%s\\nwayland=%s\\ndisplay=%s\\n' \"$*\" \"${XDG_RUNTIME_DIR-unset}\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" >> \"$FAKE_WLRCTL_LOG\"\nprintf 'virtual pointer protocol rejected input\\n' >&2\nexit 23\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-click-stalled-appium", endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let display_handle = env.runtime_dir.join("wayland-pointer-failure");
    let _display_socket = env.live_wayland_socket(&display_handle);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        &display_handle.display().to_string(),
        "unix:path=/tmp/fake-at-spi",
    );

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "click",
            "--json",
            "--session",
            &session_id,
            "56",
            "78",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .reliable_output()
        .expect("run desktop click with stalled Appium");
    env.log_output(
        "desktop-click-stalled-appium-fallback",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    assert!(
        !output.status.success(),
        "wlrctl failure must propagate as a non-zero CLI status; {}",
        env.failure_context()
    );

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "click output should be JSON ({error}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], false);
    assert_eq!(report["error"]["source"], "wlrctl");
    assert!(
        report["error"]["message"]
            .as_str()
            .is_some_and(|message| message.contains("virtual pointer protocol rejected input")),
        "JSON diagnostics must preserve injector stderr; report={report}; {}",
        env.failure_context()
    );
    assert_managed_pointer_call(
        &env,
        &sway_log,
        &wlrctl_log,
        &sway_socket,
        &env.runtime_dir,
        "wayland-pointer-failure",
        "pointer click-at 56 78 1920 1080 left 1",
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_bounds_virtual_pointer_timeout() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_click_bounds_virtual_pointer_timeout");
    let endpoint = "http://127.0.0.1:9";
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_outputs '*) printf '[{\"name\":\"HEADLESS-1\",\"active\":true,\"rect\":{\"x\":0,\"y\":0,\"width\":1920,\"height\":1080}}]\\n' ;;\nesac\n",
    );
    write_executable(
        &fake_bin.join("wlrctl"),
        "#!/bin/sh\nset -eu\nprintf 'virtual pointer stopped responding\\n' >&2\nexec sleep 60\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-click-timeout", endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let display_handle = env.runtime_dir.join("wayland-pointer-timeout");
    let _display_socket = env.live_wayland_socket(&display_handle);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        &display_handle.display().to_string(),
        "unix:path=/tmp/fake-at-spi",
    );
    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );

    let started = Instant::now();
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "click",
            "--json",
            "--session",
            &session_id,
            "56",
            "78",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .reliable_output()
        .expect("run desktop click with stalled virtual pointer");
    let elapsed = started.elapsed();
    env.log_output(
        "desktop-click-virtual-pointer-timeout",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    assert!(
        !output.status.success(),
        "a timed-out virtual pointer must return a non-zero CLI status; {}",
        env.failure_context()
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "virtual pointer timeout was not bounded; elapsed={elapsed:?}; {}",
        env.failure_context()
    );
    let report: Value = serde_json::from_slice(&output.stdout).expect("pointer timeout JSON");
    assert_eq!(report["success"], false);
    assert_eq!(report["error"]["source"], "wlrctl");
    assert!(
        report["error"]["message"].as_str().is_some_and(|message| {
            message.contains("timed out after 2s")
                && message.contains("virtual pointer stopped responding")
        }),
        "timeout report must retain bounded-wait and stderr diagnostics; report={report}; {}",
        env.failure_context()
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_preserves_modifiers_with_virtual_pointer() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_click_preserves_modifiers_with_virtual_pointer");
    let endpoint = "http://127.0.0.1:9";
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    let wlrctl_log = env._tmp.path().join("wlrctl.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_outputs '*) printf '[{\"name\":\"HEADLESS-1\",\"active\":true,\"rect\":{\"x\":0,\"y\":0,\"width\":1920,\"height\":1080}}]\\n' ;;\nesac\n",
    );
    write_executable(
        &fake_bin.join("wlrctl"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nxdg=%s\\nwayland=%s\\ndisplay=%s\\n' \"$*\" \"${XDG_RUNTIME_DIR-unset}\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" >> \"$FAKE_WLRCTL_LOG\"\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-click-modifiers", endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let display_handle = env.runtime_dir.join("wayland-pointer-modifiers");
    let _display_socket = env.live_wayland_socket(&display_handle);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        endpoint,
        &display_handle.display().to_string(),
        "unix:path=/tmp/fake-at-spi",
    );

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "click",
            "--json",
            "--session",
            &session_id,
            "--modifiers",
            "ctrl",
            "12",
            "34",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .reliable_output()
        .expect("run desktop click with modifiers");
    env.log_output(
        "desktop-click-modifiers-no-sway-fallback",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop click with virtual modifiers", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "click output should be JSON ({error}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], true);
    assert_managed_pointer_call(
        &env,
        &sway_log,
        &wlrctl_log,
        &sway_socket,
        &env.runtime_dir,
        "wayland-pointer-modifiers",
        "pointer click-at 12 34 1920 1080 left 1 CTRL",
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_keeps_non_managed_appium_cleanup_bounded() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_click_keeps_non_managed_appium_cleanup_bounded");
    let (endpoint, server) = spawn_cleanup_stalling_webdriver_server();

    let (session_id, mut session_host) =
        env.register_real_desktop_session("appium-click-cleanup-stall", &endpoint);
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "click",
            "--json",
            "--session",
            &session_id,
            "90",
            "91",
        ])
        .reliable_output()
        .expect("run desktop click with stalled Appium cleanup");
    env.log_output(
        "desktop-click-stalled-cleanup",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop click with stalled Appium cleanup", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "click output should be JSON ({error}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], true);

    let observation = server.join().expect("join stalled fake WebDriver").unwrap_or_else(|error| {
        panic!(
            "stalled fake WebDriver failed: {error}; log={}",
            env.log_path.display()
        )
    });
    assert_eq!(
        request_routes(&observation.requests),
        [
            "GET /status",
            "POST /session",
            "POST /session/actions-1/actions",
            "DELETE /session/actions-1",
        ],
        "successful Appium click should only enter cleanup before returning; log={}",
        env.log_path.display()
    );
    assert!(
        observation.peer_disconnected,
        "bounded cleanup should cancel the stalled DELETE request; log={}",
        env.log_path.display()
    );
    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_scroll_and_drag_use_virtual_pointer() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_scroll_and_drag_use_virtual_pointer");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    let wlrctl_log = env._tmp.path().join("wlrctl.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_outputs '*) printf '[{\"name\":\"HEADLESS-1\",\"active\":true,\"rect\":{\"x\":0,\"y\":0,\"width\":1920,\"height\":1080}}]\\n' ;;\nesac\n",
    );
    write_executable(
        &fake_bin.join("wlrctl"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nxdg=%s\\nwayland=%s\\ndisplay=%s\\n' \"$*\" \"${XDG_RUNTIME_DIR-unset}\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" >> \"$FAKE_WLRCTL_LOG\"\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-pointer-operations", "http://127.0.0.1:9");
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let display_handle = env.runtime_dir.join("wayland-pointer-operations");
    let _display_socket = env.live_wayland_socket(&display_handle);
    let metadata_dir = env.write_desktop_metadata(
        &session_id,
        "http://127.0.0.1:9",
        &display_handle.display().to_string(),
        "unix:path=/tmp/fake-at-spi",
    );

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let invalid_scroll_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "scroll",
            "--json",
            "--session",
            &session_id,
            "--x",
            "960",
            "--y",
            "350",
            "--direction",
            "up",
            "--amount=-9223372036854775808",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .reliable_output()
        .expect("run desktop scroll with unrepresentable reversed amount");
    env.log_output(
        "desktop-scroll-rejects-overflow",
        &["desktop", "scroll", "--json", "--session", &session_id],
        &invalid_scroll_output,
    );
    assert!(
        !invalid_scroll_output.status.success(),
        "an amount that overflows direction reversal must fail; {}",
        env.failure_context()
    );
    let invalid_stderr = String::from_utf8_lossy(&invalid_scroll_output.stderr);
    assert!(
        invalid_stderr.contains("cannot be safely reversed")
            && !invalid_stderr.contains("panicked"),
        "overflow must be rejected as an ordinary input error; stderr={invalid_stderr}; {}",
        env.failure_context()
    );
    assert!(
        !sway_log.exists() && !wlrctl_log.exists(),
        "invalid scroll input must be rejected before compositor discovery or injection; {}",
        env.failure_context()
    );

    let scroll_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "scroll",
            "--json",
            "--session",
            &session_id,
            "--x",
            "960",
            "--y",
            "350",
            "--direction",
            "down",
            "--amount",
            "120",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .reliable_output()
        .expect("run desktop scroll");
    env.log_output(
        "desktop-scroll-virtual-pointer",
        &["desktop", "scroll", "--json", "--session", &session_id],
        &scroll_output,
    );
    env.assert_success("desktop scroll virtual pointer", &scroll_output);

    let scroll_report: Value =
        serde_json::from_slice(&scroll_output.stdout).unwrap_or_else(|err| {
            panic!(
                "scroll output should be JSON ({err}); log={}\nstdout:\n{}",
                env.log_path.display(),
                String::from_utf8_lossy(&scroll_output.stdout)
            )
        });
    assert_eq!(scroll_report["success"], true);

    let drag_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "drag",
            "--json",
            "--session",
            &session_id,
            "--from",
            "960,472",
            "--to",
            "1400,472",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_WLRCTL_LOG", &wlrctl_log)
        .reliable_output()
        .expect("run desktop drag");
    env.log_output(
        "desktop-drag-virtual-pointer",
        &["desktop", "drag", "--json", "--session", &session_id],
        &drag_output,
    );
    env.assert_success("desktop drag virtual pointer", &drag_output);
    let drag_report: Value = serde_json::from_slice(&drag_output.stdout).unwrap_or_else(|err| {
        panic!(
            "drag output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&drag_output.stdout)
        )
    });
    assert_eq!(drag_report["success"], true);
    assert_managed_pointer_calls(
        &env,
        &sway_log,
        &wlrctl_log,
        &sway_socket,
        &env.runtime_dir,
        "wayland-pointer-operations",
        &[
            "pointer scroll-at 960 350 1920 1080 120 0",
            "pointer drag 960 472 1400 472 1920 1080",
        ],
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_key_and_type_use_wtype_directly_for_managed_sway() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_key_and_type_use_wtype_directly_for_managed_sway");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let wtype_log = env._tmp.path().join("wtype.log");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("wtype"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\n' \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" >> \"$FAKE_WTYPE_LOG\"\n",
    );
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":0,\"devices\":[]}]\\n' ;;\nesac\n",
    );

    let key_endpoint = "http://127.0.0.1:9".to_string();
    let (session_id, mut session_host) =
        env.register_real_desktop_session("wtype-input", &key_endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");
    let metadata_dir = env._tmp.path().join("metadata");
    fs::create_dir_all(&metadata_dir).expect("metadata dir");
    let metadata = DesktopSession {
        session_id: session_id.clone(),
        host_id: "test-host".to_string(),
        execution_mode: ExecutionMode::IsolatedExecutorSession,
        owner_account: "agent".to_string(),
        display_handle: "wayland-wtype-test".to_string(),
        accessibility_handle: "unix:path=/tmp/ah-wtype-at-spi-bus".to_string(),
        appium_endpoint: key_endpoint.clone(),
        remote_view: RemoteView {
            provider: "rustdesk".to_string(),
            state: RemoteViewState::Stopped,
        },
        artifacts_dir: env._tmp.path().display().to_string(),
        state: DesktopSessionState::Ready,
        platform_account: None,
        platform_bindings: Vec::new(),
        fingerprint: None,
    };
    fs::write(
        metadata_dir.join(format!("{session_id}.json")),
        serde_json::to_vec_pretty(&metadata).expect("metadata json"),
    )
    .expect("write metadata");

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let key_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "key",
            "--json",
            "--session",
            &session_id,
            "ctrl+s",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_WTYPE_LOG", &wtype_log)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .reliable_output()
        .expect("run desktop key");
    env.log_output(
        "desktop-key-wtype-managed",
        &["desktop", "key", "--json", "--session", &session_id],
        &key_output,
    );
    env.assert_success("desktop key wtype managed", &key_output);
    let key_report: Value = serde_json::from_slice(&key_output.stdout).unwrap_or_else(|err| {
        panic!(
            "key output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&key_output.stdout)
        )
    });
    assert_eq!(key_report["success"], true);

    let type_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "type",
            "--json",
            "--session",
            &session_id,
            "hello webui",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_WTYPE_LOG", &wtype_log)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .reliable_output()
        .expect("run desktop type");
    env.log_output(
        "desktop-type-wtype-managed",
        &["desktop", "type", "--json", "--session", &session_id],
        &type_output,
    );
    env.assert_success("desktop type wtype managed", &type_output);
    let type_report: Value = serde_json::from_slice(&type_output.stdout).unwrap_or_else(|err| {
        panic!(
            "type output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&type_output.stdout)
        )
    });
    assert_eq!(type_report["success"], true);
    let wtype_calls = fs::read_to_string(&wtype_log).expect("wtype log");
    assert!(
        wtype_calls.contains("args=-s 200 -M ctrl -k s -m ctrl"),
        "managed key should translate ctrl+s for wtype; log={wtype_calls}"
    );
    assert!(
        wtype_calls.contains("args=-s 200 -- hello webui"),
        "managed type should pass text after --; log={wtype_calls}"
    );
    assert!(
        wtype_calls.matches("wayland=wayland-wtype-test").count() >= 2,
        "wtype should receive the session WAYLAND_DISPLAY for key and type; log={wtype_calls}"
    );
    assert!(
        wtype_calls.matches("display=unset").count() >= 2,
        "wtype should not inherit host DISPLAY for Wayland sessions; log={wtype_calls}"
    );
    assert!(
        wtype_calls.matches("dbus=unix:path=/tmp/ah-wtype-at-spi-bus").count() >= 2,
        "wtype should receive the session DBUS_SESSION_BUS_ADDRESS; log={wtype_calls}"
    );
    let sway_calls = fs::read_to_string(&sway_log).unwrap_or_default();
    assert!(
        sway_calls.contains("-t get_seats"),
        "key/type should verify managed sway input before reporting success; log={sway_calls}"
    );

    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\nprintf '[]\\n'\n",
    );
    let unavailable_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "key",
            "--json",
            "--session",
            &session_id,
            "Return",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_WTYPE_LOG", &wtype_log)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .reliable_output()
        .expect("run managed key without seat0");
    env.log_output(
        "desktop-key-managed-preflight-failure",
        &["desktop", "key", "--json", "--session", &session_id],
        &unavailable_output,
    );
    assert!(
        !unavailable_output.status.success(),
        "managed JSON preflight failures must return a non-zero CLI status; {}",
        env.failure_context()
    );
    let unavailable_report: Value =
        serde_json::from_slice(&unavailable_output.stdout).expect("preflight failure JSON");
    assert_eq!(unavailable_report["success"], false);
    assert_eq!(unavailable_report["error"]["source"], "sway");

    let wtype_before_timeout = fs::read_to_string(&wtype_log).expect("wtype log before timeout");
    let stalled_sway_pid = env._tmp.path().join("stalled-swaymsg.pid");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$$\" > \"$FAKE_SWAYMSG_PID\"\nprintf 'managed sway seat query stalled\\n' >&2\nexec sleep 60\n",
    );
    let started = Instant::now();
    let timeout_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "key",
            "--json",
            "--session",
            &session_id,
            "Return",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_WTYPE_LOG", &wtype_log)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("FAKE_SWAYMSG_PID", &stalled_sway_pid)
        .reliable_output()
        .expect("run managed key with stalled seat inspection");
    let elapsed = started.elapsed();
    env.log_output(
        "desktop-key-managed-preflight-timeout",
        &["desktop", "key", "--json", "--session", &session_id],
        &timeout_output,
    );
    assert!(
        !timeout_output.status.success(),
        "a stalled managed input preflight must return non-zero; {}",
        env.failure_context()
    );
    assert!(
        elapsed < Duration::from_secs(4),
        "managed seat inspection exceeded its bounded wait; elapsed={elapsed:?}; {}",
        env.failure_context()
    );
    let timeout_report: Value =
        serde_json::from_slice(&timeout_output.stdout).expect("preflight timeout JSON");
    assert_eq!(timeout_report["success"], false);
    assert_eq!(timeout_report["error"]["source"], "sway");
    assert!(
        timeout_report["error"]["message"].as_str().is_some_and(|message| {
            message.contains("timed out after 2s")
                && message.contains("managed sway seat query stalled")
        }),
        "timeout JSON must preserve the deadline and subprocess diagnostic; report={timeout_report}; {}",
        env.failure_context()
    );
    let stalled_pid = fs::read_to_string(&stalled_sway_pid)
        .expect("stalled swaymsg pid")
        .trim()
        .parse::<u32>()
        .expect("numeric stalled swaymsg pid");
    assert!(
        !Path::new(&format!("/proc/{stalled_pid}")).exists(),
        "timed-out swaymsg process {stalled_pid} was not killed and reaped; {}",
        env.failure_context()
    );
    assert_eq!(
        fs::read_to_string(&wtype_log).expect("wtype log after timeout"),
        wtype_before_timeout,
        "keyboard injection must not run after a timed-out preflight; {}",
        env.failure_context()
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_screenshot_falls_back_to_ffmpeg_when_grim_fails() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_screenshot_falls_back_to_ffmpeg_when_grim_fails");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let capture_log = env._tmp.path().join("capture-tools.log");

    let grim = fake_bin.join("grim");
    ah_test_process_tree::write_executable(
        &grim,
        "#!/bin/sh\nset -eu\nprintf 'grim:%s\\n' \"$*\" >> \"$FAKE_CAPTURE_LOG\"\nexit 9\n",
    )
    .expect("fake grim");

    let ffmpeg = fake_bin.join("ffmpeg");
    ah_test_process_tree::write_executable(
        &ffmpeg,
        "#!/bin/sh\nset -eu\nprintf 'ffmpeg:%s\\n' \"$*\" >> \"$FAKE_CAPTURE_LOG\"\nout=''\nfor arg in \"$@\"; do out=\"$arg\"; done\nif [ -z \"$out\" ]; then exit 66; fi\nmkdir -p \"$(dirname \"$out\")\"\nprintf 'fake png data' > \"$out\"\n",
    )
    .expect("fake ffmpeg");

    let previous_sessions_dir = std::env::var_os("AH_AUTOMATION_SESSIONS_DIR");
    unsafe {
        std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", &env.runtime_dir);
    }
    let mut session_host = Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn fake desktop session host");
    let session_host_pid = session_host.id();
    let session_host_info = wait_for_process_info(session_host_pid)
        .expect("fake desktop session host should be visible");
    let owner_process = read_process_info(std::process::id())
        .expect("read current process")
        .expect("current process alive");
    let registry = Registry::open(EntityKind::Desktop).expect("desktop registry");
    let session_id = format!("d-fallback-{}", std::process::id());
    registry
        .register(NewEntity {
            id: session_id.clone(),
            name: None,
            profile: "local".to_string(),
            pid: session_host_info.pid,
            pid_start_time: session_host_info.start_time,
            owner_pid: owner_process.pid,
            owner_pid_start_time: owner_process.start_time,
            rpc_endpoint: Some("appium:http://127.0.0.1:4723".to_string()),
            idle_timeout: Duration::from_secs(1800),
        })
        .expect("register real-mode desktop session");
    match previous_sessions_dir {
        Some(value) => unsafe {
            std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", value);
        },
        None => unsafe {
            std::env::remove_var("AH_AUTOMATION_SESSIONS_DIR");
        },
    }

    let output_png = env._tmp.path().join("fallback.png");
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "screenshot",
            "--session",
            &session_id,
            "--json",
            "--output",
            output_png.to_str().expect("utf8 output path"),
        ])
        .env(
            "PATH",
            format!(
                "{}:{}",
                fake_bin.display(),
                std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
            ),
        )
        .env("DISPLAY", ":42")
        .env("FAKE_CAPTURE_LOG", &capture_log)
        .reliable_output()
        .expect("run desktop screenshot");
    env.log_output(
        "screenshot-fallback",
        &["desktop", "screenshot", "--session", &session_id, "--json"],
        &output,
    );
    env.assert_success("desktop screenshot fallback", &output);

    assert!(
        output_png.exists(),
        "fake ffmpeg should write the requested screenshot file; log={}",
        env.log_path.display()
    );
    let manifest: Value = serde_json::from_slice(&output.stdout).expect("screenshot manifest json");
    assert_eq!(manifest["sessionId"], session_id);
    assert_eq!(
        manifest["artifacts"][0]["path"],
        output_png.display().to_string()
    );

    let tools_log = fs::read_to_string(&capture_log).expect("capture log");
    assert!(
        tools_log.contains("grim:"),
        "grim should be attempted first; log={tools_log}"
    );
    assert!(
        tools_log.contains("ffmpeg:"),
        "ffmpeg fallback should run after grim fails; log={tools_log}"
    );
    assert!(
        tools_log.find("grim:") < tools_log.find("ffmpeg:"),
        "capture backend order should be grim then ffmpeg; log={tools_log}"
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_screenshot_uses_session_metadata_environment() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_screenshot_uses_session_metadata_environment");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let capture_log = env._tmp.path().join("capture-env.log");

    let grim = fake_bin.join("grim");
    ah_test_process_tree::write_executable(
        &grim,
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\nxdg=%s\\n' \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${XDG_SESSION_TYPE-unset}\" >> \"$FAKE_CAPTURE_LOG\"\nout=''\nfor arg in \"$@\"; do out=\"$arg\"; done\nprintf 'fake png data' > \"$out\"\n",
    )
    .expect("fake grim");

    let previous_sessions_dir = std::env::var_os("AH_AUTOMATION_SESSIONS_DIR");
    unsafe {
        std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", &env.runtime_dir);
    }
    let mut session_host = Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn fake desktop session host");
    let session_host_pid = session_host.id();
    let session_host_info = wait_for_process_info(session_host_pid)
        .expect("fake desktop session host should be visible");
    let owner_process = read_process_info(std::process::id())
        .expect("read current process")
        .expect("current process alive");
    let registry = Registry::open(EntityKind::Desktop).expect("desktop registry");
    let session_id = format!("d-metadata-{}", std::process::id());
    registry
        .register(NewEntity {
            id: session_id.clone(),
            name: None,
            profile: "local".to_string(),
            pid: session_host_info.pid,
            pid_start_time: session_host_info.start_time,
            owner_pid: owner_process.pid,
            owner_pid_start_time: owner_process.start_time,
            rpc_endpoint: Some("appium:http://127.0.0.1:4723".to_string()),
            idle_timeout: Duration::from_secs(1800),
        })
        .expect("register real-mode desktop session");
    match previous_sessions_dir {
        Some(value) => unsafe {
            std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", value);
        },
        None => unsafe {
            std::env::remove_var("AH_AUTOMATION_SESSIONS_DIR");
        },
    }

    let metadata_dir = env._tmp.path().join("metadata");
    fs::create_dir_all(&metadata_dir).expect("metadata dir");
    let metadata = DesktopSession {
        session_id: session_id.clone(),
        host_id: "test-host".to_string(),
        execution_mode: ExecutionMode::IsolatedExecutorSession,
        owner_account: "agent".to_string(),
        display_handle: "wayland-session-test".to_string(),
        accessibility_handle: "unix:path=/tmp/ah-test-at-spi-bus".to_string(),
        appium_endpoint: "http://127.0.0.1:4723".to_string(),
        remote_view: RemoteView {
            provider: "rustdesk".to_string(),
            state: RemoteViewState::Stopped,
        },
        artifacts_dir: env._tmp.path().display().to_string(),
        state: DesktopSessionState::Ready,
        platform_account: None,
        platform_bindings: Vec::new(),
        fingerprint: None,
    };
    fs::write(
        metadata_dir.join(format!("{session_id}.json")),
        serde_json::to_vec_pretty(&metadata).expect("metadata json"),
    )
    .expect("write metadata");

    let output_png = env._tmp.path().join("metadata.png");
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "screenshot",
            "--session",
            &session_id,
            "--json",
            "--output",
            output_png.to_str().expect("utf8 output path"),
        ])
        .env(
            "PATH",
            format!(
                "{}:{}",
                fake_bin.display(),
                std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
            ),
        )
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .env("FAKE_CAPTURE_LOG", &capture_log)
        .reliable_output()
        .expect("run desktop screenshot");
    env.log_output(
        "screenshot-session-metadata-env",
        &["desktop", "screenshot", "--session", &session_id, "--json"],
        &output,
    );
    env.assert_success("desktop screenshot metadata env", &output);

    let tools_log = fs::read_to_string(&capture_log).expect("capture log");
    assert!(
        tools_log.contains("wayland=wayland-session-test"),
        "grim should use session WAYLAND_DISPLAY; log={tools_log}"
    );
    assert!(
        tools_log.contains("display=unset"),
        "grim should not inherit host DISPLAY for Wayland sessions; log={tools_log}"
    );
    assert!(
        tools_log.contains("dbus=unix:path=/tmp/ah-test-at-spi-bus"),
        "grim should use session DBUS_SESSION_BUS_ADDRESS; log={tools_log}"
    );
    assert!(
        tools_log.contains("xdg=wayland"),
        "grim should see a Wayland session type; log={tools_log}"
    );
    assert!(output_png.exists(), "fake grim should create output image");

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .reliable_output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn e2e_desktop_doctor_reports_packaged_linux_webdriver_runtime() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("e2e_desktop_doctor_reports_packaged_linux_webdriver_runtime");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");

    write_executable(
        &fake_bin.join("pkg-config"),
        "#!/bin/sh\n[ \"$1\" = \"--exists\" ] && [ \"$2\" = \"atspi-2\" ]\n",
    );
    write_executable(
        &fake_bin.join("ffmpeg"),
        "#!/bin/sh\nif [ \"$1\" = \"-hide_banner\" ] && [ \"$2\" = \"-formats\" ]; then printf ' D  x11grab        X11 screen capture\\n'; fi\n",
    );
    for name in [
        "grim",
        "node",
        "rustdesk",
        "selenium-webdriver-at-spi-run",
        "sway",
        "tesseract",
        "wf-recorder",
    ] {
        write_executable(&fake_bin.join(name), "#!/bin/sh\nexit 0\n");
    }

    let listener =
        TcpListener::bind("127.0.0.1:4723").expect("bind test WebDriver endpoint on 4723");
    listener
        .set_nonblocking(true)
        .expect("make test WebDriver endpoint nonblocking");
    let accept_thread = thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if listener.accept().is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    });

    let path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var_os("PATH").unwrap_or_default().to_string_lossy()
    );
    let output = env
        .real_desktop_command()
        .args(["desktop", "doctor", "--json"])
        .env("PATH", path)
        .env("DISPLAY", ":99")
        .reliable_output()
        .expect("run desktop doctor");
    env.log_output(
        "desktop-doctor-packaged-runtime",
        &["desktop", "doctor", "--json"],
        &output,
    );
    env.assert_success("desktop doctor packaged runtime", &output);
    accept_thread.join().expect("test WebDriver endpoint accept thread");

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "doctor output should be JSON ({err}); log={}\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    for feature in ["tree.read", "tree.write"] {
        let entry = report["capabilities"]
            .as_array()
            .expect("capabilities array")
            .iter()
            .find(|entry| entry["feature"] == feature)
            .unwrap_or_else(|| panic!("missing {feature} capability: {report}"));
        assert_eq!(
            entry["state"], "available",
            "{feature} should be available when the packaged KDE AT-SPI runtime and endpoint are present: {entry}"
        );
        let requires = entry["requires"].as_array().expect("requires array");
        assert!(
            requires.iter().any(|requirement| requirement == "selenium-webdriver-at-spi"),
            "{feature} should name the packaged Linux runtime: {entry}"
        );
        assert!(
            !requires.iter().any(|requirement| requirement == "appium-linux-driver"),
            "{feature} should not require a mutable Appium extension install: {entry}"
        );
    }
}

// ---------------------------------------------------------------------------
// Capture pass (Design-First Product Development M3)
// ---------------------------------------------------------------------------
//
// These two tests run the real thing: a managed headless sway session created
// by `ah desktop session new`, the deterministic GTK fixture
// (`fixtures/computer-use/gtk/fixture.py`) launched into it with
// `ah desktop launch`, real keystrokes through `ah desktop key` (wtype), real
// screen identification through sway IPC, and real captures through grim.
// Nothing is faked, so the tools must be present: the Nix dev shell provides
// every one of them, and a missing one fails the test by name rather than
// skipping it, because a skipped capture test is indistinguishable in a
// summary from a passing one.

/// The tools the real capture tests drive, all provided by the dev shell.
const CAPTURE_PASS_TOOLS: &[&str] = &[
    "sway",
    "swaymsg",
    "grim",
    "wtype",
    "dbus-daemon",
    "selenium-webdriver-at-spi-run",
    "python3",
];

#[cfg(target_os = "linux")]
fn require_capture_tools(env: &TestEnv) {
    let missing: Vec<&str> = CAPTURE_PASS_TOOLS
        .iter()
        .copied()
        .filter(|tool| which_on_path(tool).is_none())
        .collect();
    let gtk = Command::new("python3")
        .args([
            "-c",
            "import gi; gi.require_version('Gtk', '4.0'); from gi.repository import Gtk",
        ])
        .reliable_output()
        .map(|output| output.status.success())
        .unwrap_or(false);
    env.log_child_line(
        "capture prerequisites",
        &format!("missing={missing:?} python-gtk4={gtk}"),
    );
    assert!(
        missing.is_empty() && gtk,
        "the capture-pass tests drive a real headless desktop and need {CAPTURE_PASS_TOOLS:?} \
         plus python3 with GTK 4 (PyGObject) on PATH; missing={missing:?} gtk4={gtk}. Run them \
         inside the Nix dev shell (`just test-rust-single <name>`); {}",
        env.failure_context()
    );
}

#[cfg(target_os = "linux")]
fn which_on_path(tool: &str) -> Option<PathBuf> {
    std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|dir| dir.join(tool))
            .find(|candidate| candidate.is_file())
    })
}

#[cfg(target_os = "linux")]
fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("repository root")
}

/// A real managed desktop session (headless sway, private D-Bus, AT-SPI
/// WebDriver), killed when dropped so a failing assertion does not leak a
/// compositor.
#[cfg(target_os = "linux")]
struct RealSession<'a> {
    env: &'a TestEnv,
    id: String,
    metadata_dir: PathBuf,
}

#[cfg(target_os = "linux")]
impl<'a> RealSession<'a> {
    fn start(env: &'a TestEnv, label: &str) -> Self {
        let metadata_dir = env._tmp.path().join(format!("metadata-{label}"));
        fs::create_dir_all(&metadata_dir).expect("metadata dir");
        let output = env
            .real_desktop_command()
            .args([
                "desktop",
                "session",
                "new",
                "--json",
                "--name",
                label,
                "--idle-timeout",
                "0",
            ])
            .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
            // An X11-pinned caller (an Xvfb wrapper exports exactly these)
            // must not leak its backend into the Wayland session: the
            // compositor would hand it to the fixture, which would then fail
            // to open a display at all.
            .env("GDK_BACKEND", "x11")
            .env("QT_QPA_PLATFORM", "xcb")
            .env_remove("AH_DESKTOP_REUSE_HOST_DISPLAY")
            .env_remove("AH_DESKTOP_REUSE_HOST_DBUS")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("SWAYSOCK")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AT_SPI_BUS_ADDRESS")
            .reliable_output()
            .expect("create a real managed desktop session");
        env.log_output(
            &format!("session-new-{label}"),
            &["desktop", "session", "new", "--json", "--name", label],
            &output,
        );
        env.assert_success(&format!("create real session {label}"), &output);
        let report: Value = serde_json::from_slice(&output.stdout).expect("session JSON");
        let id = report["id"].as_str().expect("session id").to_string();
        Self {
            env,
            id,
            metadata_dir,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = self.env.real_desktop_command();
        cmd.env("AH_DESKTOP_SESSION_METADATA_DIR", &self.metadata_dir)
            .env("GDK_BACKEND", "x11")
            .env("QT_QPA_PLATFORM", "xcb")
            .env_remove("WAYLAND_DISPLAY")
            .env_remove("DISPLAY")
            .env_remove("SWAYSOCK")
            .env_remove("DBUS_SESSION_BUS_ADDRESS")
            .env_remove("AT_SPI_BUS_ADDRESS");
        cmd
    }

    fn run(&self, label: &str, args: &[&str]) -> Output {
        let output = self
            .command()
            .args(args)
            .reliable_output()
            .unwrap_or_else(|err| panic!("spawn ah {}: {err}", args.join(" ")));
        self.env.log_output(label, args, &output);
        output
    }

    fn metadata(&self) -> DesktopSession {
        serde_json::from_slice(
            &fs::read(self.metadata_dir.join(format!("{}.json", self.id)))
                .expect("read session metadata"),
        )
        .expect("parse session metadata")
    }

    fn sway_ipc(&self) -> PathBuf {
        let display = PathBuf::from(self.metadata().display_handle);
        let runtime = display.parent().expect("session runtime dir");
        find_runtime_socket(runtime, "-ipc").expect("session sway IPC socket")
    }

    /// Titles of the windows sway currently maps, focused one first.
    fn window_titles(&self) -> Vec<(String, bool)> {
        let output = Command::new("swaymsg")
            .arg("-s")
            .arg(self.sway_ipc())
            .args(["-t", "get_tree", "--raw"])
            .reliable_output()
            .expect("swaymsg get_tree");
        let tree: Value = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        fn walk(node: &Value, out: &mut Vec<(String, bool)>) {
            if node.get("pid").and_then(Value::as_i64).is_some_and(|pid| pid > 0) {
                out.push((
                    node["name"].as_str().unwrap_or_default().to_string(),
                    node["focused"].as_bool().unwrap_or(false),
                ));
            }
            for key in ["nodes", "floating_nodes"] {
                for child in node.get(key).and_then(Value::as_array).into_iter().flatten() {
                    walk(child, out);
                }
            }
        }
        let mut out = Vec::new();
        walk(&tree, &mut out);
        out.sort_by_key(|(_, focused)| !focused);
        out
    }

    /// Launch the GTK fixture with its timer dialog off, and wait until its
    /// main window has focus. The launch itself must also see the fixture in
    /// the session's accessibility tree, so the fixture is reachable through
    /// the tree as well as through input.
    fn launch_fixture(&self) {
        let fixture = repo_root().join("fixtures/computer-use/gtk/fixture.py");
        let fixture = fixture.to_str().expect("fixture path utf8");
        let output = self.run(
            "launch-gtk-fixture",
            &[
                "desktop",
                "launch",
                "--json",
                "--session",
                &self.id,
                "--timeout",
                "30",
                "python3",
                fixture,
                "--no-timer-dialog",
            ],
        );
        self.env.assert_success("launch the GTK fixture", &output);
        let report: Value = serde_json::from_slice(&output.stdout).expect("launch JSON");
        assert!(
            report["data"]["warning"].is_null(),
            "the fixture must appear in the session's accessibility tree: {report} {}",
            self.env.failure_context()
        );
        let focused = wait_until(Duration::from_secs(30), || {
            self.window_titles()
                .first()
                .is_some_and(|(title, focused)| *focused && title == "Agent Harbor Test Fixture")
        });
        assert!(
            focused,
            "the fixture's main window never took focus; windows={:?} {}",
            self.window_titles(),
            self.env.failure_context()
        );
    }
}

#[cfg(target_os = "linux")]
impl Drop for RealSession<'_> {
    fn drop(&mut self) {
        let _ = self.command().args(["desktop", "session", "kill", &self.id]).reliable_output();
    }
}

/// Decode a PNG into RGBA rows and report its size and whether it holds more
/// than one color — checked here independently of the pass's own inspection.
#[cfg(target_os = "linux")]
fn png_size_and_variety(bytes: &[u8]) -> ((u32, u32), bool) {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().expect("decode capture header");
    let mut buffer = vec![0; reader.output_buffer_size().expect("buffer size")];
    let info = reader.next_frame(&mut buffer).expect("decode capture");
    let channels = info.color_type.samples();
    let pixels = &buffer[..info.buffer_size()];
    let first = &pixels[..channels];
    let varied = pixels.chunks(channels).any(|pixel| pixel != first);
    ((info.width, info.height), varied)
}

/// Capturing an application yields images plus the route to each screen.
///
/// The real fixture is walked through four routes from its main window:
/// none (the main window itself), `ctrl+p` (Settings), `ctrl+i` (About), and
/// `ctrl+i` then `Return` (About's default button, which opens Settings). The
/// pass must identify Settings as one screen reached two ways — from the
/// focused window sway reports, not from the route — and record both routes
/// under it; write one real, non-blank capture per screen, of that screen's
/// window, under `assets/captures/` in the content directory; and write the
/// same manifest it prints to `data/captures.json`. Fails if screens arrive
/// without provenance, leaving an agent unable to say which screen a mockup or
/// an annotation refers to.
///
/// @tag ah-cli
/// @tag computer-use
/// @spec specs/Computer-Use/Skills/Desktop-Automation.md
/// @spec specs/Design-First-Product-Development.md
#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn test_a_capture_pass_records_screens_with_their_navigation() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("test_a_capture_pass_records_screens_with_their_navigation");
    require_capture_tools(&env);
    let session = RealSession::start(&env, "capture-pass");
    session.launch_fixture();

    let plan_path = env._tmp.path().join("capture-plan.json");
    fs::write(
        &plan_path,
        serde_json::to_vec_pretty(&serde_json::json!({
            "reset": [{ "key": "Escape" }],
            "routes": [
                { "name": "home" },
                { "name": "settings-by-shortcut", "steps": [{ "key": "ctrl+p" }] },
                { "name": "about", "steps": [{ "key": "ctrl+i" }] },
                { "name": "settings-via-about", "steps": [{ "key": "ctrl+i" }, { "key": "Return" }] }
            ],
            "settleMs": 300
        }))
        .unwrap(),
    )
    .unwrap();
    let content_dir = env._tmp.path().join("workspace/.ah/feedback/task-1/fb-1");
    let started = Instant::now();
    let output = session.run(
        "capture-pass",
        &[
            "desktop",
            "capture-pass",
            "--json",
            "--session",
            &session.id,
            "--plan",
            plan_path.to_str().unwrap(),
            "--content-dir",
            content_dir.to_str().unwrap(),
        ],
    );
    env.log_child_line("capture-pass elapsed", &format!("{:?}", started.elapsed()));
    env.assert_success("capture pass over the GTK fixture", &output);
    let manifest: Value = serde_json::from_slice(&output.stdout).expect("manifest JSON");

    // Provenance: three screens, Settings reached by both of its routes.
    let screens = manifest["screens"].as_array().expect("screens");
    let summary: Vec<(String, Vec<String>)> = screens
        .iter()
        .map(|screen| {
            (
                screen["id"].as_str().unwrap().to_string(),
                screen["routes"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|route| route["name"].as_str().unwrap().to_string())
                    .collect(),
            )
        })
        .collect();
    env.log_child_line("captured screens", &format!("{summary:?}"));
    assert_eq!(
        summary,
        vec![
            (
                "agent-harbor-test-fixture".to_string(),
                vec!["home".to_string()]
            ),
            (
                "fixture-settings".to_string(),
                vec![
                    "settings-by-shortcut".to_string(),
                    "settings-via-about".to_string()
                ]
            ),
            ("about-fixture".to_string(), vec!["about".to_string()]),
        ],
        "each screen with every route that reached it; {}",
        env.failure_context()
    );
    let settings = &screens[1];
    assert_eq!(settings["title"], "Fixture Settings");
    assert_eq!(
        settings["routes"][1]["steps"],
        serde_json::json!([{ "key": "ctrl+i" }, { "key": "Return" }]),
        "the recorded route is the navigation that was taken"
    );
    assert_eq!(manifest["sessionId"], session.id.as_str());
    assert_eq!(manifest["startTitle"], "Agent Harbor Test Fixture");

    // Real captures, in the content-directory layout, one per screen, each of
    // its own window and none a single color.
    let mut digests = std::collections::HashSet::new();
    for screen in screens {
        let src = screen["src"].as_str().unwrap();
        assert!(src.starts_with("assets/captures/"), "src={src}");
        let bytes = fs::read(content_dir.join(src)).unwrap_or_else(|err| {
            panic!("capture {src} missing: {err}; {}", env.failure_context())
        });
        let (size, varied) = png_size_and_variety(&bytes);
        assert!(varied, "{src} is a single color; {}", env.failure_context());
        assert_eq!(
            size,
            (
                screen["width"].as_u64().unwrap() as u32,
                screen["height"].as_u64().unwrap() as u32
            )
        );
        assert!(digests.insert(screen["sha256"].as_str().unwrap().to_string()));
        let attachment: ah_rest_api_contract::FeedbackAttachment =
            serde_json::from_value(screen["attachment"].clone()).expect("a contract attachment");
        assert_eq!(attachment.src, src);
        let source: ah_rest_api_contract::SourceCapture =
            serde_json::from_value(screen["sourceCapture"].clone()).expect("a source capture");
        assert_eq!(
            (source.screen.as_str(), source.src.as_str()),
            (screen["id"].as_str().unwrap(), src)
        );
    }
    // A secondary screen is captured as its window, not as the whole display.
    let main = &screens[0];
    assert!(
        settings["width"].as_u64() < main["width"].as_u64()
            && settings["height"].as_u64() < main["height"].as_u64(),
        "the Settings capture must be its window ({}x{}), not the display ({}x{})",
        settings["width"],
        settings["height"],
        main["width"],
        main["height"]
    );
    let on_disk: Value = serde_json::from_slice(
        &fs::read(content_dir.join("data/captures.json")).expect("data/captures.json"),
    )
    .unwrap();
    assert_eq!(on_disk, manifest, "the printed manifest is the stored one");
}

/// On a platform or display configuration where capture cannot work, the
/// pass errors with the reason.
///
/// Three configurations, all through the real binary: a real headless session
/// with no application in it, whose compositor renders a uniformly black frame
/// (the very image an agent would take for a sparse UI); a session whose
/// Wayland compositor is gone; and a mock session, whose "screenshots" are 1x1
/// placeholders. Each must exit non-zero, name its reason in the JSON error
/// and on stderr, and leave the content directory without a single capture or
/// manifest. Fails if blank or black images are returned, which an agent will
/// mistake for a sparse UI.
///
/// @tag ah-cli
/// @tag computer-use
/// @spec specs/Computer-Use/Skills/Desktop-Automation.md
#[test]
#[serial_test::serial(env)]
#[cfg(target_os = "linux")]
fn test_capture_fails_loudly_rather_than_returning_blank_images() {
    let _env = env_snapshot::EnvSnapshot::take();
    let env = TestEnv::new("test_capture_fails_loudly_rather_than_returning_blank_images");
    require_capture_tools(&env);
    let plan_path = env._tmp.path().join("desktop-plan.json");
    fs::write(
        &plan_path,
        r#"{ "routes": [{ "name": "desktop", "screen": "desktop" }], "settleMs": 200 }"#,
    )
    .unwrap();

    // `phrase` is part of the reason's own message, which must reach both the
    // JSON report and stderr: a machine caller and a person both learn why.
    let assert_refused =
        |label: &str, output: &Output, content_dir: &Path, reason: &str, phrase: &str| {
            assert!(
                !output.status.success(),
                "{label}: the pass must fail; stdout={} {}",
                String::from_utf8_lossy(&output.stdout),
                env.failure_context()
            );
            let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
                panic!(
                    "{label}: JSON error report ({err}); {}",
                    env.failure_context()
                )
            });
            assert_eq!(report["reason"], reason, "{label}: report={report}");
            assert!(
                report["error"].as_str().unwrap_or_default().contains(phrase),
                "{label}: the report names the reason ({phrase}); report={report}"
            );
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                stderr.contains(phrase),
                "{label}: the reason must reach stderr too ({phrase}); stderr={stderr}"
            );
            let mut stored = Vec::new();
            let mut stack = vec![content_dir.to_path_buf()];
            while let Some(dir) = stack.pop() {
                for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                    if entry.path().is_dir() {
                        stack.push(entry.path());
                    } else {
                        stored.push(entry.path());
                    }
                }
            }
            assert!(
                stored.is_empty(),
                "{label}: nothing may be stored, found {stored:?}"
            );
        };

    // 1. A real display that renders nothing: the frame is one color.
    let session = RealSession::start(&env, "blank-display");
    let blank_dir = env._tmp.path().join("blank/content");
    let output = session.run(
        "capture-pass-blank-display",
        &[
            "desktop",
            "capture-pass",
            "--json",
            "--session",
            &session.id,
            "--plan",
            plan_path.to_str().unwrap(),
            "--content-dir",
            blank_dir.to_str().unwrap(),
        ],
    );
    assert_refused(
        "blank display",
        &output,
        &blank_dir,
        "blank-frame",
        "is a single color (#000000ff)",
    );
    drop(session);

    // 2. A session whose compositor is gone: its socket path names nothing.
    let (gone_id, mut gone_host) =
        env.register_real_desktop_session("gone-display", "http://127.0.0.1:9");
    let gone_socket = env._tmp.path().join("gone-runtime/wayland-1");
    let metadata_dir = env.write_desktop_metadata(
        &gone_id,
        "http://127.0.0.1:9",
        gone_socket.to_str().unwrap(),
        "unknown-dbus",
    );
    let gone_dir = env._tmp.path().join("gone/content");
    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "capture-pass",
            "--json",
            "--session",
            &gone_id,
            "--plan",
            plan_path.to_str().unwrap(),
            "--content-dir",
            gone_dir.to_str().unwrap(),
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .reliable_output()
        .expect("run the capture pass against a gone display");
    env.log_output(
        "capture-pass-gone-display",
        &["desktop", "capture-pass", &gone_id],
        &output,
    );
    assert_refused(
        "gone display",
        &output,
        &gone_dir,
        "display-gone",
        &format!("{} is gone", gone_socket.display()),
    );
    let _ = gone_host.kill();
    let _ = gone_host.wait();

    // 3. A mock session has no display to capture at all.
    let mock = env.output(
        "session-new-mock",
        &["desktop", "session", "new", "--idle-timeout", "0"],
    );
    env.assert_success("create mock session", &mock);
    let mock_id = String::from_utf8(mock.stdout).unwrap().trim().to_string();
    let mock_dir = env._tmp.path().join("mock/content");
    let output = env.output(
        "capture-pass-mock",
        &[
            "desktop",
            "capture-pass",
            "--json",
            "--session",
            &mock_id,
            "--plan",
            plan_path.to_str().unwrap(),
            "--content-dir",
            mock_dir.to_str().unwrap(),
        ],
    );
    assert_refused(
        "mock session",
        &output,
        &mock_dir,
        "no-display",
        "is a mock session",
    );
}

#[cfg(target_os = "linux")]
fn write_executable(path: &Path, contents: &str) {
    ah_test_process_tree::write_executable(path, contents)
        .unwrap_or_else(|err| panic!("write fake executable {} failed: {err}", path.display()));
}

#[cfg(target_os = "linux")]
fn install_fake_atspi_bus_query(fake_bin: &Path) {
    write_executable(
        &fake_bin.join("dbus-send"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\ndbus=%s\\natspi=%s\\n' \"$*\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${AT_SPI_BUS_ADDRESS-unset}\" >> \"$FAKE_DBUS_SEND_LOG\"\nif [ -n \"${FAKE_DBUS_SEND_FAIL_ONCE_FILE-}\" ] && [ ! -e \"$FAKE_DBUS_SEND_FAIL_ONCE_FILE\" ]; then\n  : > \"$FAKE_DBUS_SEND_FAIL_ONCE_FILE\"\n  printf 'transient org.a11y.Bus activation race\\n' >&2\n  exit 1\nfi\nprintf '   %s\\n' \"$FAKE_AT_SPI_BUS_ADDRESS\"\n",
    );
}

#[cfg(target_os = "linux")]
fn install_fake_managed_desktop_stack(fake_bin: &Path) {
    write_executable(
        &fake_bin.join("dbus-daemon"),
        r#"#!/usr/bin/env python3
import json, os, signal, socket, sys, time
address = next(arg.split('=', 1)[1] for arg in sys.argv[1:] if arg.startswith('--address='))
path = address.removeprefix('unix:path=')
sock = socket.socket(socket.AF_UNIX)
sock.bind(path)
with open(os.environ['FAKE_MANAGED_PROCESS_LOG'], 'a') as log:
    log.write(json.dumps({'kind': 'dbus', 'pid': os.getpid(), 'runtime': os.environ['XDG_RUNTIME_DIR'], 'socket': path}) + '\n')
def stop(_signum, _frame):
    sock.close()
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
while True:
    time.sleep(1)
"#,
    );
    write_executable(
        &fake_bin.join("sway"),
        r#"#!/usr/bin/env python3
import json, os, signal, socket, subprocess, sys, time
runtime = os.environ['XDG_RUNTIME_DIR']
wayland = os.path.join(runtime, 'wayland-0')
ipc = os.environ['SWAYSOCK']
sockets = []
for path in (wayland, ipc):
    sock = socket.socket(socket.AF_UNIX)
    sock.bind(path)
    sockets.append(sock)
with open(os.environ['FAKE_MANAGED_PROCESS_LOG'], 'a') as log:
    log.write(json.dumps({'kind': 'sway', 'pid': os.getpid(), 'runtime': runtime, 'socket': wayland, 'ipc': ipc}) + '\n')
def stop(_signum, _frame):
    for sock in sockets:
        sock.close()
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
while True:
    time.sleep(1)
"#,
    );
    write_executable(
        &fake_bin.join("selenium-webdriver-at-spi-run"),
        r#"#!/usr/bin/env python3
import json, os, signal, socket, subprocess, sys, time
runtime = os.environ['XDG_RUNTIME_DIR']
atspi_dir = os.path.join(runtime, 'at-spi')
os.makedirs(atspi_dir, mode=0o700, exist_ok=True)
atspi = os.path.join(atspi_dir, 'bus')
atspi_sock = socket.socket(socket.AF_UNIX)
atspi_sock.bind(atspi)
tcp_sock = socket.socket()
tcp_sock.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
tcp_sock.bind(('127.0.0.1', int(os.environ['FLASK_PORT'])))
tcp_sock.listen(1)
keeper = subprocess.Popen(['sleep', '2147483647'], start_new_session=True)
with open(os.environ['FAKE_MANAGED_PROCESS_LOG'], 'a') as log:
    log.write(json.dumps({'kind': 'webdriver', 'pid': os.getpid(), 'runtime': runtime, 'socket': atspi, 'wayland': os.environ.get('WAYLAND_DISPLAY'), 'dbus': os.environ.get('DBUS_SESSION_BUS_ADDRESS')}) + '\n')
    log.write(json.dumps({'kind': 'webdriver-keeper', 'pid': keeper.pid, 'runtime': runtime}) + '\n')
def stop(_signum, _frame):
    tcp_sock.close()
    atspi_sock.close()
    sys.exit(0)
signal.signal(signal.SIGTERM, stop)
while True:
    time.sleep(1)
"#,
    );
}

#[cfg(target_os = "linux")]
fn find_runtime_socket(runtime_dir: &Path, suffix: &str) -> Option<PathBuf> {
    fs::read_dir(runtime_dir).ok()?.flatten().find_map(|entry| {
        entry.file_name().to_string_lossy().ends_with(suffix).then(|| entry.path())
    })
}

#[cfg(target_os = "linux")]
fn with_automation_sessions_dir<T>(runtime_dir: &Path, f: impl FnOnce() -> T) -> T {
    let previous_sessions_dir = std::env::var_os("AH_AUTOMATION_SESSIONS_DIR");
    unsafe {
        std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", runtime_dir);
    }
    let result = f();
    match previous_sessions_dir {
        Some(value) => unsafe {
            std::env::set_var("AH_AUTOMATION_SESSIONS_DIR", value);
        },
        None => unsafe {
            std::env::remove_var("AH_AUTOMATION_SESSIONS_DIR");
        },
    }
    result
}

#[cfg(target_os = "linux")]
fn wait_until(timeout: Duration, mut condition: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    condition()
}

#[cfg(target_os = "linux")]
fn wait_for_process_info(pid: u32) -> Option<ah_automation_sessions::ProcessInfo> {
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        if let Ok(Some(info)) = ah_automation_sessions::read_process_info(pid) {
            return Some(info);
        }
        thread::sleep(Duration::from_millis(10));
    }
    ah_automation_sessions::read_process_info(pid).ok().flatten()
}

#[cfg(target_os = "linux")]
fn read_process_group(pid: u32) -> u32 {
    let path = format!("/proc/{pid}/stat");
    let content = fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {path}: {err}"));
    let close = content.rfind(')').unwrap_or_else(|| panic!("{path} missing ')'"));
    let fields: Vec<&str> = content[close + 1..].split_whitespace().collect();
    fields
        .get(2)
        .unwrap_or_else(|| panic!("{path} missing process group field"))
        .parse()
        .unwrap_or_else(|err| panic!("parse process group from {path}: {err}"))
}

#[cfg(target_os = "linux")]
fn read_first_stdout_line(child: &mut Child, env: &TestEnv) -> String {
    let stdout = child.stdout.take().expect("child stdout");
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap_or_else(|err| {
        panic!(
            "failed reading agent probe stdout; log={} error={err}",
            env.log_path.display()
        )
    });
    let line = line.trim().to_string();
    assert!(
        line.starts_with("d-"),
        "agent probe should print desktop session id, got {line:?}; log={}",
        env.log_path.display()
    );
    line
}

#[cfg(target_os = "linux")]
#[derive(Debug)]
struct HttpRequest {
    method: String,
    path: String,
    body: String,
}

#[cfg(target_os = "linux")]
struct StatusStallObservation {
    requests: Vec<HttpRequest>,
    peer_disconnected: bool,
}

#[cfg(target_os = "linux")]
struct FakeWebDriverServer<T> {
    cancelled: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<Result<T, String>>>,
    cancel_before_join: bool,
}

#[cfg(target_os = "linux")]
impl<T> FakeWebDriverServer<T> {
    fn new(
        cancelled: Arc<AtomicBool>,
        handle: thread::JoinHandle<Result<T, String>>,
        cancel_before_join: bool,
    ) -> Self {
        Self {
            cancelled,
            handle: Some(handle),
            cancel_before_join,
        }
    }

    fn join(mut self) -> thread::Result<Result<T, String>> {
        if self.cancel_before_join {
            self.cancelled.store(true, Ordering::Release);
        }
        self.handle.take().expect("fake server handle").join()
    }
}

#[cfg(target_os = "linux")]
impl<T> Drop for FakeWebDriverServer<T> {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(target_os = "linux")]
fn spawn_running_app_webdriver_server() -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let server_cancelled = Arc::clone(&cancelled);
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"ready":true,"message":"fake webdriver ready"}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"sessionId":"root-1","capabilities":{"app":"main"}}}"#,
        )?;
        requests.push(request);

        let root_source = r#"<desktop_frame name="main"><application name="Other"><label name="sole implementation agent"/></application><application name="Chromium"><frame name="Agent Harbor - Chromium"/></application></desktop_frame>"#;
        let root_body = serde_json::json!({"value": root_source}).to_string();
        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", &root_body)?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"element-6066-11e4-a52e-4f735466cecf":"running-app"}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"x":0,"y":0,"width":0,"height":0,"ah:processId":4242}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"sessionId":"scoped-1","capabilities":{"app":"Chromium"}}}"#,
        )?;
        requests.push(request);

        let scoped_source = r#"<application name="Chromium"><document_web name="Agent Harbor"><text name="sole implementation agent"/></document_web></application>"#;
        let scoped_body = serde_json::json!({"value": scoped_source}).to_string();
        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", &scoped_body)?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
        requests.push(request);

        Ok(requests)
    });
    (endpoint, FakeWebDriverServer::new(cancelled, handle, true))
}

#[cfg(target_os = "linux")]
fn spawn_tree_webdriver_server(
    app_name: &'static str,
) -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    spawn_tree_webdriver_server_with_source(format!(
        r#"<node role="desktop frame" name="main"><node role="application" name="{app_name}"/></node>"#
    ))
}

#[cfg(target_os = "linux")]
fn spawn_empty_tree_webdriver_server() -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    spawn_tree_webdriver_server_with_source(
        r#"<node role="desktop frame" name="main"/>"#.to_string(),
    )
}

#[cfg(target_os = "linux")]
fn spawn_tree_webdriver_server_with_source(
    source: String,
) -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let server_cancelled = Arc::clone(&cancelled);
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"ready":true,"message":"fake webdriver ready"}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"sessionId":"tree-1","capabilities":{"app":"Root"}}}"#,
        )?;
        requests.push(request);

        let body = serde_json::json!({ "value": source }).to_string();
        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", &body)?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
        requests.push(request);

        Ok(requests)
    });
    (endpoint, FakeWebDriverServer::new(cancelled, handle, true))
}

#[cfg(target_os = "linux")]
fn spawn_element_action_webdriver_server(
    expected_xpath: String,
    operations: impl IntoIterator<Item = &'static str> + Send + 'static,
) -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let server_cancelled = Arc::clone(&cancelled);
    let operations = operations.into_iter().collect::<Vec<_>>();
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        for operation in operations {
            let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
            write_http_response(
                &mut stream,
                "200 OK",
                r#"{"value":{"ready":true,"message":"fake webdriver ready"}}"#,
            )?;
            requests.push(request);

            let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
            write_http_response(
                &mut stream,
                "200 OK",
                r#"{"value":{"sessionId":"actions-1","capabilities":{"app":"Root"}}}"#,
            )?;
            requests.push(request);

            let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
            let find_body: Value = serde_json::from_str(&request.body)
                .map_err(|error| format!("parse find-element body: {error}"))?;
            let xpath_matches =
                find_body == serde_json::json!({"using": "xpath", "value": expected_xpath});
            if xpath_matches {
                write_http_response(
                    &mut stream,
                    "200 OK",
                    r#"{"value":{"element-6066-11e4-a52e-4f735466cecf":"-org-a11y-atspi-accessible-266"}}"#,
                )?;
            } else {
                write_http_response(
                    &mut stream,
                    "404 Not Found",
                    r#"{"value":{"error":"no such element","message":"strict XPath mismatch"}}"#,
                )?;
            }
            requests.push(request);

            if xpath_matches {
                let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
                if request.path.ends_with(&format!("/{operation}")) {
                    let response = if operation == "rect" {
                        r#"{"value":{"x":4,"y":5,"width":62,"height":38,"ah:windowX":40,"ah:windowY":200,"ah:processId":4242,"ah:windowName":"Fixture Window"}}"#
                    } else {
                        r#"{"value":null}"#
                    };
                    write_http_response(&mut stream, "200 OK", response)?;
                } else {
                    write_http_response(
                        &mut stream,
                        "404 Not Found",
                        r#"{"value":{"error":"unknown command","message":"strict action route mismatch"}}"#,
                    )?;
                }
                requests.push(request);
            }

            let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
            write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
            requests.push(request);
        }

        Ok(requests)
    });
    (endpoint, FakeWebDriverServer::new(cancelled, handle, true))
}

#[cfg(target_os = "linux")]
fn spawn_cleanup_stalling_webdriver_server() -> (String, FakeWebDriverServer<StatusStallObservation>)
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind stalled fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let server_cancelled = Arc::clone(&cancelled);
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"ready":true,"message":"fake webdriver ready"}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"sessionId":"actions-1","capabilities":{"app":"Root"}}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
        write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
        requests.push(request);

        let (stream, request) = accept_http_request(&listener, &server_cancelled)?;
        requests.push(request);
        let peer_disconnected = wait_for_http_peer_disconnect(&stream, &server_cancelled)?;
        Ok(StatusStallObservation {
            requests,
            peer_disconnected,
        })
    });
    (endpoint, FakeWebDriverServer::new(cancelled, handle, false))
}

#[cfg(target_os = "linux")]
fn wait_for_http_peer_disconnect(
    stream: &TcpStream,
    cancelled: &AtomicBool,
) -> Result<bool, String> {
    stream
        .set_nonblocking(true)
        .map_err(|error| format!("set stalled connection nonblocking: {error}"))?;
    let mut byte = [0_u8; 1];
    loop {
        match stream.peek(&mut byte) {
            Ok(0) => return Ok(true),
            Ok(_) => return Err("stalled HTTP peer sent an unexpected response body".to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if cancelled.load(Ordering::Acquire) {
                    return Ok(false);
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(format!("inspect stalled HTTP connection: {error}")),
        }
    }
}

#[cfg(target_os = "linux")]
fn request_routes(requests: &[HttpRequest]) -> Vec<String> {
    requests
        .iter()
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[cfg(target_os = "linux")]
fn assert_managed_pointer_call(
    env: &TestEnv,
    sway_log: &Path,
    wlrctl_log: &Path,
    sway_socket: &Path,
    runtime_dir: &Path,
    display_name: &str,
    expected_call: &str,
) {
    assert_managed_pointer_calls(
        env,
        sway_log,
        wlrctl_log,
        sway_socket,
        runtime_dir,
        display_name,
        &[expected_call],
    );
}

#[cfg(target_os = "linux")]
fn assert_managed_pointer_calls(
    env: &TestEnv,
    sway_log: &Path,
    wlrctl_log: &Path,
    sway_socket: &Path,
    runtime_dir: &Path,
    display_name: &str,
    expected_calls: &[&str],
) {
    let sway_calls = fs::read_to_string(sway_log).unwrap_or_else(|error| {
        panic!(
            "read swaymsg log {} failed: {error}; log={}",
            sway_log.display(),
            env.log_path.display()
        )
    });
    let expected_sway = format!("args=-s {} -t get_outputs", sway_socket.display());
    assert_eq!(
        sway_calls.lines().collect::<Vec<_>>(),
        vec![expected_sway.as_str(); expected_calls.len()],
        "managed pointer operations must inspect the exact target output; log={}",
        env.log_path.display()
    );

    let wlrctl_calls = fs::read_to_string(wlrctl_log).unwrap_or_else(|error| {
        panic!(
            "read wlrctl log {} failed: {error}; log={}",
            wlrctl_log.display(),
            env.log_path.display()
        )
    });
    let expected_wlrctl: Vec<String> = expected_calls
        .iter()
        .flat_map(|call| {
            [
                format!("args={call}"),
                format!("xdg={}", runtime_dir.display()),
                format!("wayland={display_name}"),
                "display=unset".to_string(),
            ]
        })
        .collect();
    assert_eq!(
        wlrctl_calls.lines().collect::<Vec<_>>(),
        expected_wlrctl.iter().map(String::as_str).collect::<Vec<_>>(),
        "managed pointer operations must use the session Wayland environment and exact protocol command; log={}",
        env.log_path.display()
    );
}

#[cfg(target_os = "linux")]
fn accept_http_request(
    listener: &TcpListener,
    cancelled: &AtomicBool,
) -> Result<(TcpStream, HttpRequest), String> {
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let request = read_http_request(&mut stream)?;
                return Ok((stream, request));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if cancelled.load(Ordering::Acquire) {
                    return Err(
                        "fake WebDriver cancelled while waiting for HTTP request".to_string()
                    );
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(format!("accept request: {error}")),
        }
    }
}

#[cfg(target_os = "linux")]
fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, String> {
    let mut reader = BufReader::new(stream);
    let mut first_line = String::new();
    reader
        .read_line(&mut first_line)
        .map_err(|error| format!("read request line: {error}"))?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_string();
    let path = parts.next().unwrap_or_default().to_string();

    let mut content_length = 0usize;
    loop {
        let mut line = String::new();
        reader
            .read_line(&mut line)
            .map_err(|error| format!("read header line: {error}"))?;
        if line == "\r\n" || line == "\n" || line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                content_length = value
                    .trim()
                    .parse()
                    .map_err(|error| format!("parse content length: {error}"))?;
            }
        }
    }

    let mut body = vec![0_u8; content_length];
    reader
        .read_exact(&mut body)
        .map_err(|error| format!("read request body: {error}"))?;
    Ok(HttpRequest {
        method,
        path,
        body: String::from_utf8(body).map_err(|error| format!("utf8 request body: {error}"))?,
    })
}

#[cfg(target_os = "linux")]
fn write_http_response(stream: &mut TcpStream, status: &str, body: &str) -> Result<(), String> {
    write!(
        stream,
        "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .map_err(|error| format!("write HTTP response: {error}"))
}
