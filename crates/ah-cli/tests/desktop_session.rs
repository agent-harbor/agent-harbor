// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // tests write compact diagnostics and logs

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;
use tempfile::TempDir;

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TestEnv {
    _tmp: TempDir,
    runtime_dir: PathBuf,
    ah_bin: PathBuf,
    log_path: PathBuf,
}

impl TestEnv {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let runtime_dir = tmp.path().join("runtime");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");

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
            ah_bin: assert_cmd::cargo::cargo_bin("ah"),
            log_path,
        }
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_DESKTOP_SESSION_BACKEND", "mock")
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
