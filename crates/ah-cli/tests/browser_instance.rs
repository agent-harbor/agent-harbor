// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]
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
            .env("AH_BROWSER_SCRIPT_BACKEND", "local")
            .env_remove("AH_BROWSER_INSTANCE");
        cmd
    }

    fn output(&self, label: &str, args: &[&str]) -> Output {
        self.output_env(label, args, &[])
    }

    fn output_env(&self, label: &str, args: &[&str], envs: &[(&str, &str)]) -> Output {
        let mut command = self.command();
        command.args(args);
        for (key, value) in envs {
            command.env(key, value);
        }
        let output = command
            .output()
            .unwrap_or_else(|err| panic!("spawn ah {}: {err}", args.join(" ")));
        self.log_output(label, args, &output);
        output
    }

    fn output_with_stdin(&self, label: &str, args: &[&str], stdin: &str) -> Output {
        self.output_with_stdin_env(label, args, stdin, &[])
    }

    fn output_with_stdin_env(
        &self,
        label: &str,
        args: &[&str],
        stdin: &str,
        envs: &[(&str, &str)],
    ) -> Output {
        let mut command = self.command();
        command
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        for (key, value) in envs {
            command.env(key, value);
        }
        let mut child = command
            .spawn()
            .unwrap_or_else(|err| panic!("spawn ah {}: {err}", args.join(" ")));
        child
            .stdin
            .as_mut()
            .expect("stdin pipe")
            .write_all(stdin.as_bytes())
            .expect("write stdin");
        let output = child.wait_with_output().expect("wait ah");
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
fn e2e_browser_new_named_profile_auto_creates_profile() {
    let env = TestEnv::new("e2e_browser_new_named_profile_auto_creates_profile");

    let output = env.output(
        "new-auto-profile",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            "fresh-profile",
            "--idle-timeout",
            "0",
        ],
    );
    env.assert_success("new auto profile", &output);
    let instance_id = String::from_utf8(output.stdout).unwrap().trim().to_string();
    assert!(instance_id.starts_with("b-"));

    let profile_dir = env.profiles_dir.join("fresh-profile");
    let metadata_path = profile_dir.join("metadata.json");
    assert!(
        metadata_path.is_file(),
        "new browser instance should create profile metadata at {}",
        metadata_path.display()
    );
    assert!(
        profile_dir.join("browsers/chromium/Default").is_dir(),
        "new browser instance should create a Chromium profile directory"
    );
    let metadata: Value =
        serde_json::from_slice(&fs::read(&metadata_path).expect("read profile metadata"))
            .expect("profile metadata json");
    assert_eq!(metadata["profileName"], "fresh-profile");
    assert_eq!(metadata["createdBy"][0], "ah-browser");

    let kill = env.output(
        "kill-auto-profile",
        &["browser", "instance", "kill", &instance_id],
    );
    env.assert_success("kill auto profile", &kill);
}

#[test]
#[cfg(target_os = "linux")]
fn e2e_browser_lifecycle_host_detaches_from_invoking_shell_process_group() {
    let env = TestEnv::new("e2e_browser_lifecycle_host_detaches_from_invoking_shell_process_group");
    env.create_profile("detached-main", &["https://example.test".to_string()]);

    let shell_script = env._tmp.path().join("detached-browser.sh");
    let shell_pgrp_file = env._tmp.path().join("shell-pgrp.txt");
    let instance_file = env._tmp.path().join("instance.txt");
    fs::write(
        &shell_script,
        format!(
            "#!/bin/sh\nset -eu\nawk '{{print $5}}' /proc/$$/stat > '{}'\n\"$AH_BIN\" browser instance new --profile detached-main --idle-timeout 0 > '{}'\n",
            shell_pgrp_file.display(),
            instance_file.display(),
        ),
    )
    .expect("shell script");

    let mut command = Command::new("/bin/sh");
    command
        .arg(&shell_script)
        .env("AH_BIN", &env.ah_bin)
        .env("AGENT_BROWSER_PROFILES_DIR", &env.profiles_dir)
        .env("AH_AUTOMATION_SESSIONS_DIR", &env.runtime_dir)
        .env("AH_BROWSER_DOCTOR_CANARY_MODE", "local")
        .env("AH_BROWSER_SCRIPT_BACKEND", "local")
        .env_remove("AH_BROWSER_INSTANCE")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let output = command.output().expect("run detached browser shell");
    env.log_output(
        "detached-shell",
        &["/bin/sh", "detached-browser.sh"],
        &output,
    );
    env.assert_success("detached shell", &output);

    let instance_id = fs::read_to_string(&instance_file).expect("instance file").trim().to_string();
    let shell_pgrp: u32 = fs::read_to_string(&shell_pgrp_file)
        .expect("shell pgrp")
        .trim()
        .parse()
        .expect("parse shell pgrp");
    let registration_path =
        env.runtime_dir.join("browser-entities").join(format!("{instance_id}.json"));
    let registration: Value =
        serde_json::from_slice(&fs::read(&registration_path).expect("registration")).unwrap();
    let host_pid = registration["pid"].as_u64().expect("host pid") as u32;
    let host_pgrp = read_process_group(host_pid);

    assert_ne!(
        host_pgrp,
        shell_pgrp,
        "browser lifecycle host must not inherit the invoking shell process group; log={}",
        env.log_path.display()
    );
    assert_eq!(
        host_pgrp, host_pid,
        "process_group(0) should make the browser lifecycle host the leader of its own group"
    );

    let kill = env.output(
        "kill-detached",
        &["browser", "instance", "kill", &instance_id],
    );
    env.assert_success("kill detached", &kill);
}

