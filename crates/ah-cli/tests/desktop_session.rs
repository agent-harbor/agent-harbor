// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)]
// tests write compact diagnostics and logs
// Every test in this file is `#[cfg(target_os = "linux")]` (desktop sessions —
// sway / wayvnc / at-spi — are Linux-only), so gate the whole file to Linux;
// otherwise its shared imports and helpers are unused on macOS.
#![cfg(target_os = "linux")]

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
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
            .env_remove("AH_DESKTOP_SESSION");
        cmd
    }

    fn real_desktop_command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env_remove("AH_DESKTOP_SESSION_BACKEND")
            .env_remove("AH_DESKTOP_SESSION");
        cmd
    }

    fn output(&self, label: &str, args: &[&str]) -> Output {
        let output = self
            .command()
            .args(args)
            .output()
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
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = self.command().args(["desktop", "session", "kill", "--all"]).output();
    }
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_session_attach_handoff() {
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
    let output = cmd.output().expect("run attach shell");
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
#[cfg(target_os = "linux")]
fn e2e_desktop_session_idle_reaped_at_default() {
    let env = TestEnv::new("e2e_desktop_session_idle_reaped_at_default");

    let mut cmd = env.command();
    cmd.env("AH_DESKTOP_TEST_DEFAULT_IDLE_TIMEOUT_SECS", "1");
    let output = cmd.args(["desktop", "session", "new"]).output().expect("session new");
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
#[cfg(target_os = "linux")]
fn e2e_desktop_session_agent_owned_not_reaped() {
    let env = TestEnv::new("e2e_desktop_session_agent_owned_not_reaped");

    let mut child = env.command();
    child
        .args([
            "agent",
            "start",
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

    let output = child.wait_with_output().expect("wait agent start probe");
    env.log_output(
        "agent-start-probe",
        &["agent", "start", "--agent", "acp", "--with-desktop"],
        &output,
    );
    env.assert_success("agent start probe", &output);
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_session_ancestor_walk_resolves() {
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

    let output = env.make_shell_command(&shell_script).output().expect("run ancestor shell");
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
#[cfg(target_os = "linux")]
fn e2e_desktop_lifecycle_host_detaches_from_invoking_shell_process_group() {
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

    let output = env.make_shell_command(&shell_script).output().expect("run detached shell");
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
#[cfg(target_os = "linux")]
fn e2e_desktop_lifecycle_host_reuses_existing_atspi_bus_for_webdriver() {
    let env = TestEnv::new("e2e_desktop_lifecycle_host_reuses_existing_atspi_bus_for_webdriver");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let webdriver_env_log = env._tmp.path().join("webdriver-env.log");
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
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/tmp/ah-test-existing-bus",
        )
        .output()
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

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", session_id])
        .output();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_lifecycle_registration_timeout_terminates_process_group() {
    let env = TestEnv::new("e2e_desktop_lifecycle_registration_timeout_terminates_process_group");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let webdriver_pid_file = env._tmp.path().join("webdriver.pid");
    write_executable(
        &fake_bin.join("selenium-webdriver-at-spi-run"),
        "#!/bin/sh\nset -eu\nprintf '%s\\n' \"$$\" > \"$FAKE_WEBDRIVER_PID_FILE\"\ntrap 'exit 0' TERM INT\nwhile :; do sleep 1; done\n",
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
        .env("AH_DESKTOP_SESSION_REGISTRATION_TIMEOUT_SECS", "1")
        .env("AH_DESKTOP_REUSE_HOST_DISPLAY", "1")
        .env("AH_DESKTOP_REUSE_HOST_DBUS", "1")
        .env("WAYLAND_DISPLAY", "wayland-test")
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            "unix:path=/tmp/ah-test-existing-bus",
        )
        .output()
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
        wait_until(Duration::from_secs(2), || webdriver_pid_file.exists()),
        "fake WebDriver should have been launched before timeout; log={}",
        env.log_path.display()
    );
    let webdriver_pid: u32 = fs::read_to_string(&webdriver_pid_file)
        .expect("read fake WebDriver pid")
        .trim()
        .parse()
        .expect("parse fake WebDriver pid");
    assert!(
        wait_until(Duration::from_secs(5), || read_process_info(webdriver_pid)
            .ok()
            .flatten()
            .is_none()),
        "registration timeout must terminate the lifecycle process group, including fake WebDriver pid {webdriver_pid}; log={}",
        env.log_path.display()
    );
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_json_timeout_exits_nonzero() {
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
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_real_session_spawns_with_session_metadata_env() {
    let env = TestEnv::new("e2e_desktop_launch_real_session_spawns_with_session_metadata_env");
    let (endpoint, server) = spawn_tree_webdriver_server("Fake App");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_log = env._tmp.path().join("launch-env.log");
    let fake_app = fake_bin.join("fake-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\nprintf 'pid=%s\\nargs=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\nxdg=%s\\n' \"$$\" \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${XDG_SESSION_TYPE-unset}\" > \"$FAKE_LAUNCH_LOG\"\nsleep 5\n",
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
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .output()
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
    assert_eq!(report["data"]["app_name"], "Fake App");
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
        launch_env.contains("xdg=wayland"),
        "launched app should receive Wayland session type; log={launch_env}"
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if let Some(pid) = report["data"]["pid"].as_u64() {
        let _ = Command::new("kill").arg(pid.to_string()).output();
    }
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_tree_timeout_succeeds_when_process_is_running() {
    let env = TestEnv::new("e2e_desktop_launch_tree_timeout_succeeds_when_process_is_running");
    let (endpoint, server) = spawn_empty_tree_webdriver_server();
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_log = env._tmp.path().join("launch-env.log");
    let fake_app = fake_bin.join("fake-long-running-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\nprintf 'pid=%s\\nargs=%s\\nwayland=%s\\ndisplay=%s\\n' \"$$\" \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" > \"$FAKE_LAUNCH_LOG\"\nsleep 5\n",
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
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .output()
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
    assert!(
        launch_env.contains("wayland=wayland-launch-timeout-test"),
        "fallback success must still launch inside the target desktop session; log={launch_env}"
    );

    let requests = server.join().expect("join fake WebDriver").expect("server ok");
    assert_eq!(requests.len(), 4, "unexpected requests: {requests:#?}");

    let _ = Command::new("kill").arg(pid.to_string()).output();
    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_launch_uses_sway_exec_for_managed_session() {
    let env = TestEnv::new("e2e_desktop_launch_uses_sway_exec_for_managed_session");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let launch_log = env._tmp.path().join("launch-env.log");
    let sway_log = env._tmp.path().join("launch-swaymsg.log");
    let fake_app = fake_bin.join("fake-app");
    write_executable(
        &fake_app,
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\nxdg=%s\\n' \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${XDG_SESSION_TYPE-unset}\" > \"$FAKE_LAUNCH_LOG\"\nsleep 5\n",
    );
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'swaysock=%s\\nargs=%s\\n' \"${SWAYSOCK-unset}\" \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\nif [ \"$*\" = '-t get_tree' ]; then\n  printf '{\"nodes\":[{\"type\":\"output\",\"nodes\":[{\"type\":\"workspace\",\"nodes\":[{\"type\":\"con\",\"name\":\"Agent Harbor\",\"app_id\":\"fake-app\",\"pid\":123,\"focused\":true,\"visible\":true,\"nodes\":[]}]}]}]}'\n  exit 0\nfi\nif [ \"${1-}\" = exec ]; then\n  shift\n  sh -c \"$1\" >/dev/null 2>&1 &\nfi\nprintf '[{\"success\":true}]\\n'\n",
    );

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
        ])
        .env("AH_DESKTOP_SESSION_METADATA_DIR", &metadata_dir)
        .env("FAKE_LAUNCH_LOG", &launch_log)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("WAYLAND_DISPLAY", "host-wayland")
        .env("DISPLAY", ":42")
        .env("DBUS_SESSION_BUS_ADDRESS", "host-dbus")
        .output()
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
    assert_eq!(report["data"]["app_name"], "Agent Harbor");
    assert_eq!(report["data"]["app_id"], "fake-app");
    assert_eq!(report["data"]["app_role"], "application");

    assert!(
        wait_until(Duration::from_secs(2), || launch_log.exists()),
        "fake app should be started through swaymsg; log={}",
        env.log_path.display()
    );
    let launch_env = fs::read_to_string(&launch_log).expect("launch env log");
    let sway_calls = fs::read_to_string(&sway_log).expect("swaymsg log");
    assert!(
        sway_calls.contains(&format!("swaysock={}", sway_socket.display())),
        "desktop launch should target the managed sway IPC socket; log={sway_calls}"
    );
    assert!(
        sway_calls.contains("args=exec env -u DISPLAY -u NO_AT_BRIDGE -u GTK_A11Y"),
        "desktop launch should use swaymsg exec with explicit env; log={sway_calls}"
    );
    assert!(
        sway_calls.contains("'value with spaces'"),
        "desktop launch should shell-quote application arguments passed through sway; log={sway_calls}"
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

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if let Some(pid) = report["data"]["pid"].as_u64() {
        let _ = Command::new("kill").arg(pid.to_string()).output();
    }
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_falls_back_to_sway_ipc_for_managed_session() {
    let env = TestEnv::new("e2e_desktop_click_falls_back_to_sway_ipc_for_managed_session");
    let (endpoint, server) = spawn_actions_failing_webdriver_server();
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":3,\"devices\":[{\"identifier\":\"fake-keyboard\"}]}]\\n' ;;\nesac\n",
    );

    let (session_id, mut session_host) = env.register_real_desktop_session("sway-click", &endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");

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
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
        .expect("run desktop click");
    env.log_output(
        "desktop-click-sway-fallback",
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

    let requests = server.join().expect("join fake WebDriver").unwrap_or_else(|error| {
        panic!(
            "fake WebDriver failed: {error}; log={}",
            env.log_path.display()
        )
    });
    assert_eq!(
        request_routes(&requests),
        [
            "GET /status",
            "POST /session",
            "POST /session/actions-1/actions",
            "DELETE /session/actions-1",
        ],
        "desktop click should complete the Appium action attempt before sway fallback; log={}",
        env.log_path.display()
    );
    assert_sway_left_click(&env, &sway_log, &sway_socket, 12, 34);

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_falls_back_promptly_when_appium_status_stalls() {
    let env = TestEnv::new("e2e_desktop_click_falls_back_promptly_when_appium_status_stalls");
    let (endpoint, server) = spawn_status_stalling_webdriver_server();
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":3,\"devices\":[{\"identifier\":\"fake-keyboard\"}]}]\\n' ;;\nesac\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-click-stalled-appium", &endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");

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
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
        .expect("run desktop click with stalled Appium");
    env.log_output(
        "desktop-click-stalled-appium-fallback",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop click stalled Appium fallback", &output);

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
        ["GET /status"],
        "click should probe Appium once before falling back; log={}",
        env.log_path.display()
    );
    assert!(
        observation.peer_disconnected,
        "the bounded Appium attempt should cancel the stalled HTTP request; log={}",
        env.log_path.display()
    );
    assert_sway_left_click(&env, &sway_log, &sway_socket, 56, 78);

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_does_not_drop_modifiers_during_sway_fallback() {
    let env = TestEnv::new("e2e_desktop_click_does_not_drop_modifiers_during_sway_fallback");
    let (endpoint, server) = spawn_actions_failing_webdriver_server();
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":3,\"devices\":[{\"identifier\":\"fake-keyboard\"}]}]\\n' ;;\nesac\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-click-modifiers", &endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");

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
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
        .expect("run desktop click with modifiers");
    env.log_output(
        "desktop-click-modifiers-no-sway-fallback",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop click modifier error report", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "click output should be JSON ({error}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], false);
    assert_eq!(report["error"]["source"], "appium");

    let requests = server.join().expect("join fake WebDriver").unwrap_or_else(|error| {
        panic!(
            "fake WebDriver failed: {error}; log={}",
            env.log_path.display()
        )
    });
    assert_eq!(
        request_routes(&requests),
        [
            "GET /status",
            "POST /session",
            "POST /session/actions-1/actions",
            "DELETE /session/actions-1",
        ],
        "modified click should still attempt Appium; log={}",
        env.log_path.display()
    );
    assert_sway_preflight_only(&env, &sway_log, &sway_socket);

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_does_not_fall_back_after_success_when_appium_cleanup_stalls() {
    let env = TestEnv::new(
        "e2e_desktop_click_does_not_fall_back_after_success_when_appium_cleanup_stalls",
    );
    let (endpoint, server) = spawn_cleanup_stalling_webdriver_server();
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":3,\"devices\":[{\"identifier\":\"fake-keyboard\"}]}]\\n' ;;\nesac\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-click-cleanup-stall", &endpoint);
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");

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
            "90",
            "91",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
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
    assert_sway_preflight_only(&env, &sway_log, &sway_socket);

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_click_reports_no_input_capable_sway_seat() {
    let env = TestEnv::new("e2e_desktop_click_reports_no_input_capable_sway_seat");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let sway_log = env._tmp.path().join("swaymsg.log");
    write_executable(
        &fake_bin.join("swaymsg"),
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":0,\"devices\":[]}]\\n' ;;\nesac\n",
    );

    let (session_id, mut session_host) =
        env.register_real_desktop_session("sway-no-input", "http://127.0.0.1:9");
    let sway_socket = env.runtime_dir.join(format!("ah-cu-{}-test-ipc", session_host.id()));
    fs::write(&sway_socket, "").expect("fake sway socket marker");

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
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
        .expect("run desktop click");
    env.log_output(
        "desktop-click-no-input-seat",
        &["desktop", "click", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop click no input seat", &output);

    let report: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "click output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&output.stdout)
        )
    });
    assert_eq!(report["success"], false);
    let message = report["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("no input-capable seat"),
        "unexpected error message: {message}"
    );

    let key_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "key",
            "--json",
            "--session",
            &session_id,
            "ctrl+l",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
        .expect("run desktop key");
    env.log_output(
        "desktop-key-no-input-seat",
        &["desktop", "key", "--json", "--session", &session_id],
        &key_output,
    );
    env.assert_success("desktop key no input seat", &key_output);
    let key_report: Value = serde_json::from_slice(&key_output.stdout).unwrap_or_else(|err| {
        panic!(
            "key output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&key_output.stdout)
        )
    });
    assert_eq!(key_report["success"], false);
    let key_message = key_report["error"]["message"].as_str().unwrap_or_default();
    assert!(
        key_message.contains("no input-capable seat"),
        "unexpected key error message: {key_message}"
    );

    let type_output = env
        .real_desktop_command()
        .args([
            "desktop",
            "type",
            "--json",
            "--session",
            &session_id,
            "hello",
        ])
        .env("PATH", &path)
        .env("XDG_RUNTIME_DIR", &env.runtime_dir)
        .env("FAKE_SWAYMSG_LOG", &sway_log)
        .output()
        .expect("run desktop type");
    env.log_output(
        "desktop-type-no-input-seat",
        &["desktop", "type", "--json", "--session", &session_id],
        &type_output,
    );
    env.assert_success("desktop type no input seat", &type_output);
    let type_report: Value = serde_json::from_slice(&type_output.stdout).unwrap_or_else(|err| {
        panic!(
            "type output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&type_output.stdout)
        )
    });
    assert_eq!(type_report["success"], false);
    let type_message = type_report["error"]["message"].as_str().unwrap_or_default();
    assert!(
        type_message.contains("no input-capable seat"),
        "unexpected type error message: {type_message}"
    );

    let sway_calls = fs::read_to_string(&sway_log).expect("swaymsg log");
    assert!(
        sway_calls.contains("-t get_seats"),
        "preflight should inspect sway seats; log={sway_calls}"
    );
    assert!(
        !sway_calls.contains("cursor press"),
        "preflight failure should not synthesize a cursor press; log={sway_calls}"
    );

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_key_and_type_fall_back_to_wtype_with_session_environment() {
    let env = TestEnv::new("e2e_desktop_key_and_type_fall_back_to_wtype_with_session_environment");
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
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\n' \"$*\" >> \"$FAKE_SWAYMSG_LOG\"\ncase \" $* \" in\n  *' -t get_seats '*) printf '[{\"name\":\"seat0\",\"capabilities\":3,\"devices\":[{\"name\":\"keyboard\"}]}]\\n' ;;\nesac\n",
    );

    let (key_endpoint, key_server) = spawn_actions_failing_webdriver_server_for_attempts(2);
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
        .output()
        .expect("run desktop key");
    env.log_output(
        "desktop-key-wtype-fallback",
        &["desktop", "key", "--json", "--session", &session_id],
        &key_output,
    );
    env.assert_success("desktop key wtype fallback", &key_output);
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
        .output()
        .expect("run desktop type");
    env.log_output(
        "desktop-type-wtype-fallback",
        &["desktop", "type", "--json", "--session", &session_id],
        &type_output,
    );
    env.assert_success("desktop type wtype fallback", &type_output);
    let type_report: Value = serde_json::from_slice(&type_output.stdout).unwrap_or_else(|err| {
        panic!(
            "type output should be JSON ({err}); log={}\nstdout:\n{}",
            env.log_path.display(),
            String::from_utf8_lossy(&type_output.stdout)
        )
    });
    assert_eq!(type_report["success"], true);
    let key_requests = key_server
        .join()
        .expect("join fake key/type WebDriver")
        .expect("key/type server ok");
    assert_eq!(
        key_requests
            .iter()
            .filter(
                |request| request.method == "POST" && request.path == "/session/actions-1/actions"
            )
            .count(),
        2,
        "desktop key and type should both try Appium actions before wtype fallback: {key_requests:#?}"
    );

    let wtype_calls = fs::read_to_string(&wtype_log).expect("wtype log");
    assert!(
        wtype_calls.contains("args=-M ctrl -k s -m ctrl"),
        "key fallback should translate ctrl+s for wtype; log={wtype_calls}"
    );
    assert!(
        wtype_calls.contains("args=-- hello webui"),
        "type fallback should pass text after --; log={wtype_calls}"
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

    let _ = env
        .real_desktop_command()
        .args(["desktop", "session", "kill", &session_id])
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_screenshot_falls_back_to_ffmpeg_when_grim_fails() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new("e2e_desktop_screenshot_falls_back_to_ffmpeg_when_grim_fails");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let capture_log = env._tmp.path().join("capture-tools.log");

    let grim = fake_bin.join("grim");
    fs::write(
        &grim,
        "#!/bin/sh\nset -eu\nprintf 'grim:%s\\n' \"$*\" >> \"$FAKE_CAPTURE_LOG\"\nexit 9\n",
    )
    .expect("fake grim");
    let mut grim_perms = fs::metadata(&grim).expect("grim metadata").permissions();
    grim_perms.set_mode(0o755);
    fs::set_permissions(&grim, grim_perms).expect("grim permissions");

    let ffmpeg = fake_bin.join("ffmpeg");
    fs::write(
        &ffmpeg,
        "#!/bin/sh\nset -eu\nprintf 'ffmpeg:%s\\n' \"$*\" >> \"$FAKE_CAPTURE_LOG\"\nout=''\nfor arg in \"$@\"; do out=\"$arg\"; done\nif [ -z \"$out\" ]; then exit 66; fi\nmkdir -p \"$(dirname \"$out\")\"\nprintf 'fake png data' > \"$out\"\n",
    )
    .expect("fake ffmpeg");
    let mut ffmpeg_perms = fs::metadata(&ffmpeg).expect("ffmpeg metadata").permissions();
    ffmpeg_perms.set_mode(0o755);
    fs::set_permissions(&ffmpeg, ffmpeg_perms).expect("ffmpeg permissions");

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
        .output()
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
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_screenshot_uses_session_metadata_environment() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new("e2e_desktop_screenshot_uses_session_metadata_environment");
    let fake_bin = env._tmp.path().join("fake-bin");
    fs::create_dir_all(&fake_bin).expect("fake bin dir");
    let capture_log = env._tmp.path().join("capture-env.log");

    let grim = fake_bin.join("grim");
    fs::write(
        &grim,
        "#!/bin/sh\nset -eu\nprintf 'args=%s\\nwayland=%s\\ndisplay=%s\\ndbus=%s\\nxdg=%s\\n' \"$*\" \"${WAYLAND_DISPLAY-unset}\" \"${DISPLAY-unset}\" \"${DBUS_SESSION_BUS_ADDRESS-unset}\" \"${XDG_SESSION_TYPE-unset}\" >> \"$FAKE_CAPTURE_LOG\"\nout=''\nfor arg in \"$@\"; do out=\"$arg\"; done\nprintf 'fake png data' > \"$out\"\n",
    )
    .expect("fake grim");
    let mut grim_perms = fs::metadata(&grim).expect("grim metadata").permissions();
    grim_perms.set_mode(0o755);
    fs::set_permissions(&grim, grim_perms).expect("grim permissions");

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
        .output()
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
        .output();
    if session_host.try_wait().expect("query fake host").is_none() {
        let _ = session_host.kill();
    }
    let _ = session_host.wait();
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_desktop_doctor_reports_packaged_linux_webdriver_runtime() {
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
        .output()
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

#[cfg(target_os = "linux")]
fn write_executable(path: &Path, contents: &str) {
    use std::os::unix::fs::PermissionsExt;

    fs::write(path, contents)
        .unwrap_or_else(|err| panic!("write fake executable {} failed: {err}", path.display()));
    let mut permissions = fs::metadata(path)
        .unwrap_or_else(|err| panic!("metadata for {} failed: {err}", path.display()))
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(path, permissions)
        .unwrap_or_else(|err| panic!("chmod fake executable {} failed: {err}", path.display()));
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
fn spawn_actions_failing_webdriver_server() -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    spawn_actions_failing_webdriver_server_for_attempts(1)
}

#[cfg(target_os = "linux")]
fn spawn_actions_failing_webdriver_server_for_attempts(
    attempts: usize,
) -> (String, FakeWebDriverServer<Vec<HttpRequest>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let server_cancelled = Arc::clone(&cancelled);
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();

        for _ in 0..attempts {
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
            write_http_response(
                &mut stream,
                "500 Internal Server Error",
                r#"{"value":{"error":"unknown error","message":"actions only work with nested kwin, or with the parent kwin pid passed in to KWIN_PID manually!"}}"#,
            )?;
            requests.push(request);

            let (mut stream, request) = accept_http_request(&listener, &server_cancelled)?;
            write_http_response(&mut stream, "200 OK", r#"{"value":null}"#)?;
            requests.push(request);
        }

        Ok(requests)
    });
    (endpoint, FakeWebDriverServer::new(cancelled, handle, true))
}

#[cfg(target_os = "linux")]
fn spawn_status_stalling_webdriver_server() -> (String, FakeWebDriverServer<StatusStallObservation>)
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind stalled fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let cancelled = Arc::new(AtomicBool::new(false));
    let server_cancelled = Arc::clone(&cancelled);
    let handle = thread::spawn(move || {
        let (stream, request) = accept_http_request(&listener, &server_cancelled)?;
        let peer_disconnected = wait_for_http_peer_disconnect(&stream, &server_cancelled)?;
        Ok(StatusStallObservation {
            requests: vec![request],
            peer_disconnected,
        })
    });
    (endpoint, FakeWebDriverServer::new(cancelled, handle, false))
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
fn assert_sway_left_click(env: &TestEnv, sway_log: &Path, sway_socket: &Path, x: i64, y: i64) {
    let sway_calls = fs::read_to_string(sway_log).unwrap_or_else(|error| {
        panic!(
            "read swaymsg log {} failed: {error}; log={}",
            sway_log.display(),
            env.log_path.display()
        )
    });
    let socket = sway_socket.display();
    let expected = [
        format!("args=-s {socket} -t get_seats"),
        format!("args=-s {socket} seat seat0 cursor set {x} {y}"),
        format!("args=-s {socket} seat seat0 cursor press button1"),
        format!("args=-s {socket} seat seat0 cursor release button1"),
    ];
    assert_eq!(
        sway_calls.lines().collect::<Vec<_>>(),
        expected.iter().map(String::as_str).collect::<Vec<_>>(),
        "sway fallback should inspect the target seat and synthesize exactly one left click; log={}",
        env.log_path.display()
    );
}

#[cfg(target_os = "linux")]
fn assert_sway_preflight_only(env: &TestEnv, sway_log: &Path, sway_socket: &Path) {
    let sway_calls = fs::read_to_string(sway_log).unwrap_or_else(|error| {
        panic!(
            "read swaymsg log {} failed: {error}; log={}",
            sway_log.display(),
            env.log_path.display()
        )
    });
    assert_eq!(
        sway_calls.lines().collect::<Vec<_>>(),
        [format!("args=-s {} -t get_seats", sway_socket.display())],
        "sway should perform preflight without injecting pointer input; log={}",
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
