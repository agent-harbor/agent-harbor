// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Durable `ah browser` instances (specs/Browser-Automation/Browser-Command.md
//! § Instance Lifecycle): `instance new` starts one Electron automation host
//! that keeps its page open, and the per-page commands that target the
//! instance act on that page.
//!
//! The Electron host here is a scripted stand-in (`AH_ELECTRON_PATH`) that
//! speaks the automation JSON-RPC, keeps a "current URL" in memory, and logs
//! every request with its own pid, so the tests can see which process served
//! which command and with which `sessionOpen` options. The real host's side
//! (`keepOpen`, headed windows) is covered by
//! `electron-app/src/main/__tests__/automation-rpc.test.ts`.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // tests write compact diagnostics and logs

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use ah_process_output::ReliableOutput;
use chrono::Utc;
use serde_json::{Value, json};
use tempfile::TempDir;

/// The stand-in Electron automation host. Every request line is appended to
/// `$FAKE_ELECTRON_LOG` as `<pid> <kind> <line>`; `sessionEvalScript`
/// answers with the page's current URL, which a `browser.goto("…")` in the
/// script changes.
const FAKE_ELECTRON: &str = r#"#!/bin/sh
log="$FAKE_ELECTRON_LOG"
printf '%s start\n' "$$" >> "$log"
printf '%s\n' '{"jsonrpc":"2.0","method":"ready"}'
current="about:blank"
while IFS= read -r line; do
  id="$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')"
  case "$line" in
    *'"method":"sessionOpen"'*)
      printf '%s open %s\n' "$$" "$line" >> "$log"
      printf '{"jsonrpc":"2.0","id":%s,"result":{"instance_id":"page-1","keep_open":true}}\n' "$id"
      ;;
    *'"method":"sessionEvalScript"'*)
      printf '%s eval %s\n' "$$" "$line" >> "$log"
      url="$(printf '%s\n' "$line" | sed -n 's/.*browser\.goto(\\"\([^\\"]*\)\\".*/\1/p')"
      if [ -n "$url" ]; then current="$url"; fi
      printf '{"jsonrpc":"2.0","id":%s,"result":{"result":{"value":"%s","kind":"json"},"artifacts":[],"events":[]}}\n' "$id" "$current"
      ;;
    *'"method":"shutdown"'*)
      printf '%s shutdown\n' "$$" >> "$log"
      exit 0
      ;;
  esac
done
printf '%s eof\n' "$$" >> "$log"
"#;

struct World {
    tmp: TempDir,
    profiles_dir: PathBuf,
    runtime_dir: PathBuf,
    fake_electron: PathBuf,
    electron_log: PathBuf,
    log_path: PathBuf,
}

impl World {
    fn new(test_name: &str) -> Self {
        let tmp = TempDir::new().expect("tempdir");
        let profiles_dir = tmp.path().join("profiles");
        let runtime_dir = tmp.path().join("runtime");
        fs::create_dir_all(&profiles_dir).expect("profiles dir");
        fs::create_dir_all(&runtime_dir).expect("runtime dir");
        let fake_electron = tmp.path().join("fake-electron");
        ah_test_process_tree::write_executable(&fake_electron, FAKE_ELECTRON)
            .expect("write fake electron");
        let electron_log = tmp.path().join("electron.log");
        fs::write(&electron_log, "").expect("electron log");

        let log_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("target")
            .join("test-logs")
            .join("browser-durable-instance");
        fs::create_dir_all(&log_dir).expect("log dir");
        let log_path = log_dir.join(format!("{test_name}-{}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("log");

        let world = Self {
            tmp,
            profiles_dir,
            runtime_dir,
            fake_electron,
            electron_log,
            log_path,
        };
        world.create_profile("durable");
        world
    }

    fn create_profile(&self, name: &str) {
        let dir = self.profiles_dir.join(name);
        fs::create_dir_all(dir.join("browsers/chromium/Default")).expect("chromium dir");
        let now = Utc::now().to_rfc3339();
        fs::write(
            dir.join("metadata.json"),
            serde_json::to_string_pretty(&json!({
                "schemaVersion": 1,
                "profileName": name,
                "createdAt": now,
                "updatedAt": now,
                "createdBy": ["ah-cli-test"],
                "loginExpectations": []
            }))
            .unwrap(),
        )
        .expect("metadata");
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(assert_cmd::cargo::cargo_bin("ah"));
        cmd.current_dir(self.tmp.path())
            .env("AGENT_BROWSER_PROFILES_DIR", &self.profiles_dir)
            .env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_ELECTRON_PATH", &self.fake_electron)
            .env("FAKE_ELECTRON_LOG", &self.electron_log)
            // The stand-in never talks to a display server.
            .env("WAYLAND_DISPLAY", "ah-test-wayland")
            .env_remove("AH_BROWSER_SCRIPT_BACKEND")
            .env_remove("AH_BROWSER_INSTANCE");
        cmd
    }

    fn run(&self, label: &str, args: &[&str]) -> Output {
        let output = self
            .command()
            .args(args)
            .reliable_output()
            .unwrap_or_else(|err| panic!("spawn ah {}: {err}", args.join(" ")));
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        writeln!(
            log,
            "\n== {label}: ah {} ==\nstatus={}",
            args.join(" "),
            output.status
        )
        .unwrap();
        writeln!(log, "-- stdout --").unwrap();
        log.write_all(&output.stdout).unwrap();
        writeln!(log, "\n-- stderr --").unwrap();
        log.write_all(&output.stderr).unwrap();
        writeln!(log).unwrap();
        output
    }

    fn fail(&self, message: impl std::fmt::Display) -> ! {
        let mut log = OpenOptions::new().append(true).open(&self.log_path).expect("log");
        let electron = fs::read_to_string(&self.electron_log).unwrap_or_default();
        writeln!(log, "\n-- fake electron log --\n{electron}").unwrap();
        panic!(
            "{message}\nlog={} ({} bytes)",
            self.log_path.display(),
            fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0)
        );
    }

    fn success(&self, label: &str, args: &[&str]) -> Output {
        let output = self.run(label, args);
        if !output.status.success() {
            self.fail(format!("{label} failed with {}", output.status));
        }
        output
    }

    fn json(&self, output: &Output) -> Value {
        serde_json::from_slice(&output.stdout)
            .unwrap_or_else(|err| self.fail(format!("stdout is not JSON: {err}")))
    }

    /// The stand-in's log lines of `kind` (`open`, `eval`, …) as
    /// `(pid, request line)`.
    fn electron_requests(&self, kind: &str) -> Vec<(String, String)> {
        fs::read_to_string(&self.electron_log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| {
                let (pid, rest) = line.split_once(' ')?;
                let (line_kind, request) = rest.split_once(' ').unwrap_or((rest, ""));
                (line_kind == kind).then(|| (pid.to_string(), request.to_string()))
            })
            .collect()
    }

    fn electron_pids(&self) -> Vec<String> {
        self.electron_requests("start").into_iter().map(|(pid, _)| pid).collect()
    }

    fn new_instance(&self, headed: bool) -> String {
        let mut args = vec![
            "browser",
            "instance",
            "new",
            "--profile",
            "durable",
            "--name",
            "t",
            "--idle-timeout",
            "0",
        ];
        if headed {
            args.push("--headed");
        }
        let output = self.success("instance new", &args);
        String::from_utf8(output.stdout).unwrap().trim().to_string()
    }

    fn eval(&self, label: &str, extra: &[&str]) -> Value {
        let mut args = vec!["browser", "eval", "--instance", "t", "--json"];
        args.extend_from_slice(extra);
        let output = self.success(label, &args);
        self.json(&output)
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let _ = self.command().args(["browser", "instance", "kill", "--all"]).reliable_output();
    }
}

fn pid_alive(pid: &str) -> bool {
    Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

/// `--headed` on `instance new` reaches the Electron host's `sessionOpen`
/// options (`headless: false`), together with `keepOpen`, and the page is
/// open before `instance new` returns.
#[test]
fn e2e_browser_instance_new_headed_reaches_session_options() {
    let world = World::new("e2e_browser_instance_new_headed_reaches_session_options");
    world.new_instance(true);

    let opens = world.electron_requests("open");
    if opens.len() != 1 {
        world.fail(format!(
            "expected one sessionOpen at instance new, saw {}",
            opens.len()
        ));
    }
    let request: Value = serde_json::from_str(&opens[0].1).expect("sessionOpen JSON");
    let options = &request["params"]["options"];
    if options["headless"] != false || options["keepOpen"] != true {
        world.fail(format!(
            "sessionOpen options lack headed/keepOpen: {options}"
        ));
    }

    let info = world.success("info", &["browser", "instance", "info", "t", "--json"]);
    let info = world.json(&info);
    if info["headed"] != true || info["mode"] != "durable" {
        world.fail(format!(
            "instance info should report a headed durable instance: {info}"
        ));
    }
}

/// A headless instance says so too, and `--headed` on a command for it is
/// refused: visibility is decided when the instance starts.
#[test]
fn e2e_browser_headed_command_on_headless_instance_is_refused() {
    let world = World::new("e2e_browser_headed_command_on_headless_instance_is_refused");
    world.new_instance(false);
    let opens = world.electron_requests("open");
    let request: Value = serde_json::from_str(&opens[0].1).expect("sessionOpen JSON");
    if request["params"]["options"]["headless"] != true {
        world.fail("a headless instance must open with headless: true");
    }

    let output = world.run(
        "eval --headed",
        &[
            "browser",
            "eval",
            "--instance",
            "t",
            "--headed",
            "--js",
            "1",
            "--json",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() || !stderr.contains("started without --headed") {
        world.fail(format!(
            "expected the headed mismatch to be refused: {stderr}"
        ));
    }
}

/// Two commands on one instance run in the same Electron process on the
/// same page: the second sees the URL the first navigated to, and no
/// second Electron or `sessionOpen` happens. Killing the instance shuts
/// that Electron down.
#[test]
fn e2e_browser_page_state_persists_across_commands_on_one_instance() {
    let world = World::new("e2e_browser_page_state_persists_across_commands_on_one_instance");
    world.new_instance(false);

    let first = world.eval(
        "eval with url",
        &[
            "--url",
            "https://example.test/signed-in",
            "--js",
            "document.title",
        ],
    );
    if first["result"]["value"] != "https://example.test/signed-in" {
        world.fail(format!("first eval should navigate: {first}"));
    }
    let second = world.eval(
        "eval with url again",
        &[
            "--url",
            "https://example.test/form",
            "--js",
            "document.title",
        ],
    );
    if second["result"]["value"] != "https://example.test/form" {
        world.fail(format!("second eval should navigate: {second}"));
    }

    let pids = world.electron_pids();
    let evals = world.electron_requests("eval");
    if pids.len() != 1 || world.electron_requests("open").len() != 1 || evals.len() != 2 {
        world.fail(format!(
            "both commands must use the one Electron opened by instance new: pids={pids:?}, evals={}",
            evals.len()
        ));
    }
    if evals.iter().any(|(pid, _)| pid != &pids[0]) {
        world.fail("an eval ran in another Electron process");
    }

    world.success("kill", &["browser", "instance", "kill", "t"]);
    let deadline = Instant::now() + Duration::from_secs(10);
    while pid_alive(&pids[0]) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(100));
    }
    if pid_alive(&pids[0]) {
        world.fail("instance kill must shut the instance's Electron down");
    }
}

/// Without `--url` a command acts on the instance's current page and does
/// not navigate.
#[test]
fn e2e_browser_command_without_url_acts_on_current_page() {
    let world = World::new("e2e_browser_command_without_url_acts_on_current_page");
    world.new_instance(true);

    world.eval(
        "navigate",
        &[
            "--url",
            "https://example.test/enroll",
            "--js",
            "location.href",
        ],
    );
    let current = world.eval("current page", &["--js", "location.href"]);
    if current["result"]["value"] != "https://example.test/enroll" {
        world.fail(format!(
            "eval without --url should act on the current page: {current}"
        ));
    }
    let evals = world.electron_requests("eval");
    let last: Value = serde_json::from_str(&evals.last().expect("an eval").1).expect("eval JSON");
    if last["params"]["script"].as_str().unwrap_or_default().contains("browser.goto") {
        world.fail("eval without --url must not navigate");
    }
}

/// Without `--url` and without a durable instance there is no page to act
/// on: the command says so before starting anything.
#[test]
fn e2e_browser_command_without_url_needs_a_durable_instance() {
    let world = World::new("e2e_browser_command_without_url_needs_a_durable_instance");
    let output = world.run(
        "eval no instance",
        &[
            "browser",
            "eval",
            "--profile",
            "durable",
            "--js",
            "1",
            "--json",
        ],
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() || !stderr.contains("Pass --url") {
        world.fail(format!("expected a missing-page error: {stderr}"));
    }
    if !world.electron_pids().is_empty() {
        world.fail("no Electron may start for a command that cannot run");
    }
}

/// `--headed` on a one-off command (no instance: implicit auto-creation,
/// per-command Electron) reaches that Electron's `sessionOpen`.
#[test]
fn e2e_browser_headed_one_off_command_reaches_session_options() {
    let world = World::new("e2e_browser_headed_one_off_command_reaches_session_options");
    let output = world.success(
        "eval headed one-off",
        &[
            "browser",
            "eval",
            "--profile",
            "durable",
            "--headed",
            "--url",
            "https://example.test/once",
            "--js",
            "1",
            "--json",
        ],
    );
    let envelope = world.json(&output);
    if envelope["result"]["value"] != "https://example.test/once" {
        world.fail(format!("unexpected envelope: {envelope}"));
    }
    let opens = world.electron_requests("open");
    let request: Value = serde_json::from_str(&opens[0].1).expect("sessionOpen JSON");
    if request["params"]["options"]["headless"] != false {
        world.fail("--headed must reach the per-command sessionOpen");
    }
    if request["params"]["options"].get("keepOpen").is_some() {
        world.fail("a per-command session must not ask to stay open");
    }
}
