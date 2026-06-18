// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

#![allow(clippy::disallowed_methods)] // tests write compact diagnostics and logs

use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TestEnv {
    _tmp: TempDir,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    ah_bin: PathBuf,
    log_path: PathBuf,
}

impl TestEnv {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let profiles_dir = tmp.path().join("profiles");
        let runtime_dir = tmp.path().join("runtime");
        fs::create_dir_all(&profiles_dir).expect("profiles dir");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("browser-instance");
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
            profiles_dir,
            runtime_dir,
            ah_bin: assert_cmd::cargo::cargo_bin("ah"),
            log_path,
        }
    }

    fn create_profile(&self, name: &str, origins: &[String]) -> PathBuf {
        let profile_dir = self.profiles_dir.join(name);
        fs::create_dir_all(profile_dir.join("browsers/chromium/Default")).expect("chromium dir");
        let now = Utc::now();
        let login_expectations: Vec<Value> = origins
            .iter()
            .map(|origin| {
                json!({
                    "origins": [origin],
                    "username": "tester@example.com"
                })
            })
            .collect();
        fs::write(
            profile_dir.join("metadata.json"),
            serde_json::to_string_pretty(&json!({
                "schemaVersion": 1,
                "profileName": name,
                "description": null,
                "createdAt": now.to_rfc3339(),
                "updatedAt": now.to_rfc3339(),
                "createdBy": ["ah-cli-test"],
                "loginExpectations": login_expectations
            }))
            .unwrap(),
        )
        .expect("metadata");
        profile_dir
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_BROWSER_DOCTOR_CANARY_MODE", "local")
            .env_remove("AH_BROWSER_INSTANCE");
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

    fn parse_json_stdout(&self, output: &Output) -> Value {
        serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!(
                "invalid JSON stdout ({err}); log={}\n{}",
                self.log_path.display(),
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }
}

impl Drop for TestEnv {
    fn drop(&mut self) {
        let _ = self.command().args(["browser", "instance", "kill", "--all"]).output();
    }
}

#[test]
fn e2e_browser_instance_lifecycle() {
    let env = TestEnv::new("e2e_browser_instance_lifecycle");
    env.create_profile("claude-main", &["https://claude.ai".to_string()]);

    let output = env.output(
        "new",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            "claude-main",
            "--idle-timeout",
            "0",
        ],
    );
    env.assert_success("new", &output);
    let instance_id = String::from_utf8(output.stdout).unwrap().trim().to_string();
    assert!(instance_id.starts_with("b-"));

    let registration = env.runtime_dir.join("browser-entities").join(format!("{instance_id}.json"));
    assert!(registration.exists(), "registration should exist after new");

    let list = env.output("list", &["browser", "instance", "list", "--json"]);
    env.assert_success("list", &list);
    let listed = env.parse_json_stdout(&list);
    assert!(
        listed["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == instance_id),
        "list should include {instance_id}: {listed}"
    );

    let info = env.output(
        "info",
        &["browser", "instance", "info", &instance_id, "--json"],
    );
    env.assert_success("info", &info);
    let info_json = env.parse_json_stdout(&info);
    assert_eq!(info_json["id"], instance_id);
    assert_eq!(info_json["profile"], "claude-main");
    assert_eq!(info_json["loaded_state"], "lifecycle-ready");

    let kill = env.output("kill", &["browser", "instance", "kill", &instance_id]);
    env.assert_success("kill", &kill);

    let list_after = env.output("list-after", &["browser", "instance", "list", "--json"]);
    env.assert_success("list-after", &list_after);
    let listed_after = env.parse_json_stdout(&list_after);
    assert!(
        !listed_after["instances"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == instance_id),
        "list should not include killed instance: {listed_after}"
    );
    assert!(
        !registration.exists(),
        "registration should disappear after kill"
    );
}

#[test]
fn e2e_browser_concurrent_profile_lock_rejected() {
    let env = TestEnv::new("e2e_browser_concurrent_profile_lock_rejected");
    env.create_profile("chatgpt-main", &["https://chatgpt.com".to_string()]);

    let mut first = env.command();
    first
        .args([
            "browser",
            "instance",
            "new",
            "--profile",
            "chatgpt-main",
            "--idle-timeout",
            "0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut second = env.command();
    second
        .args([
            "browser",
            "instance",
            "new",
            "--profile",
            "chatgpt-main",
            "--idle-timeout",
            "0",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let first_child = first.spawn().expect("spawn first");
    let second_child = second.spawn().expect("spawn second");
    let first_output = first_child.wait_with_output().expect("wait first");
    let second_output = second_child.wait_with_output().expect("wait second");
    env.log_output(
        "concurrent-first",
        &["browser", "instance", "new", "--profile", "chatgpt-main"],
        &first_output,
    );
    env.log_output(
        "concurrent-second",
        &["browser", "instance", "new", "--profile", "chatgpt-main"],
        &second_output,
    );

    let outputs = [&first_output, &second_output];
    let successes: Vec<&Output> =
        outputs.iter().copied().filter(|output| output.status.success()).collect();
    let tempfails: Vec<&Output> = outputs
        .iter()
        .copied()
        .filter(|output| output.status.code() == Some(75))
        .collect();
    assert_eq!(successes.len(), 1, "exactly one new should win");
    assert_eq!(tempfails.len(), 1, "exactly one new should exit 75");

    let winner_id = String::from_utf8_lossy(&successes[0].stdout).trim().to_string();
    assert!(winner_id.starts_with("b-"));
    let loser_stderr = String::from_utf8_lossy(&tempfails[0].stderr);
    assert!(
        loser_stderr.contains(&winner_id),
        "loser should print existing ID {winner_id}; stderr={loser_stderr}"
    );

    let kill = env.output("kill-winner", &["browser", "instance", "kill", &winner_id]);
    env.assert_success("kill winner", &kill);
}

#[test]
#[cfg(unix)]
fn e2e_browser_instance_start_shell_env_var() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new("e2e_browser_instance_start_shell_env_var");
    env.create_profile("gemini-main", &["https://gemini.google.com".to_string()]);
    let shell_script = env._tmp.path().join("shell-script.sh");
    let doctor_json = env._tmp.path().join("doctor.json");
    fs::write(
        &shell_script,
        format!(
            "#!/bin/sh\nset -eu\necho \"env=$AH_BROWSER_INSTANCE\"\n\"$AH_BIN\" browser doctor --json > '{}'\n",
            doctor_json.display()
        ),
    )
    .expect("shell script");
    fs::set_permissions(&shell_script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut cmd = env.command();
    cmd.args([
        "browser",
        "instance",
        "new",
        "--profile",
        "gemini-main",
        "--idle-timeout",
        "0",
        "--start-shell",
    ])
    .env("SHELL", &shell_script)
    .env("AH_BIN", &env.ah_bin);
    let output = cmd.output().expect("run start shell");
    env.log_output(
        "start-shell",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            "gemini-main",
            "--start-shell",
        ],
        &output,
    );
    env.assert_success("start shell", &output);

    let stdout = String::from_utf8(output.stdout).unwrap();
    assert!(stdout.contains("Active ah browser instance:"));
    let instance_id = stdout
        .lines()
        .find_map(|line| line.strip_prefix("env="))
        .expect("env line")
        .to_string();
    assert!(instance_id.starts_with("b-"));

    let doctor: Value =
        serde_json::from_str(&fs::read_to_string(&doctor_json).expect("doctor json")).unwrap();
    assert_eq!(doctor["instance_id"], instance_id);
    assert_eq!(doctor["ok"], true);

    let kill = env.output("kill", &["browser", "instance", "kill", &instance_id]);
    env.assert_success("kill", &kill);
}

#[test]
fn e2e_browser_doctor_passes_for_each_profile() {
    let env = TestEnv::new("e2e_browser_doctor_passes_for_each_profile");
    let server = LocalHttpServer::start();
    env.create_profile("claude-main", std::slice::from_ref(&server.url));
    env.create_profile("chatgpt-main", std::slice::from_ref(&server.url));

    for profile in ["claude-main", "chatgpt-main"] {
        let output = env.output(
            &format!("doctor-{profile}"),
            &[
                "browser",
                "doctor",
                "--profile",
                profile,
                "--service",
                &server.url,
                "--json",
            ],
        );
        env.assert_success(&format!("doctor {profile}"), &output);
        let report = env.parse_json_stdout(&output);
        assert_eq!(report["ok"], true);
        assert_check_passed(&report, "electron_launcher");
        assert_check_passed(&report, "profile_metadata");
        assert_check_passed(&report, "profile_bound_canary");
        assert_check_passed(&report, "service_entrypoint");
    }

    let health = env.output(
        "health",
        &[
            "health",
            "--json",
            "--skip-fs",
            "--supported-agents",
            "none",
            "--check-agent-credentials",
            "skip",
        ],
    );
    env.assert_success("health", &health);
    let health_json = env.parse_json_stdout(&health);
    let doctor_profiles = health_json["browser_doctor"]["profiles"]
        .as_array()
        .expect("browser_doctor profiles");
    assert_eq!(doctor_profiles.len(), 2);
    for profile_name in ["claude-main", "chatgpt-main"] {
        let report = doctor_profiles
            .iter()
            .find(|profile| profile["profile"] == profile_name)
            .unwrap_or_else(|| panic!("missing health browser_doctor report for {profile_name}"));
        assert_eq!(report["ok"], true, "health doctor should pass: {report}");
        assert_check_passed(report, "electron_launcher");
        assert_check_passed(report, "profile_metadata");
        assert_check_passed(report, "profile_bound_canary");
        assert_check_status(report, "service_entrypoint", "skipped");
    }
}

#[test]
#[cfg(unix)]
fn e2e_browser_instance_attach_handoff() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new("e2e_browser_instance_attach_handoff");
    env.create_profile("primary", &["https://claude.ai".to_string()]);
    env.create_profile("secondary", &["https://chatgpt.com".to_string()]);

    let first = env.output(
        "new-primary",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            "primary",
            "--idle-timeout",
            "0",
        ],
    );
    env.assert_success("new primary", &first);
    let first_id = String::from_utf8(first.stdout).unwrap().trim().to_string();

    let second = env.output(
        "new-secondary",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            "secondary",
            "--idle-timeout",
            "0",
        ],
    );
    env.assert_success("new secondary", &second);
    let second_id = String::from_utf8(second.stdout).unwrap().trim().to_string();

    let shell_script = env._tmp.path().join("attach-shell.sh");
    let doctor_json = env._tmp.path().join("attach-doctor.json");
    fs::write(
        &shell_script,
        format!(
            "#!/bin/sh\nset -eu\n\"$AH_BIN\" browser instance attach \"$TARGET_INSTANCE\"\n\"$AH_BIN\" browser doctor --json > '{}'\n",
            doctor_json.display()
        ),
    )
    .expect("attach script");
    fs::set_permissions(&shell_script, fs::Permissions::from_mode(0o755)).expect("chmod");

    let mut cmd = Command::new("/bin/sh");
    cmd.arg(&shell_script)
        .env("AGENT_BROWSER_PROFILES_DIR", &env.profiles_dir)
        .env("AH_AUTOMATION_SESSIONS_DIR", &env.runtime_dir)
        .env("AH_BROWSER_DOCTOR_CANARY_MODE", "local")
        .env("AH_BIN", &env.ah_bin)
        .env("TARGET_INSTANCE", &first_id)
        .env_remove("AH_BROWSER_INSTANCE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = cmd.output().expect("run attach shell");
    env.log_output("attach-shell", &["/bin/sh", "attach-shell.sh"], &output);
    env.assert_success("attach shell", &output);

    let doctor: Value =
        serde_json::from_str(&fs::read_to_string(&doctor_json).expect("doctor json")).unwrap();
    assert_eq!(doctor["instance_id"], first_id);
    assert_eq!(doctor["profile"], "primary");
    assert_eq!(doctor["ok"], true);

    let kill_first = env.output("kill-first", &["browser", "instance", "kill", &first_id]);
    env.assert_success("kill first", &kill_first);
    let kill_second = env.output("kill-second", &["browser", "instance", "kill", &second_id]);
    env.assert_success("kill second", &kill_second);
}

fn assert_check_passed(report: &Value, name: &str) {
    assert_check_status(report, name, "pass");
}

fn assert_check_status(report: &Value, name: &str, status: &str) {
    let checks = report["checks"].as_array().expect("checks");
    let check = checks
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("missing check {name}: {report}"));
    assert_eq!(
        check["status"], status,
        "check {name} should be {status}: {check}"
    );
}

struct LocalHttpServer {
    url: String,
}

impl LocalHttpServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind test server");
        let addr = listener.local_addr().expect("local addr");
        thread::spawn(move || {
            for stream in listener.incoming().take(32) {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut request_buf = [0_u8; 1024];
                let _ = stream.read(&mut request_buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
                let _ = stream.flush();
            }
        });
        Self {
            url: format!("http://{addr}"),
        }
    }
}