#[test]
fn e2e_browser_instance_kill_all_json_reports_summary() {
    let env = TestEnv::new("e2e_browser_instance_kill_all_json_reports_summary");

    let empty = env.output(
        "kill-all-json-empty",
        &["browser", "instance", "kill", "--all", "--json"],
    );
    env.assert_success("kill all json empty", &empty);
    let empty_report = env.parse_json_stdout(&empty);
    assert_eq!(empty_report["killed"], json!([]));
    assert_eq!(empty_report["missing"], json!([]));

    env.create_profile("chatgpt-main", &["https://chatgpt.com".to_string()]);
    let new = env.output(
        "new-for-global-json-kill",
        &[
            "browser",
            "instance",
            "new",
            "--profile",
            "chatgpt-main",
            "--idle-timeout",
            "0",
        ],
    );
    env.assert_success("new for global json kill", &new);
    let instance_id = String::from_utf8(new.stdout).unwrap().trim().to_string();

    let global = env.output(
        "kill-all-global-json",
        &["--json", "browser", "instance", "kill", "--all"],
    );
    env.assert_success("kill all global json", &global);
    let global_report = env.parse_json_stdout(&global);
    assert_eq!(global_report["killed"], json!([instance_id]));
    assert_eq!(global_report["missing"], json!([]));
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
fn e2e_browser_concurrent_new_commands_do_not_corrupt_profile_lock() {
    let env = TestEnv::new("e2e_browser_concurrent_new_commands_do_not_corrupt_profile_lock");
    env.create_profile("chatgpt-main", &["https://chatgpt.com".to_string()]);

    let mut eval = env.command();
    eval.args([
        "browser",
        "eval",
        "--json",
        "--new",
        "--profile",
        "chatgpt-main",
        "--url",
        "about:blank",
        "--js",
        "1 + 1",
    ])
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());

    let mut network = env.command();
    network
        .args([
            "browser",
            "network",
            "--json",
            "--new",
            "--profile",
            "chatgpt-main",
            "--url",
            "about:blank",
            "--duration",
            "1",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let eval_child = eval.spawn().expect("spawn eval");
    let network_child = network.spawn().expect("spawn network");
    let eval_output = eval_child.wait_with_output().expect("wait eval");
    let network_output = network_child.wait_with_output().expect("wait network");

    env.log_output(
        "concurrent-eval",
        &["browser", "eval", "--new", "--profile", "chatgpt-main"],
        &eval_output,
    );
    env.log_output(
        "concurrent-network",
        &["browser", "network", "--new", "--profile", "chatgpt-main"],
        &network_output,
    );

    for output in [&eval_output, &network_output] {
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            !stderr.contains("updating profile lock")
                && !stderr.contains(".ah-browser.lock")
                && !stderr.contains("No such file or directory"),
            "concurrent browser commands must not corrupt profile lock files; stderr={stderr}"
        );
        assert!(
            output.status.success() || output.status.code() == Some(75),
            "concurrent browser command should either run or report tempfail; status={:?}, stderr={stderr}",
            output.status.code()
        );
    }

    let kill = env.output(
        "kill-all-after-concurrent-new-commands",
        &["browser", "instance", "kill", "--all"],
    );
    env.assert_success("kill all", &kill);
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
fn e2e_browser_doctor_reports_missing_built_app_for_bare_electron() {
    use std::os::unix::fs::PermissionsExt;

    let env = TestEnv::new("e2e_browser_doctor_reports_missing_built_app_for_bare_electron");
    env.create_profile("default", &["https://example.test".to_string()]);
    let checkout = env._tmp.path().join("checkout");
    fs::create_dir_all(checkout.join("electron-app")).expect("electron-app dir");
    let fake_electron =
        checkout.join("node_modules").join("electron").join("dist").join("electron");
    fs::create_dir_all(fake_electron.parent().unwrap()).expect("fake electron parent");
    fs::write(&fake_electron, "#!/bin/sh\nexit 99\n").expect("fake electron");
    let mut perms = fs::metadata(&fake_electron).expect("fake electron metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_electron, perms).expect("chmod fake electron");

    let mut command = env.command();
    command
        .current_dir(&checkout)
        .env("AH_BROWSER_DOCTOR_CANARY_MODE", "electron")
        .env("AH_ELECTRON_PATH", &fake_electron)
        .args(["browser", "doctor", "--json"]);
    let output = command.output().expect("run browser doctor");
    env.log_output(
        "doctor-missing-built-app",
        &["browser", "doctor", "--json"],
        &output,
    );

    assert_eq!(
        output.status.code(),
        Some(2),
        "browser doctor should fail without a built Electron app; log={}",
        env.log_path.display()
    );
    let report = env.parse_json_stdout(&output);
    assert_eq!(report["ok"], false, "doctor report should fail: {report}");
    assert_check_passed(&report, "profile_metadata");
    let electron_check = doctor_check(&report, "electron_launcher");
    assert_eq!(
        electron_check["status"], "fail",
        "bare Electron should fail launcher resolution: {electron_check}"
    );
    let message = electron_check["message"].as_str().expect("check message");
    assert!(
        message.contains("Resolved bare Electron binary"),
        "launcher failure should explain the bare Electron problem: {message}"
    );
    assert!(
        message.contains("electron-app/dist-electron/index.js"),
        "launcher failure should identify the missing built app entry: {message}"
    );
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

#[test]
fn e2e_browser_run_script_inline_returns_value() {
    let env = TestEnv::new("e2e_browser_run_script_inline_returns_value");
    env.create_profile("default", &["https://example.test".to_string()]);

    let output = env.output_with_stdin(
        "run-script-inline",
        &["browser", "run-script", "--profile", "default", "--json"],
        r#"return { answer: 42, profile: browser.profile.name };"#,
    );
    env.assert_success("run-script inline", &output);
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "ok");
    assert_eq!(envelope["command"], "run-script");
    assert_eq!(envelope["result"]["payload"]["answer"], 42);
    assert_eq!(envelope["result"]["payload"]["profile"], "default");
    assert!(envelope["instance_id"].as_str().unwrap().starts_with("b-"));
}

#[test]
fn e2e_browser_run_script_artifact_manifest() {
    let env = TestEnv::new("e2e_browser_run_script_artifact_manifest");
    env.create_profile("default", &["https://example.test".to_string()]);
    let output_dir = env._tmp.path().join("artifacts");
    let page = data_url(
        "<!doctype html><title>Artifacts</title><body data-ah-page-height=\"1200\"><main>ok</main></body>",
    );

    let script = format!(
        r#"
await browser.artifact("note.txt", "hello", "text/plain");
await browser.artifact("data.json", JSON.stringify({{ ok: true }}), "application/json");
await browser.goto({page});
await browser.screenshot("shot.png", {{ fullPage: true }});
return "done";
"#,
        page = serde_json::to_string(&page).unwrap()
    );
    let output = env.output_with_stdin(
        "run-script-artifacts",
        &[
            "browser",
            "run-script",
            "--profile",
            "default",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--json",
        ],
        &script,
    );
    env.assert_success("run-script artifacts", &output);
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["result"]["payload"], "done");
    let artifacts = envelope["artifacts"].as_array().expect("artifacts");
    assert_eq!(artifacts.len(), 3, "artifact manifest: {artifacts:?}");
    assert_artifact(&output_dir, artifacts, "note.txt", "text/plain");
    assert_artifact(&output_dir, artifacts, "data.json", "application/json");
    assert_artifact(&output_dir, artifacts, "shot.png", "image/png");
}

#[test]
fn e2e_browser_run_script_console_events_teed() {
    let env = TestEnv::new("e2e_browser_run_script_console_events_teed");
    env.create_profile("default", &["https://example.test".to_string()]);
    let page = data_url(
        r#"<!doctype html><title>Events</title><script>throw new Error("page exploded")</script>"#,
    );
    let script = format!(
        r#"
console.warn("first warning");
await browser.goto({page});
return "ok";
"#,
        page = serde_json::to_string(&page).unwrap()
    );
    let output = env.output_with_stdin(
        "run-script-events",
        &["browser", "run-script", "--profile", "default", "--json"],
        &script,
    );
    env.assert_success("run-script events", &output);
    let envelope = env.parse_json_stdout(&output);
    let events = envelope["events"].as_array().expect("events");
    assert!(
        events.len() >= 2,
        "expected console and pageerror events: {events:?}"
    );
    assert_eq!(events[0]["type"], "console");
    assert_eq!(events[0]["level"], "warn");
    assert_eq!(events[0]["text"], "first warning");
    assert_eq!(events[1]["type"], "pageerror");
    assert!(
        events[1]["text"].as_str().unwrap().contains("page exploded"),
        "pageerror event should preserve message: {}",
        events[1]
    );
}

#[test]
fn e2e_browser_screenshot_full_page() {
    let env = TestEnv::new("e2e_browser_screenshot_full_page");
    env.create_profile("default", &["https://example.test".to_string()]);
    let output_file = env._tmp.path().join("full-page.png");
    let page = data_url(
        r#"<!doctype html><title>Full Page</title><body data-ah-page-height="1800"><main style="height:1800px">tall</main></body>"#,
    );

    let output = env.output(
        "screenshot-full-page",
        &[
            "browser",
            "screenshot",
            "--profile",
            "default",
            "--url",
            &page,
            "--output",
            output_file.to_str().unwrap(),
            "--full-page",
            "--json",
        ],
    );
    env.assert_success("screenshot full page", &output);
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["result"]["full_page"], true);
    assert!(
        envelope["result"]["height"].as_u64().unwrap() > 900,
        "full-page screenshot should exceed viewport height: {envelope}"
    );
    let png = fs::read(&output_file).expect("screenshot png");
    let (_, height) = png_dimensions(&png);
    assert!(height > 900, "PNG height should exceed viewport");
    #[cfg(unix)]
    assert_png_has_visible_pixels(&png);
}

#[test]
fn e2e_browser_dom_accessibility_snapshot() {
    let env = TestEnv::new("e2e_browser_dom_accessibility_snapshot");
    env.create_profile("default", &["https://example.test".to_string()]);
    let page = data_url(
        r#"<!doctype html><title>AX</title><body><header aria-label="Top Bar"></header><main aria-label="Usage Main"><h1>Usage</h1><button>Refresh</button></main></body>"#,
    );

    let output = env.output(
        "dom-accessibility",
        &[
            "browser",
            "dom",
            "--profile",
            "default",
            "--url",
            &page,
            "--accessibility",
            "--json",
        ],
    );
    env.assert_success("dom accessibility", &output);
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["result"]["kind"], "accessibility");
    let tree = &envelope["result"]["value"];
    assert_eq!(tree["role"], "WebArea");
    assert!(
        contains_accessibility_node(tree, "main", "Usage Main"),
        "accessibility tree should include named main landmark: {tree}"
    );
}

