// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // tests write compact diagnostics and logs

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ah_automation_sessions::{EntityKind, NewEntity, Registry, read_process_info};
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

    fn real_desktop_command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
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
fn e2e_desktop_launch_real_session_uses_webdriver_session_create() {
    let env = TestEnv::new("e2e_desktop_launch_real_session_uses_webdriver_session_create");
    let (endpoint, server) = spawn_launch_webdriver_server();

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

    let output = env
        .real_desktop_command()
        .args([
            "desktop",
            "launch",
            "--json",
            "--session",
            &session_id,
            "/tmp/nonexistent fake app",
            "--",
            "--flag",
            "value with spaces",
        ])
        .output()
        .expect("run desktop launch");
    env.log_output(
        "launch-real-webdriver",
        &["desktop", "launch", "--json", "--session", &session_id],
        &output,
    );
    env.assert_success("desktop launch through WebDriver", &output);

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

    let requests = server.join().expect("join fake WebDriver").expect("server ok");
    assert_eq!(requests.len(), 2, "unexpected requests: {requests:#?}");
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, "/status");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/session");
    let create_body: Value = serde_json::from_str(&requests[1].body).expect("create body JSON");
    let command_line = create_body
        .pointer("/capabilities/alwaysMatch/appium:app")
        .and_then(Value::as_str)
        .expect("appium app command line");
    let words = shell_words::split(command_line).expect("split command line");
    assert_eq!(
        words,
        vec![
            "/tmp/nonexistent fake app".to_string(),
            "--flag".to_string(),
            "value with spaces".to_string()
        ],
        "desktop launch should submit the command and args to WebDriver, not spawn locally"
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
fn spawn_launch_webdriver_server() -> (String, thread::JoinHandle<Result<Vec<HttpRequest>, String>>)
{
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind fake WebDriver");
    listener.set_nonblocking(true).expect("set nonblocking");
    let endpoint = format!("http://{}", listener.local_addr().expect("local addr"));
    let handle = thread::spawn(move || {
        let mut requests = Vec::new();
        let timeout = Duration::from_secs(5);

        let (mut stream, request) = accept_http_request(&listener, timeout)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"ready":true,"message":"fake webdriver ready"}}"#,
        )?;
        requests.push(request);

        let (mut stream, request) = accept_http_request(&listener, timeout)?;
        write_http_response(
            &mut stream,
            "200 OK",
            r#"{"value":{"sessionId":"launched-1","capabilities":{"app":"Fake App"}}}"#,
        )?;
        requests.push(request);

        Ok(requests)
    });
    (endpoint, handle)
}

#[cfg(target_os = "linux")]
fn accept_http_request(
    listener: &TcpListener,
    timeout: Duration,
) -> Result<(TcpStream, HttpRequest), String> {
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let request = read_http_request(&mut stream)?;
                return Ok((stream, request));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("timed out waiting for HTTP request".to_string());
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