#[test]
#[cfg(unix)]
fn e2e_browser_dom_silent_electron_returns_timeout_envelope() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let env = TestEnv::new("e2e_browser_dom_silent_electron_returns_timeout_envelope");
    env.create_profile("default", &["https://example.test".to_string()]);
    let fake_electron = env._tmp.path().join("silent-electron");
    fs::write(
        &fake_electron,
        "#!/bin/sh\ntrap 'exit 0' TERM INT\nsleep 60\n",
    )
    .expect("write fake electron");
    let mut perms = fs::metadata(&fake_electron).expect("fake metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_electron, perms).expect("chmod fake electron");

    let started = Instant::now();
    let mut command = env.command();
    command
        .env_remove("AH_BROWSER_SCRIPT_BACKEND")
        .env("AH_ELECTRON_PATH", &fake_electron)
        // Avoid launching a real nested compositor; the fake Electron never
        // talks to the display server.
        .env("WAYLAND_DISPLAY", "ah-test-wayland")
        .args([
            "browser",
            "dom",
            "--profile",
            "default",
            "--url",
            "data:text/html,<main>never-read</main>",
            "--timeout",
            "5",
            "--json",
        ]);
    let output = command.output().expect("run browser dom with fake electron");
    env.log_output(
        "silent-electron-timeout",
        &[
            "browser",
            "dom",
            "--profile",
            "default",
            "--url",
            "data:text/html,<main>never-read</main>",
            "--timeout",
            "5",
            "--json",
        ],
        &output,
    );
    let elapsed = started.elapsed();

    assert_eq!(
        output.status.code(),
        Some(124),
        "silent Electron should return a typed error; log={} elapsed={elapsed:?}",
        env.log_path.display()
    );
    assert!(
        elapsed < Duration::from_secs(15),
        "browser command should respect its own timeout; log={} elapsed={elapsed:?}",
        env.log_path.display()
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "error");
    assert_eq!(envelope["error"]["code"], "TIMEOUT");
    assert!(
        envelope["error"]["message"]
            .as_str()
            .unwrap()
            .contains("browser script exceeded 5s timeout"),
        "timeout should identify the browser script deadline: {envelope}"
    );
}

#[test]
#[cfg(unix)]
fn e2e_browser_dom_missing_text_preserves_typed_timeout_error() {
    use std::os::unix::fs::PermissionsExt;
    use std::time::{Duration, Instant};

    let env = TestEnv::new("e2e_browser_dom_missing_text_preserves_typed_timeout_error");
    env.create_profile("default", &["https://example.test".to_string()]);
    let fake_electron = env._tmp.path().join("typed-wait-electron");
    fs::write(
        &fake_electron,
        r#"#!/bin/sh
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'

IFS= read -r open_request || exit 10
case "$open_request" in
  *'"method":"sessionOpen"'*) ;;
  *) exit 11 ;;
esac
case "$open_request" in
  *'"timeout":5000'*) ;;
  *) exit 12 ;;
esac
open_id="$(printf '%s\n' "$open_request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
test -n "$open_id" || exit 13
printf '{"jsonrpc":"2.0","id":%s,"result":"missing-text-instance"}\n' "$open_id"

IFS= read -r eval_request || exit 14
case "$eval_request" in
  *'"method":"sessionEvalScript"'*) ;;
  *) exit 15 ;;
esac
case "$eval_request" in
  *'browser.waitForText'*'Missing Tasks Target'*) ;;
  *) exit 16 ;;
esac
case "$eval_request" in
  *'"timeoutMs":5000'*) ;;
  *) exit 17 ;;
esac
eval_id="$(printf '%s\n' "$eval_request" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
test -n "$eval_id" || exit 18

# Return just beyond the script deadline. The CLI's transport must remain open
# during its existing grace period to receive Electron's typed wait error.
sleep 5.25
printf '{"jsonrpc":"2.0","id":%s,"result":{"result":null,"artifacts":[],"events":[],"error":{"code":"SELECTOR_NOT_FOUND","message":"text not found before timeout: Missing Tasks Target"}}}\n' "$eval_id"
IFS= read -r _shutdown_request || true
"#,
    )
    .expect("write typed wait Electron fixture");
    let mut perms = fs::metadata(&fake_electron).expect("fake metadata").permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&fake_electron, perms).expect("chmod fake electron");

    let args = [
        "browser",
        "dom",
        "--profile",
        "default",
        "--url",
        "data:text/html,<main>Available text</main>",
        "--wait-for",
        "text=Missing Tasks Target",
        "--timeout",
        "5",
        "--json",
    ];
    let started = Instant::now();
    let mut command = env.command();
    command
        .env_remove("AH_BROWSER_SCRIPT_BACKEND")
        .env("AH_ELECTRON_PATH", &fake_electron)
        // The RPC fixture does not use the display server.
        .env("WAYLAND_DISPLAY", "ah-test-wayland")
        .args(args);
    let output = command.output().expect("run browser dom with missing text");
    let elapsed = started.elapsed();
    env.log_output("missing-text-timeout", &args, &output);

    assert_eq!(
        output.status.code(),
        Some(1),
        "a timed-out selector wait should use the typed script-error exit; log={} elapsed={elapsed:?}",
        env.log_path.display()
    );
    assert!(
        elapsed >= Duration::from_secs(5) && elapsed < Duration::from_secs(10),
        "browser command should finish at its timeout plus bounded transport grace; log={} elapsed={elapsed:?}",
        env.log_path.display()
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "error");
    assert_eq!(envelope["exit_code"], 1);
    assert_eq!(envelope["error"]["code"], "SELECTOR_NOT_FOUND");
    assert_eq!(
        envelope["error"]["message"],
        "text not found before timeout: Missing Tasks Target"
    );
}

#[test]
fn e2e_browser_eval_returns_serialised_value() {
    let env = TestEnv::new("e2e_browser_eval_returns_serialised_value");
    env.create_profile("default", &["https://example.test".to_string()]);
    let page = data_url(r#"<!doctype html><title>Eval Title</title><body><h1>Quota</h1></body>"#);

    let output = env.output(
        "eval-json",
        &[
            "browser",
            "eval",
            "--profile",
            "default",
            "--url",
            &page,
            "--js",
            r#"({ title: document.title, heading: document.querySelector("h1").textContent })"#,
            "--json",
        ],
    );
    env.assert_success("eval json", &output);
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["result"]["kind"], "json");
    assert_eq!(envelope["result"]["value"]["title"], "Eval Title");
    assert_eq!(envelope["result"]["payload"]["value"]["heading"], "Quota");
}

#[test]
fn e2e_browser_eval_new_profile_startup_is_bounded() {
    use std::time::{Duration, Instant};

    let env = TestEnv::new("e2e_browser_eval_new_profile_startup_is_bounded");
    env.create_profile("fresh", &["https://example.test".to_string()]);
    let page = data_url(r#"<!doctype html><title>Fresh Eval</title><body><h1>Ready</h1></body>"#);

    let started = Instant::now();
    let output = env.output(
        "eval-new-profile",
        &[
            "browser",
            "eval",
            "--new",
            "--profile",
            "fresh",
            "--url",
            &page,
            "--js",
            r#"() => ({ title: document.title, heading: document.querySelector("h1").textContent })"#,
            "--timeout",
            "5",
            "--json",
        ],
    );
    let elapsed = started.elapsed();

    env.assert_success("eval new profile", &output);
    assert!(
        elapsed < Duration::from_secs(15),
        "fresh browser eval should be bounded by the command timeout; log={} elapsed={elapsed:?}",
        env.log_path.display()
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["result"]["value"]["title"], "Fresh Eval");
    assert_eq!(envelope["result"]["value"]["heading"], "Ready");
}

#[test]
fn e2e_browser_eval_expression_allows_nested_arrow_callbacks() {
    let env = TestEnv::new("e2e_browser_eval_expression_allows_nested_arrow_callbacks");
    env.create_profile("default", &["https://example.test".to_string()]);
    let page = data_url(r#"<!doctype html><title>Nested Arrow</title><body><h1>Quota</h1></body>"#);

    let output = env.output(
        "eval-nested-arrow-callback",
        &[
            "browser",
            "eval",
            "--profile",
            "default",
            "--url",
            &page,
            "--js",
            r#"({ title: document.title, doubled: [1, 2, 3].map(value => value * 2) })"#,
            "--json",
        ],
    );
    env.assert_success("eval nested arrow callback", &output);
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["result"]["kind"], "json");
    assert_eq!(envelope["result"]["value"]["title"], "Nested Arrow");
    assert_eq!(envelope["result"]["value"]["doubled"], json!([2, 4, 6]));
}

#[test]
fn e2e_browser_run_script_dom_selector_error_is_typed() {
    let env = TestEnv::new("e2e_browser_run_script_dom_selector_error_is_typed");
    env.create_profile("default", &["https://example.test".to_string()]);
    let page =
        data_url(r#"<!doctype html><title>Selector</title><body><main>Present</main></body>"#);
    let script = format!(
        r##"
await browser.goto({page});
await browser.dom({{ html: true, selector: "#missing" }});
"##,
        page = serde_json::to_string(&page).unwrap()
    );

    let output = env.output_with_stdin(
        "run-script-selector-error",
        &["browser", "run-script", "--profile", "default", "--json"],
        &script,
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "missing selector should fail with typed script error"
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "error");
    assert_eq!(envelope["error"]["code"], "SELECTOR_NOT_FOUND");
    assert!(
        envelope["error"]["message"].as_str().unwrap().contains("#missing"),
        "selector error should include selector: {}",
        envelope["error"]
    );
}

#[test]
fn e2e_browser_network_capture_with_filter() {
    let env = TestEnv::new("e2e_browser_network_capture_with_filter");
    env.create_profile("default", &["https://example.test".to_string()]);
    let server = NetworkFixtureServer::start();

    let output = env.output(
        "network-filter",
        &[
            "browser",
            "network",
            "--profile",
            "default",
            "--url",
            &server.url("/"),
            "--filter",
            "keep",
            "--duration",
            "0",
            "--json",
        ],
    );
    env.assert_success("network filter", &output);
    let envelope = env.parse_json_stdout(&output);
    let entries = envelope["result"]["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "filtered entries: {entries:?}");
    assert!(
        entries[0]["url"].as_str().unwrap().contains("keep"),
        "only matching request should remain: {}",
        entries[0]
    );
}

#[test]
fn e2e_browser_run_script_artifact_cap_enforced() {
    let env = TestEnv::new("e2e_browser_run_script_artifact_cap_enforced");
    env.create_profile("default", &["https://example.test".to_string()]);

    let output = env.output_with_stdin(
        "artifact-cap",
        &["browser", "run-script", "--profile", "default", "--json"],
        r#"await browser.artifact("too-big.bin", Buffer.alloc(5 * 1024 * 1024 + 1), "application/octet-stream");"#,
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "artifact cap should fail with typed script error"
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "error");
    assert_eq!(envelope["error"]["code"], "INTERNAL");
    assert!(
        envelope["error"]["message"].as_str().unwrap().contains("5 MiB cap"),
        "cap error should be explicit: {}",
        envelope["error"]
    );
}

#[test]
fn e2e_browser_run_script_memory_cap_enforced() {
    let env = TestEnv::new("e2e_browser_run_script_memory_cap_enforced");
    env.create_profile("default", &["https://example.test".to_string()]);

    let output = env.output_with_stdin_env(
        "memory-cap",
        &["browser", "run-script", "--profile", "default", "--json"],
        r#"
const chunks = [];
for (let i = 0; i < 160; i += 1) {
  const bytes = new Uint8Array(1024 * 1024);
  for (let j = 0; j < bytes.length; j += 4096) {
    bytes[j] = i;
  }
  chunks.push(bytes);
}
globalThis.__ahMemoryCapChunks = chunks;
return chunks.length;
"#,
        &[("AH_BROWSER_MEMORY_CAP_BYTES", "134217728")],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "memory cap should fail with typed script error"
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "error");
    assert_eq!(envelope["error"]["code"], "INTERNAL");
    assert!(
        envelope["error"]["message"].as_str().unwrap().contains("RSS cap"),
        "memory cap error should be explicit: {}",
        envelope["error"]
    );
}

#[test]
fn e2e_usage_claude_adapter_returns_window() {
    let env = TestEnv::new("e2e_usage_claude_adapter_returns_window");
    env.create_profile("default", &["https://claude.ai".to_string()]);
    let server = UsageFixtureServer::start(UsageFixtureMode::Normal);
    let script_path = env._tmp.path().join("claude-adapter-test.ts");
    fs::write(
        &script_path,
        "return await ahBrowserUsage.getUsageInfo();\n",
    )
    .expect("usage script");
    let output_dir = env._tmp.path().join("usage-artifacts");

    let output = env.output_env(
        "claude-usage",
        &[
            "browser",
            "run-script",
            script_path.to_str().unwrap(),
            "--profile",
            "default",
            "--service",
            "claude",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--json",
        ],
        &[("AH_BROWSER_USAGE_BASE_URL", server.base_url.as_str())],
    );
    env.assert_success("claude usage", &output);
    let envelope = env.parse_json_stdout(&output);
    let usage = &envelope["result"]["payload"];
    assert_eq!(usage["provider"], "claude");
    let used = usage["messages_used"].as_u64().expect("messages_used");
    let limit = usage["messages_limit"].as_u64().expect("messages_limit");
    assert_eq!(used, 12);
    assert!(
        used <= limit,
        "usage count should be bounded by fixture limit: {usage}"
    );
    assert!(usage["window_seconds"].as_u64().unwrap() > 0);
    assert_eq!(usage["model_breakdown"][0]["model"], "session");
    // AL9: one window per meter, never summed or merged. The top level is
    // the first meter alone (12 of 45 over 5 hours), not the sum of all
    // three meters over the longest window.
    assert_eq!(limit, 45, "{usage}");
    assert_eq!(usage["window_seconds"], 18_000, "{usage}");
    assert_eq!(
        usage["window_reset_at"], "2026-06-19T12:00:00.000Z",
        "{usage}"
    );
    let windows = usage["windows"].as_array().expect("one window per meter");
    let summary: Vec<(String, u64, u64, u64, String)> = windows
        .iter()
        .map(|window| {
            (
                window["scope"].as_str().expect("scope").to_string(),
                window["messages_used"].as_u64().expect("used"),
                window["messages_limit"].as_u64().expect("limit"),
                window["window_seconds"].as_u64().expect("seconds"),
                window["window_reset_at"].as_str().expect("reset").to_string(),
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            (
                "".to_string(),
                12,
                45,
                18_000,
                "2026-06-19T12:00:00.000Z".to_string()
            ),
            (
                "".to_string(),
                300,
                1000,
                604_800,
                "2026-06-22T00:00:00.000Z".to_string()
            ),
            (
                "opus".to_string(),
                40,
                200,
                604_800,
                "2026-06-22T00:00:00.000Z".to_string()
            ),
        ],
        "{usage}"
    );
}

/// Account Limits Dashboard AL12b (closes the 2026-10-21 Gemini quota
/// issue): the browser usage runtime has no Gemini source. Its former one, a
/// cookie-authenticated `GET /v1internal:retrieveUserQuota` against the
/// Gemini origin, is not an API Google serves, and the daemon's
/// `google_code_assist.retrieve_user_quota` collector makes the real call.
/// `--service gemini` fails with the typed `USAGE_SOURCE_UNAVAILABLE` and
/// the fixture origin never sees a request for the quota path.
#[test]
fn e2e_usage_gemini_adapter_makes_no_quota_request() {
    let env = TestEnv::new("e2e_usage_gemini_adapter_makes_no_quota_request");
    env.create_profile("default", &["https://gemini.google.com".to_string()]);
    let server = UsageFixtureServer::start(UsageFixtureMode::Normal);
    let script_path = env._tmp.path().join("gemini-adapter-test.ts");
    fs::write(
        &script_path,
        "return await ahBrowserUsage.getUsageInfo();\n",
    )
    .expect("usage script");
    let output_dir = env._tmp.path().join("usage-artifacts");

    let output = env.output_env(
        "gemini-usage",
        &[
            "browser",
            "run-script",
            script_path.to_str().unwrap(),
            "--profile",
            "default",
            "--service",
            "gemini",
            "--output-dir",
            output_dir.to_str().unwrap(),
            "--json",
        ],
        &[("AH_BROWSER_USAGE_BASE_URL", server.base_url.as_str())],
    );
    assert_eq!(
        output.status.code(),
        Some(1),
        "gemini usage fails with a typed error"
    );
    let envelope = env.parse_json_stdout(&output);
    assert_eq!(envelope["status"], "error", "envelope: {envelope}");
    assert_eq!(
        envelope["error"]["code"], "USAGE_SOURCE_UNAVAILABLE",
        "envelope: {envelope}"
    );
    let requested = server.requested_paths();
    assert!(
        requested.iter().all(|path| !path.contains("retrieveUserQuota")),
        "no request for the quota path: {requested:?}"
    );
}

#[test]
fn e2e_usage_adapter_dom_drift_typed_error() {
    let env = TestEnv::new("e2e_usage_adapter_dom_drift_typed_error");
    env.create_profile("default", &["https://claude.ai".to_string()]);
    let server = UsageFixtureServer::start(UsageFixtureMode::Drift);
    let script_path = env._tmp.path().join("usage-adapter-test.ts");
    fs::write(
        &script_path,
        "return await ahBrowserUsage.getUsageInfo();\n",
    )
    .expect("usage script");

    // Gemini has no browser usage source any more (AL12b): only Claude can
    // drift here.
    let service = "claude";
    {
        let output = env.output_env(
            service,
            &[
                "browser",
                "run-script",
                script_path.to_str().unwrap(),
                "--profile",
                "default",
                "--service",
                service,
                "--json",
            ],
            &[("AH_BROWSER_USAGE_BASE_URL", server.base_url.as_str())],
        );
        assert_eq!(
            output.status.code(),
            Some(1),
            "{service} drift should fail with typed usage error"
        );
        let envelope = env.parse_json_stdout(&output);
        assert_eq!(
            envelope["status"], "error",
            "{service} envelope: {envelope}"
        );
        assert_eq!(
            envelope["error"]["code"], "USAGE_DOM_DRIFT",
            "{service} should not return silent zero on drift: {envelope}"
        );
    }
}

fn assert_check_passed(report: &Value, name: &str) {
    assert_check_status(report, name, "pass");
}

fn assert_check_status(report: &Value, name: &str, status: &str) {
    let check = doctor_check(report, name);
    assert_eq!(
        check["status"], status,
        "check {name} should be {status}: {check}"
    );
}

fn doctor_check<'a>(report: &'a Value, name: &str) -> &'a Value {
    let checks = report["checks"].as_array().expect("checks");
    checks
        .iter()
        .find(|check| check["name"] == name)
        .unwrap_or_else(|| panic!("missing check {name}: {report}"))
}

fn assert_artifact(output_dir: &std::path::Path, artifacts: &[Value], path: &str, mime: &str) {
    let artifact = artifacts
        .iter()
        .find(|artifact| artifact["path"] == path)
        .unwrap_or_else(|| panic!("missing artifact {path}: {artifacts:?}"));
    assert_eq!(artifact["mime"], mime);
    assert!(
        output_dir.join(path).exists(),
        "artifact file should exist: {}",
        output_dir.join(path).display()
    );
}

fn data_url(html: &str) -> String {
    let mut encoded = String::new();
    for byte in html.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char);
            }
            b' ' => encoded.push_str("%20"),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    format!("data:text/html,{encoded}")
}

fn png_dimensions(bytes: &[u8]) -> (u32, u32) {
    assert!(bytes.len() >= 24, "PNG too small");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    (width, height)
}

#[cfg(unix)]
fn assert_png_has_visible_pixels(bytes: &[u8]) {
    use flate2::read::ZlibDecoder;

    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
    let mut offset = 8usize;
    let mut idat = Vec::new();
    while offset + 12 <= bytes.len() {
        let length = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let chunk_type = &bytes[offset + 4..offset + 8];
        let data_start = offset + 8;
        let data_end = data_start + length;
        assert!(
            data_end + 4 <= bytes.len(),
            "PNG chunk overruns file: offset={offset} length={length}"
        );
        if chunk_type == b"IDAT" {
            idat.extend_from_slice(&bytes[data_start..data_end]);
        }
        offset = data_end + 4;
    }

    let mut raw = Vec::new();
    let mut decoder = ZlibDecoder::new(&idat[..]);
    decoder.read_to_end(&mut raw).expect("inflate PNG IDAT");
    assert!(
        raw.iter().any(|byte| *byte > 8),
        "screenshot PNG should contain visible non-black pixels"
    );
}

fn contains_accessibility_node(node: &Value, role: &str, name: &str) -> bool {
    if node["role"] == role && node["name"] == name {
        return true;
    }
    node["children"]
        .as_array()
        .map(|children| children.iter().any(|child| contains_accessibility_node(child, role, name)))
        .unwrap_or(false)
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

struct NetworkFixtureServer {
    base_url: String,
}

impl NetworkFixtureServer {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind network fixture");
        let addr = listener.local_addr().expect("local addr");
        thread::spawn(move || {
            for stream in listener.incoming().take(16) {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut request_buf = [0_u8; 2048];
                let read = stream.read(&mut request_buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&request_buf[..read]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (content_type, body) = match path {
                    "/" => (
                        "text/html",
                        r#"<!doctype html><title>Network</title><body><img src="/asset-keep.png"><img src="/asset-drop.png"></body>"#,
                    ),
                    "/asset-keep.png" => ("text/plain", "keep"),
                    "/asset-drop.png" => ("text/plain", "drop"),
                    _ => ("text/plain", "missing"),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{addr}"),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.base_url, path)
    }
}

#[derive(Clone, Copy)]
enum UsageFixtureMode {
    Normal,
    Drift,
}

struct UsageFixtureServer {
    base_url: String,
    /// The path of every request received, in order.
    requested: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl UsageFixtureServer {
    fn start(mode: UsageFixtureMode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind usage fixture");
        let addr = listener.local_addr().expect("local addr");
        let requested = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = requested.clone();
        thread::spawn(move || {
            for stream in listener.incoming().take(16) {
                let Ok(mut stream) = stream else {
                    continue;
                };
                let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                let mut request_buf = [0_u8; 2048];
                let read = stream.read(&mut request_buf).unwrap_or(0);
                let request = String::from_utf8_lossy(&request_buf[..read]);
                let path = request
                    .lines()
                    .next()
                    .and_then(|line| line.split_whitespace().nth(1))
                    .unwrap_or("/");
                if let Ok(mut log) = log.lock() {
                    log.push(path.to_string());
                }
                let (content_type, body) = match (path, mode) {
                    ("/settings/usage", UsageFixtureMode::Normal) => (
                        "text/html",
                        r#"<!doctype html><title>Usage</title><main data-testid="usage-page" data-tier="pro"><section data-testid="usage-meter" data-model="session" data-messages-used="12" data-messages-limit="45" data-window-seconds="18000" data-window-reset-at="2026-06-19T12:00:00Z">Current session 12 of 45 messages used in a 5 hour window.</section><section data-testid="usage-meter" data-model="weekly" data-messages-used="300" data-messages-limit="1000" data-window-seconds="604800" data-window-reset-at="2026-06-22T00:00:00Z">Weekly limit 300 of 1000 messages used.</section><section data-testid="usage-meter" data-model="Opus weekly" data-messages-used="40" data-messages-limit="200" data-window-seconds="604800" data-window-reset-at="2026-06-22T00:00:00Z">Opus 40 of 200 messages used this week.</section></main>"#,
                    ),
                    ("/settings/usage", UsageFixtureMode::Drift) => (
                        "text/html",
                        r#"<!doctype html><title>Usage</title><main data-testid="usage-page">No usage meters here</main>"#,
                    ),
                    // The retired Gemini browser source's shape (AL12b): kept so
                    // that a runtime which fetched it again would get an
                    // answer, and the request log would show it.
                    ("/v1internal:retrieveUserQuota", UsageFixtureMode::Normal) => (
                        "application/json",
                        r#"{"quota":{"messages_used":7,"messages_limit":25,"window_seconds":18000,"window_reset_at":"2026-06-19T12:30:00Z","tier":"ai-pro","model_breakdown":[{"model":"gemini-2.5-pro","messages_used":7,"messages_limit":25,"window_seconds":18000,"window_reset_at":"2026-06-19T12:30:00Z"}]}}"#,
                    ),
                    ("/v1internal:retrieveUserQuota", UsageFixtureMode::Drift) => (
                        "application/json",
                        r#"{"quota":{"messages_used":7,"messages_limit":25,"window_seconds":18000,"model_breakdown":[{"unexpected":true}]}}"#,
                    ),
                    _ => (
                        "text/html",
                        "<!doctype html><title>Usage fixture</title><body>ok</body>",
                    ),
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        Self {
            base_url: format!("http://{addr}"),
            requested,
        }
    }

    /// The paths requested so far.
    fn requested_paths(&self) -> Vec<String> {
        self.requested.lock().map(|paths| paths.clone()).unwrap_or_default()
    }
}
