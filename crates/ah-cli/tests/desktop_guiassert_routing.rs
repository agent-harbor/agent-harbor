// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! GA5a steps 1–3: the `ah desktop` verbs routed through the GuiAssert
//! desktop substrate in this step (specs/Computer-Use/GuiAssert-Substrate.md
//! § "Sessions", the `session …`, `record-start` and `capture-pass` rows of §
//! "Verb mapping", and § "Inputs that differ between transports"), driven as
//! a user drives them: the built `ah` binary, one process per command.
//!
//! * the session lifecycle: `session new` / `list` / `info` / `kill`, the
//!   idle reaper, friendly-name targeting, a used name refused, `mock`
//!   refused;
//! * recordings by id: `record-start` / `record-stop`;
//! * `capture-pass` with GuiAssert's probe, steps and captures;
//! * `run-script`, whose `desktop` API reaches the routed verbs;
//! * human cadence and motion (`type --cadence`, `click --motion`,
//!   `drag --motion`), composed from per-step serve requests;
//! * agent-owned sessions (`ah agent start --with-desktop`): a
//!   `--lifetime owner` GuiAssert session on the agent process's own serve
//!   daemon, its environment handed to the agent, and its teardown when the
//!   agent exits or is killed (through `ah agent start`'s desktop probe,
//!   which builds the agent's desktop exactly as a launch does and runs no
//!   agent).
//!
//! Every effect is read back through **GuiAssert itself** (a separate
//! `guiassert-fixture` process on the same state directory: `session-info`,
//! `session-list`, `recordings`, `tree`), never only through Agent Harbor's
//! own report, and every scenario has a negative control.
//!
//! # Stand-ins (mock justification)
//!
//! GuiAssert's own sanctioned fixture backend (`guiassert-fixture`, spec
//! §9.2) is the desktop: a deterministic, file-backed desktop below
//! GuiAssert's CLI, `serve` and contract, whose state composes across
//! processes; it is what the binding's contract tests use too. It is required
//! under `AH_REQUIRE_GUIASSERT_FIXTURE=1` and a recorded skip otherwise.
//!
//! The cadence test puts a `#!/bin/sh` **tee** in front of the fixture's
//! `serve --stdio` daemon: it copies the daemon's standard input (the
//! binding's requests) to a log file and changes nothing, because the order
//! and number of per-step requests is the property under test and is
//! observable nowhere else. The text it types is invented test data in the
//! test's private directory.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)] // test diagnostics go to the console

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, Instant};

use serde_json::Value;

/// The built-in fixture form (GuiAssert spec §9.2).
const NAME_FIELD: &str = "/app[4242]/window[0]/text-field[0]";

struct Env {
    tmp: tempfile::TempDir,
    ah: PathBuf,
    fixture: PathBuf,
    /// What `AH_GUIASSERT_BIN` names (the fixture, or a shim in front of it).
    guiassert: PathBuf,
    log: fs::File,
    log_path: PathBuf,
}

fn locate_fixture() -> Option<PathBuf> {
    let fixture = std::env::var_os("AH_GUIASSERT_FIXTURE_BIN")
        .map(PathBuf::from)
        .or_else(|| which::which("guiassert-fixture").ok())?;
    fs::canonicalize(fixture).ok().filter(|p| p.is_file())
}

/// The fixture, or `None` after recording a skip; required under
/// `AH_REQUIRE_GUIASSERT_FIXTURE=1`.
fn require_fixture(test: &str) -> Option<PathBuf> {
    if let Some(fixture) = locate_fixture() {
        return Some(fixture);
    }
    let reason = "GuiAssert `guiassert-fixture` not found (enter the Nix dev shell)";
    if std::env::var("AH_REQUIRE_GUIASSERT_FIXTURE").as_deref() == Ok("1") {
        panic!("AH_REQUIRE_GUIASSERT_FIXTURE=1 but {reason}");
    }
    ci_skip_tracker::record_skipped_test(test, reason);
    eprintln!("SKIP {test}: {reason}");
    None
}

impl Env {
    /// [`Env::new`] for the `ah agent start --with-desktop` tests, or `None`
    /// after recording a skip where `--with-desktop` does not exist: it
    /// builds the agent's desktop on a Wayland compositor (sway), so `ah`
    /// refuses it outside Linux by design ("--with-desktop is only supported
    /// on Linux"; `e2e_ah_agent_start_with_desktop_is_refused_outside_linux`
    /// asserts that refusal).
    fn new_with_desktop(test: &str) -> Option<Self> {
        if !cfg!(target_os = "linux") {
            let reason = "`ah agent start --with-desktop` is Linux-only (a sway desktop)";
            ci_skip_tracker::record_skipped_test(test, reason);
            eprintln!("SKIP {test}: {reason}");
            return None;
        }
        Self::new(test)
    }

    /// [`Env::new`] for the tests that start isolated GuiAssert sessions
    /// (`ah desktop session new` answering a `d-…` session), or `None` after
    /// recording a skip where `ah` never starts one: on macOS every
    /// `AH_DESKTOP_SESSION_BACKEND` other than `mock` resolves to `local`,
    /// GuiAssert's reserved `host` session, because macOS has no way to
    /// bootstrap an isolated GUI session
    /// (`use_cmd::desktop::session::DesktopSessionBackend::from_env`). There
    /// `session new` attaches to `host`, so these tests' read-backs of their
    /// own session cannot apply; what macOS does instead is
    /// `e2e_ah_desktop_session_new_attaches_the_host_session_on_macos_via_guiassert`.
    fn new_isolated(test: &str) -> Option<Self> {
        if cfg!(target_os = "macos") {
            let reason = "isolated GuiAssert desktop sessions do not exist on macOS: \
                          `ah desktop session new` attaches the `host` session there";
            ci_skip_tracker::record_skipped_test(test, reason);
            eprintln!("SKIP {test}: {reason}");
            return None;
        }
        Self::new(test)
    }

    fn new(test: &str) -> Option<Self> {
        let fixture = require_fixture(test)?;
        let tmp = tempfile::Builder::new().prefix("ah-ga-route-").tempdir().expect("tempdir");
        fs::set_permissions(tmp.path(), fs::Permissions::from_mode(0o700)).expect("chmod");
        let log_path = std::env::temp_dir().join(format!("ah-test-{test}.log"));
        let log = fs::File::create(&log_path).expect("log");
        Some(Self {
            tmp,
            ah: assert_cmd::cargo::cargo_bin("ah"),
            guiassert: fixture.clone(),
            fixture,
            log,
            log_path,
        })
    }

    fn root(&self) -> &Path {
        self.tmp.path()
    }

    fn state_dir(&self) -> PathBuf {
        self.root().join("guiassert-state")
    }

    /// `ah desktop ARGS` on the GuiAssert substrate, with a private session
    /// registry, metadata and GuiAssert state directory.
    fn ah(&self, args: &[&str]) -> Command {
        let mut cmd = self.ah_top();
        cmd.arg("desktop").args(args);
        cmd
    }

    /// `ah` (any top-level command) with the environment of [`Env::ah`].
    fn ah_top(&self) -> Command {
        let mut cmd = Command::new(&self.ah);
        let root = self.root();
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", root.join("runtime"))
            .env("AH_HOME", root.join("ah-home"))
            .env("AH_DAEMON_DB_PATH", root.join("ah-home/daemon.sqlite"))
            .env("AH_DESKTOP_SESSION_METADATA_DIR", root.join("metadata"))
            .env("AH_DESKTOP_SUBSTRATE", "guiassert")
            .env("AH_GUIASSERT_BIN", &self.guiassert)
            .env("AH_GUIASSERT_STATE_DIR", self.state_dir())
            .env("GUIASSERT_BACKEND", "fixture")
            .env_remove("AH_DESKTOP_SESSION_BACKEND")
            .env_remove("AH_GUIASSERT_TRANSPORT")
            .env_remove("AH_GUIASSERT_SOCKET")
            .env_remove("AH_DESKTOP_SESSION")
            .current_dir(root);
        cmd
    }

    fn run(&mut self, label: &str, mut cmd: Command) -> Output {
        let output = cmd.reliable_output().expect("spawn");
        let _ = writeln!(
            self.log,
            "== {label}: {cmd:?}\nstatus={}\n-- stdout --\n{}\n-- stderr --\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    /// Run `ah desktop ARGS`, asserting success, and return stdout.
    fn ok(&mut self, label: &str, args: &[&str]) -> String {
        let cmd = self.ah(args);
        let output = self.run(label, cmd);
        assert!(
            output.status.success(),
            "{label} failed: {}",
            text(&output.stderr)
        );
        text(&output.stdout)
    }

    /// GuiAssert's own answer (the fixture CLI on the same state
    /// directory): the independent read-back of every effect.
    fn guiassert(&mut self, label: &str, args: &[&str]) -> (Option<i32>, Value) {
        let mut cmd = Command::new(&self.fixture);
        cmd.env("GUIASSERT_BACKEND", "fixture")
            .arg("--state-dir")
            .arg(self.state_dir())
            .args(args);
        let output = self.run(label, cmd);
        let envelope = serde_json::from_slice(&output.stdout).unwrap_or(Value::Null);
        (output.status.code(), envelope)
    }
}

impl Drop for Env {
    fn drop(&mut self) {
        // Stop whatever this test left running, through GuiAssert and the
        // registry, so no lifecycle host outlives it.
        let _ = Command::new(&self.ah)
            .env("AH_AUTOMATION_SESSIONS_DIR", self.root().join("runtime"))
            .env(
                "AH_DESKTOP_SESSION_METADATA_DIR",
                self.root().join("metadata"),
            )
            .env("AH_DESKTOP_SUBSTRATE", "guiassert")
            .env("AH_GUIASSERT_BIN", &self.fixture)
            .env("AH_GUIASSERT_STATE_DIR", self.state_dir())
            .env("GUIASSERT_BACKEND", "fixture")
            .args(["desktop", "session", "kill", "--all"])
            .reliable_output();
        if std::thread::panicking() {
            let size = fs::metadata(&self.log_path).map(|m| m.len()).unwrap_or(0);
            eprintln!("test log: {} ({size} bytes)", self.log_path.display());
        }
    }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("not JSON ({e}): {text}"))
}

fn pid_alive(pid: u64) -> bool {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
    !stat.is_empty() && !stat.rsplit(") ").next().unwrap_or("").starts_with('Z')
}

fn wait_for(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Every node of a GuiAssert tree, depth first.
fn nodes(node: &Value) -> Vec<&Value> {
    let mut out = vec![node];
    for child in node["children"].as_array().into_iter().flatten() {
        out.extend(nodes(child));
    }
    out
}

/// The name field's value in `session`, read by GuiAssert.
fn name_field_value(env: &mut Env, session: &str) -> String {
    let (code, tree) = env.guiassert(
        "read the name field",
        &["--session", session, "element", NAME_FIELD],
    );
    assert_eq!(code, Some(0), "{tree}");
    tree["data"]["element"]["value"].as_str().unwrap_or_default().to_string()
}

/// Whether GuiAssert's tree of `session` has a label named `name`.
fn has_label(env: &mut Env, session: &str, name: &str) -> bool {
    let (code, tree) = env.guiassert(
        "read the tree",
        &["--session", session, "tree", "--focused", "--depth", "8"],
    );
    assert_eq!(code, Some(0), "{tree}");
    nodes(&tree["data"]["root"])
        .iter()
        .any(|n| n["role"] == "label" && n["name"] == name)
}

/// `ah desktop session new` with `extra`; returns the session record.
fn new_session(env: &mut Env, extra: &[&str]) -> Value {
    let mut args = vec!["session", "new", "--json"];
    args.extend_from_slice(extra);
    json(&env.ok("session new", &args))
}

// ---------------------------------------------------------------------------
// Session lifecycle
// ---------------------------------------------------------------------------

/// What macOS does instead of the isolated sessions the tests below start
/// ([`Env::new_isolated`]): `local` is the default backend there (spec, the
/// `session new` row), so `session new` attaches GuiAssert's reserved `host`
/// session and starts nothing, and the options that would start a desktop
/// are refused rather than ignored.
#[cfg(target_os = "macos")]
#[test]
fn e2e_ah_desktop_session_new_attaches_the_host_session_on_macos_via_guiassert() {
    let test = "e2e_ah_desktop_session_new_attaches_the_host_session_on_macos_via_guiassert";
    let Some(mut env) = Env::new(test) else {
        return;
    };
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);

    let record = new_session(&mut env, &["--idle-timeout", "0"]);
    let id = record["id"].as_str().expect("id").to_string();
    assert!(id.starts_with("d-"), "{record}");
    assert_eq!(record["backend"], "guiassert", "{record}");
    assert_eq!(record["state"], "ready", "{record}");
    assert_eq!(record["guiassertSession"], "host", "{record}");
    assert_eq!(
        guiassert_session_ids(&mut env),
        vec!["host".to_string()],
        "attaching `host` starts no GuiAssert session"
    );

    let cmd = env.ah(&["session", "new", "--width", "900", "--height", "700"]);
    let refused = env.run("session new with a display size", cmd);
    assert!(!refused.status.success(), "a display size starts a desktop");
    assert!(
        text(&refused.stderr).contains("a `local` session"),
        "{}",
        text(&refused.stderr)
    );
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);

    // Killing the Agent Harbor session never stops the user's own desktop.
    env.ok("session kill", &["session", "kill", &id]);
    let (code, info) = env.guiassert("session-info host", &["session-info", "host"]);
    assert_eq!(code, Some(0), "{info}");
    assert_eq!(info["data"]["session"]["state"], "running", "{info}");
}

#[test]
fn e2e_ah_desktop_session_lifecycle_via_guiassert() {
    let test = "e2e_ah_desktop_session_lifecycle_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };

    // Negative control first: before `session new`, GuiAssert knows no
    // session but `host`.
    let (_, before) = env.guiassert("session-list before", &["session-list"]);
    let ids = |v: &Value| -> Vec<String> {
        v["data"]["sessions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["id"].as_str().map(str::to_string))
            .collect()
    };
    assert_eq!(ids(&before), vec!["host".to_string()], "{before}");

    let record = new_session(
        &mut env,
        &[
            "--name",
            "ledger-desk",
            "--width",
            "900",
            "--height",
            "700",
            "--idle-timeout",
            "0",
        ],
    );
    let id = record["id"].as_str().expect("id").to_string();
    assert!(id.starts_with("d-"), "{record}");
    assert_eq!(record["name"], "ledger-desk");
    assert_eq!(record["backend"], "guiassert");
    assert_eq!(record["state"], "ready");
    // The GuiAssert session's id is the Agent Harbor session id (`--name`).
    assert_eq!(record["guiassertSession"], id.as_str());
    assert_eq!(record["guiassert"]["id"], id.as_str());
    assert_eq!(record["guiassert"]["kind"], "headless");
    assert!(record["guiassert"]["envUnset"].is_array(), "{record}");
    let host_pid = record["pid"].as_u64().expect("lifecycle host pid");
    assert!(pid_alive(host_pid), "the lifecycle host runs");

    // GuiAssert started it, with the requested display size.
    let (code, info) = env.guiassert("session-info", &["session-info", &id]);
    assert_eq!(code, Some(0), "{info}");
    assert_eq!(info["data"]["session"]["state"], "running");
    assert_eq!(
        info["data"]["session"]["displays"][0]["bounds"],
        serde_json::json!([0, 0, 900, 700])
    );

    // A used name is refused, and starts no second GuiAssert session.
    let cmd = env.ah(&["session", "new", "--name", "ledger-desk"]);
    let refused = env.run("session new, name in use", cmd);
    assert!(!refused.status.success());
    assert!(
        text(&refused.stderr).contains("already in use"),
        "{}",
        text(&refused.stderr)
    );
    let (_, listed) = env.guiassert("session-list after refusal", &["session-list"]);
    assert_eq!(ids(&listed).len(), 2, "host and the one session: {listed}");

    // list and info join the registry with GuiAssert's state.
    let list = json(&env.ok("session list", &["session", "list", "--json"]));
    let rows = list["sessions"].as_array().expect("sessions");
    assert_eq!(rows.len(), 1, "{list}");
    assert_eq!(rows[0]["id"], id.as_str());
    assert_eq!(rows[0]["state"], "ready");
    let info = json(&env.ok(
        "session info",
        &["session", "info", "ledger-desk", "--json"],
    ));
    assert_eq!(info["id"], id.as_str());
    assert_eq!(info["state"], "ready");
    assert!(info["displayHandle"].is_string(), "{info}");

    // A verb targets the session by its friendly name: the typed text lands
    // in that session's desktop, not in `host` (negative control).
    let host_before = name_field_value(&mut env, "host");
    env.ok(
        "type into the session",
        &["type", "--session", "ledger-desk", "Brannock"],
    );
    assert_eq!(name_field_value(&mut env, &id), "Brannock");
    assert_eq!(name_field_value(&mut env, "host"), host_before);

    // kill stops the desktop through GuiAssert, removes the registry entry,
    // and ends the lifecycle host.
    env.ok("session kill", &["session", "kill", "ledger-desk"]);
    let (code, gone) = env.guiassert("session-info after kill", &["session-info", &id]);
    assert_eq!(code, Some(3), "the session is gone: {gone}");
    let list = json(&env.ok("session list after kill", &["session", "list", "--json"]));
    assert_eq!(list["sessions"].as_array().map(Vec::len), Some(0), "{list}");
    wait_for(
        "the lifecycle host to exit",
        Duration::from_secs(10),
        || !pid_alive(host_pid),
    );
    let cmd = env.ah(&["session", "info", "ledger-desk"]);
    let missing = env.run("session info after kill", cmd);
    assert_eq!(missing.status.code(), Some(69), "{}", text(&missing.stderr));

    // The idle reaper (Agent Harbor policy) ends a GuiAssert session too.
    let reaped = new_session(&mut env, &["--idle-timeout", "1"]);
    let reaped_id = reaped["id"].as_str().expect("id").to_string();
    wait_for(
        "the idle reaper to stop the session",
        Duration::from_secs(20),
        || env.guiassert("session-info while reaping", &["session-info", &reaped_id]).0 == Some(3),
    );

    // `mock` is Agent Harbor's native fixture: refused, nothing started.
    let mut cmd = env.ah(&["session", "new"]);
    cmd.env("AH_DESKTOP_SESSION_BACKEND", "mock");
    let mock = env.run("session new, mock backend", cmd);
    assert!(!mock.status.success());
    assert!(
        text(&mock.stderr).contains("mock"),
        "{}",
        text(&mock.stderr)
    );
    let (_, last) = env.guiassert("session-list at the end", &["session-list"]);
    assert_eq!(ids(&last), vec!["host".to_string()], "{last}");
}

/// A lifecycle host killed with SIGKILL runs none of its teardown, and the
/// registry drops its entry silently; the GuiAssert session it owned is an
/// orphan until Agent Harbor's next sweep (`session list` here) stops it.
/// Another session, whose host is alive, is untouched.
#[test]
fn e2e_ah_desktop_orphan_of_a_killed_host_is_stopped_via_guiassert() {
    let test = "e2e_ah_desktop_orphan_of_a_killed_host_is_stopped_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    let kept = new_session(&mut env, &["--name", "kept-desk", "--idle-timeout", "0"]);
    let doomed = new_session(&mut env, &["--name", "doomed-desk", "--idle-timeout", "0"]);
    let (kept_id, doomed_id) = (
        kept["id"].as_str().expect("id").to_string(),
        doomed["id"].as_str().expect("id").to_string(),
    );
    let private = env.root().join("metadata/guiassert-ah");
    let owner_record = |id: &str| private.join(format!("owner-{id}.json"));
    assert!(owner_record(&kept_id).exists() && owner_record(&doomed_id).exists());
    let host_pid = doomed["pid"].as_u64().expect("host pid");
    assert!(pid_alive(host_pid));
    let killed = Command::new("kill")
        .args(["-KILL", &host_pid.to_string()])
        .status()
        .expect("kill");
    assert!(killed.success());
    wait_for("the host to die", Duration::from_secs(10), || {
        !pid_alive(host_pid)
    });

    // Negative control: nothing has stopped the desktop yet.
    let (code, info) = env.guiassert("orphan before the sweep", &["session-info", &doomed_id]);
    assert_eq!(code, Some(0), "{info}");
    assert_eq!(info["data"]["session"]["state"], "running", "{info}");

    // The sweep: the orphan is stopped and forgotten; the live one is kept.
    let list = json(&env.ok("session list (sweep)", &["session", "list", "--json"]));
    let listed: Vec<&str> = list["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str())
        .collect();
    assert_eq!(listed, vec![kept_id.as_str()], "{list}");
    let (code, gone) = env.guiassert("orphan after the sweep", &["session-info", &doomed_id]);
    assert_eq!(code, Some(3), "the orphan is stopped: {gone}");
    assert!(!owner_record(&doomed_id).exists());
    let (code, info) = env.guiassert("kept after the sweep", &["session-info", &kept_id]);
    assert_eq!(code, Some(0), "{info}");
    assert_eq!(info["data"]["session"]["state"], "running");
    assert!(owner_record(&kept_id).exists());
    assert!(pid_alive(kept["pid"].as_u64().unwrap()));

    // An orderly kill leaves no record behind either.
    env.ok("session kill kept", &["session", "kill", "kept-desk"]);
    assert!(!owner_record(&kept_id).exists());
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);
}

// ---------------------------------------------------------------------------
// Recordings
// ---------------------------------------------------------------------------

#[test]
fn e2e_ah_desktop_records_by_id_via_guiassert() {
    let test = "e2e_ah_desktop_records_by_id_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    let record = new_session(&mut env, &["--idle-timeout", "0"]);
    let id = record["id"].as_str().expect("id").to_string();
    let out = env.root().join("take-one.mp4");
    let out_arg = out.display().to_string();

    // Negative control: nothing to stop before a recording starts.
    let cmd = env.ah(&["record-stop", "--session", &id]);
    let nothing = env.run("record-stop with nothing recording", cmd);
    assert!(!nothing.status.success());
    assert!(
        text(&nothing.stderr).contains("no recording in progress"),
        "{}",
        text(&nothing.stderr)
    );

    let started = json(&env.ok(
        "record-start",
        &[
            "record-start",
            "--session",
            &id,
            "--output",
            &out_arg,
            "--json",
        ],
    ));
    assert_eq!(started["status"], "recording");
    assert_eq!(started["sessionId"], id.as_str());
    let recording_id = started["recordingId"].as_str().expect("recording id").to_string();
    let (_, listed) = env.guiassert("recordings", &["--session", &id, "recordings"]);
    let state_of = |v: &Value, rid: &str| {
        v["data"]["recordings"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["id"] == rid)
            .map(|r| r["state"].clone())
    };
    assert_eq!(
        state_of(&listed, &recording_id),
        Some(Value::from("recording"))
    );

    std::thread::sleep(Duration::from_millis(700));
    let manifest = json(&env.ok("record-stop", &["record-stop", "--session", &id, "--json"]));
    assert_eq!(manifest["sessionId"], id.as_str());
    let artifact = &manifest["artifacts"][0];
    assert_eq!(artifact["path"], out_arg.as_str());
    assert!(out.exists(), "the recording is where Agent Harbor said");
    let (_, listed) = env.guiassert("recordings after stop", &["--session", &id, "recordings"]);
    assert_eq!(
        state_of(&listed, &recording_id),
        Some(Value::from("stopped"))
    );
    let measured = listed["data"]["recordings"]
        .as_array()
        .and_then(|rs| rs.iter().find(|r| r["id"] == recording_id.as_str()))
        .map(|r| {
            (
                r["durationMs"].as_f64().unwrap_or(-1.0),
                r["frames"].as_i64(),
            )
        })
        .expect("the stopped recording");
    let reported = artifact["durationSecs"]
        .as_f64()
        .or_else(|| artifact["duration_secs"].as_f64())
        .expect("duration");
    assert!(
        (reported - measured.0 / 1000.0).abs() < 1e-6,
        "the manifest carries GuiAssert's measured duration: {manifest}"
    );
    assert_eq!(
        artifact["frameCount"].as_i64().or_else(|| artifact["frame_count"].as_i64()),
        measured.1,
        "{manifest}"
    );

    // Two at once: without an id record-stop refuses and names both; with
    // an id it stops exactly that one.
    let a = env.root().join("take-a.mp4").display().to_string();
    let b = env.root().join("take-b.mp4").display().to_string();
    let first = json(&env.ok(
        "record-start a",
        &["record-start", "--session", &id, "-o", &a, "--json"],
    ));
    let second = json(&env.ok(
        "record-start b",
        &["record-start", "--session", &id, "-o", &b, "--json"],
    ));
    let (ra, rb) = (
        first["recordingId"].as_str().unwrap().to_string(),
        second["recordingId"].as_str().unwrap().to_string(),
    );
    let cmd = env.ah(&["record-stop", "--session", &id]);
    let ambiguous = env.run("record-stop with two recording", cmd);
    assert!(!ambiguous.status.success());
    let stderr = text(&ambiguous.stderr);
    assert!(stderr.contains(&ra) && stderr.contains(&rb), "{stderr}");
    env.ok("record-stop b", &["record-stop", &rb, "--session", &id]);
    let (_, listed) = env.guiassert(
        "recordings after stopping b",
        &["--session", &id, "recordings"],
    );
    assert_eq!(state_of(&listed, &rb), Some(Value::from("stopped")));
    assert_eq!(state_of(&listed, &ra), Some(Value::from("recording")));
    env.ok("record-stop a", &["record-stop", "--session", &id]);
}

/// The recordings GuiAssert lists for `session`, as `(id, state)` pairs,
/// read by GuiAssert itself.
fn recordings_of(env: &mut Env, session: &str) -> Vec<(String, String)> {
    let (code, listed) = env.guiassert(
        &format!("recordings of {session}"),
        &["--session", session, "recordings"],
    );
    assert_eq!(code, Some(0), "{listed}");
    listed["data"]["recordings"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            (
                r["id"].as_str().unwrap_or_default().to_string(),
                r["state"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

/// A session's recordings are its own: with one recording in progress in
/// each of two sessions, `record-stop --session A` (no id) stops A's only,
/// and naming B's recording while targeting A is refused and stops nothing.
#[test]
fn e2e_ah_desktop_record_stop_is_scoped_to_its_session_via_guiassert() {
    let test = "e2e_ah_desktop_record_stop_is_scoped_to_its_session_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    let a = new_session(&mut env, &["--name", "take-a", "--idle-timeout", "0"]);
    let b = new_session(&mut env, &["--name", "take-b", "--idle-timeout", "0"]);
    let (sa, sb) = (
        a["id"].as_str().expect("id").to_string(),
        b["id"].as_str().expect("id").to_string(),
    );
    let start = |env: &mut Env, session: &str, file: &str| -> String {
        let out = env.root().join(file).display().to_string();
        let started = json(&env.ok(
            &format!("record-start in {session}"),
            &["record-start", "--session", session, "-o", &out, "--json"],
        ));
        assert_eq!(started["sessionId"], session, "{started}");
        started["recordingId"].as_str().expect("recording id").to_string()
    };
    let ra = start(&mut env, &sa, "scoped-a.mp4");
    let rb = start(&mut env, &sb, "scoped-b.mp4");
    let state = |listed: &[(String, String)], rid: &str| {
        listed.iter().find(|(id, _)| id == rid).map(|(_, s)| s.clone())
    };
    let all = |env: &mut Env| {
        let mut both = recordings_of(env, &sa);
        both.extend(recordings_of(env, &sb));
        both
    };
    let listed = all(&mut env);
    assert_eq!(state(&listed, &ra).as_deref(), Some("recording"));
    assert_eq!(state(&listed, &rb).as_deref(), Some("recording"));

    // Cross-session: B's recording named while targeting A (by friendly
    // name) is refused, and B's recording keeps running.
    let cmd = env.ah(&["record-stop", &rb, "--session", "take-a"]);
    let foreign = env.run("record-stop of B's recording in A", cmd);
    assert!(
        !foreign.status.success(),
        "another session's recording is not this session's to stop"
    );
    let listed = all(&mut env);
    assert_eq!(
        state(&listed, &rb).as_deref(),
        Some("recording"),
        "B is untouched: {listed:?}"
    );
    assert_eq!(state(&listed, &ra).as_deref(), Some("recording"));

    // No id: A's only recording, and only A's.
    let manifest = json(&env.ok(
        "record-stop in A",
        &["record-stop", "--session", "take-a", "--json"],
    ));
    assert_eq!(manifest["sessionId"], sa.as_str(), "{manifest}");
    assert_eq!(
        manifest["artifacts"][0]["path"],
        env.root().join("scoped-a.mp4").display().to_string()
    );
    let listed = all(&mut env);
    assert_eq!(state(&listed, &ra).as_deref(), Some("stopped"));
    assert_eq!(
        state(&listed, &rb).as_deref(),
        Some("recording"),
        "{listed:?}"
    );

    // And B's own stop, by session, takes B's.
    let manifest = json(&env.ok(
        "record-stop in B",
        &["record-stop", "--session", "take-b", "--json"],
    ));
    assert_eq!(manifest["sessionId"], sb.as_str(), "{manifest}");
    let listed = all(&mut env);
    assert_eq!(state(&listed, &rb).as_deref(), Some("stopped"));
}

// ---------------------------------------------------------------------------
// capture-pass
// ---------------------------------------------------------------------------

#[test]
fn e2e_ah_desktop_capture_pass_via_guiassert() {
    let test = "e2e_ah_desktop_capture_pass_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    let record = new_session(&mut env, &["--idle-timeout", "0"]);
    let id = record["id"].as_str().expect("id").to_string();
    let plan = env.root().join("plan.json");
    // One route types into the form's field: the step is a routed verb,
    // and the capture is of the focused window, identified by its title.
    fs::write(
        &plan,
        serde_json::json!({
            "reset": [],
            "settleMs": 50,
            "routes": [
                {"name": "fill-name", "steps": [{"type": "Corvina"}]},
                {"name": "again", "steps": []}
            ]
        })
        .to_string(),
    )
    .unwrap();
    let content = env.root().join("content");
    let manifest = json(&env.ok(
        "capture-pass",
        &[
            "capture-pass",
            "--plan",
            &plan.display().to_string(),
            "--content-dir",
            &content.display().to_string(),
            "--session",
            &id,
            "--json",
        ],
    ));
    let screens = manifest["screens"].as_array().expect("screens");
    assert_eq!(
        screens.len(),
        1,
        "both routes reach the one form window: {manifest}"
    );
    assert_eq!(screens[0]["title"], "Fixture Form");
    let routes: Vec<&str> = screens[0]["routes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["name"].as_str())
        .collect();
    assert_eq!(routes, vec!["fill-name", "again"]);
    // The window was captured, at its size (the fixture window is 600x400).
    assert_eq!(screens[0]["width"], 600, "{manifest}");
    assert_eq!(screens[0]["height"], 400, "{manifest}");
    let src = screens[0]["src"].as_str().unwrap();
    let png = fs::read(content.join(src)).expect("the capture file");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(content.join("data/captures.json").exists());
    // The step really ran in the session (GuiAssert's own reading).
    assert_eq!(name_field_value(&mut env, &id), "Corvina");

    // Negative control: a session that does not exist is refused before any
    // step, with the capture pass's stable reason, and nothing is stored.
    let empty = env.root().join("content-none");
    let cmd = env.ah(&[
        "capture-pass",
        "--plan",
        &plan.display().to_string(),
        "--content-dir",
        &empty.display().to_string(),
        "--session",
        "d-nosuchsession",
        "--json",
    ]);
    let refused = env.run("capture-pass, no session", cmd);
    assert!(!refused.status.success());
    let answer = json(&text(&refused.stdout));
    assert_eq!(answer["reason"], "display-gone", "{answer}");
    assert!(!empty.join("data/captures.json").exists());
}

// ---------------------------------------------------------------------------
// run-script
// ---------------------------------------------------------------------------

#[test]
fn e2e_ah_desktop_run_script_via_guiassert() {
    let test = "e2e_ah_desktop_run_script_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    if which::which("node").is_err() {
        panic!("node is not on PATH (enter the Nix dev shell)");
    }
    let record = new_session(&mut env, &["--idle-timeout", "0"]);
    let id = record["id"].as_str().expect("id").to_string();
    let script = env.root().join("fill.js");
    fs::write(
        &script,
        r#"
const fields = await desktop.findElements({ role: 'text' });
await desktop.focus(fields[0].path);
const typed = await desktop.type('Ysolde Marrow');
const buttons = await desktop.findElements({ role: 'push button', name: 'submit' });
await desktop.doAction(buttons[0].path, 'click');
const shot = await desktop.screenshot('after-submit.png');
return { typed: typed.typed, buttons: buttons.length, shot: shot.path.endsWith('after-submit.png') };
"#,
    )
    .unwrap();
    let out_dir = env.root().join("artifacts");
    assert!(
        !has_label(&mut env, &id, "Submitted Ysolde Marrow"),
        "negative control"
    );
    let result = json(&env.ok(
        "run-script",
        &[
            "run-script",
            &script.display().to_string(),
            "--session",
            &id,
            "--output-dir",
            &out_dir.display().to_string(),
            "--json",
        ],
    ));
    assert_eq!(result["success"], true, "{result}");
    assert_eq!(result["output"]["typed"], 13, "{result}");
    assert_eq!(result["output"]["buttons"], 1, "{result}");
    assert_eq!(result["output"]["shot"], true, "{result}");
    // GuiAssert's own reading: the script's verbs ran in the session.
    assert_eq!(name_field_value(&mut env, &id), "Ysolde Marrow");
    assert!(has_label(&mut env, &id, "Submitted Ysolde Marrow"));
    let png = fs::read(out_dir.join("after-submit.png")).expect("the screenshot artifact");
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    assert!(
        result["artifacts"]["artifacts"].as_array().is_some_and(|a| a
            .iter()
            .any(|e| e["path"].as_str().is_some_and(|p| p.ends_with("after-submit.png")))),
        "{result}"
    );

    // Negative controls: XPath is the native API's and is refused here with
    // a clear error; a screenshot name cannot leave the artifact directory.
    let bad = env.root().join("bad.js");
    fs::write(&bad, "await desktop.findElements({ xpath: '//button' });").unwrap();
    let cmd = env.ah(&["run-script", &bad.display().to_string(), "--session", &id]);
    let refused = env.run("run-script with xpath", cmd);
    assert!(!refused.status.success());
    assert!(
        text(&refused.stderr).contains("XPath is not supported"),
        "{}",
        text(&refused.stderr)
    );
    let escape = env.root().join("escape.js");
    fs::write(&escape, "await desktop.screenshot('../outside.png');").unwrap();
    let cmd = env.ah(&[
        "run-script",
        &escape.display().to_string(),
        "--session",
        &id,
    ]);
    let escaped = env.run("run-script screenshot outside", cmd);
    assert!(!escaped.status.success());
    assert!(!env.root().join("outside.png").exists());
}

// ---------------------------------------------------------------------------
// Human cadence and motion
// ---------------------------------------------------------------------------

/// Put a tee in front of the fixture's `serve --stdio` (see the module
/// docs): every request line the binding sends is appended to `requests`.
fn tee_serve_requests(env: &mut Env) -> PathBuf {
    let requests = env.root().join("serve-requests.ndjson");
    let shim = env.root().join("guiassert-tee");
    let quote = |p: &Path| format!("'{}'", p.display().to_string().replace('\'', r"'\''"));
    ah_test_process_tree::write_executable(
        &shim,
        format!(
            "#!/bin/sh\ncase \" $* \" in\n  *' serve '*) tee -a {log} | {fixture} \"$@\" ;;\n  *) exec {fixture} \"$@\" ;;\nesac\n",
            log = quote(&requests),
            fixture = quote(&env.fixture),
        ),
    )
    .unwrap();
    env.guiassert = shim;
    requests
}

/// The verbs of the `run` requests logged so far, in order (`type`, `key`,
/// `move`, …), and their argv.
fn logged_runs(requests: &Path) -> Vec<(String, Vec<String>)> {
    fs::read_to_string(requests)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|r| r["op"] == "run")
        .filter_map(|r| {
            let argv: Vec<String> = r["argv"]
                .as_array()?
                .iter()
                .filter_map(|a| a.as_str().map(str::to_string))
                .collect();
            // The verb follows the global flags (`--contract 1`, …).
            let verb = argv
                .iter()
                .enumerate()
                .find(|(i, a)| !a.starts_with("--") && (*i == 0 || !argv[i - 1].starts_with("--")))
                .map(|(_, a)| a.clone())?;
            Some((verb, argv))
        })
        .collect()
}

#[test]
fn e2e_ah_desktop_human_cadence_via_guiassert() {
    let test = "e2e_ah_desktop_human_cadence_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    let record = new_session(&mut env, &["--idle-timeout", "0"]);
    let id = record["id"].as_str().expect("id").to_string();
    let requests = tee_serve_requests(&mut env);
    let count = |verb: &str| logged_runs(&requests).iter().filter(|(v, _)| v == verb).count();

    // Typing: one `type` per character, 200 ms apart (60 wpm, no jitter, no
    // typos), over serve (chosen automatically for a cadenced verb).
    env.ok("focus the field", &["focus", "--session", &id, NAME_FIELD]);
    let started = Instant::now();
    let typed = json(&env.ok(
        "type --cadence",
        &[
            "type",
            "--session",
            &id,
            "--json",
            "--cadence",
            r#"{"target_wpm":60,"jitter":0,"typo_rate":0}"#,
            "Tamsin",
        ],
    ));
    let elapsed = started.elapsed();
    assert_eq!(typed["data"]["cadence"]["keystrokes"], 6, "{typed}");
    assert!(
        !typed.to_string().contains("Tamsin"),
        "the text is never echoed"
    );
    assert_eq!(count("type"), 6, "one serve request per character");
    // The characters travel on the request's standard input, never in its
    // argv (spec "Secrets are not echoed").
    for (verb, argv) in logged_runs(&requests) {
        if verb == "type" {
            assert!(argv.iter().any(|a| a == "--stdin"), "{argv:?}");
            assert!(
                !argv.iter().any(|a| a.len() == 1 && "Tamsin".contains(a.as_str())),
                "a typed character in argv: {argv:?}"
            );
        }
    }
    assert!(
        elapsed >= Duration::from_millis(5 * 190),
        "five inter-keystroke delays of 200 ms: {elapsed:?}"
    );
    assert_eq!(name_field_value(&mut env, &id), "Tamsin");

    // Every alphanumeric gets a typo, each corrected with BackSpace: the
    // field still holds exactly the text.
    env.ok(
        "clear the field",
        &["action", "--session", &id, NAME_FIELD, "clear"],
    );
    let before = count("key");
    let typos = json(&env.ok(
        "type --cadence with typos",
        &[
            "type",
            "--session",
            &id,
            "--json",
            "--cadence",
            r#"{"target_wpm":600,"jitter":0,"typo_rate":1}"#,
            "Oriel",
        ],
    ));
    assert_eq!(typos["data"]["cadence"]["typos"], 5, "{typos}");
    assert_eq!(count("key") - before, 5, "a BackSpace per typo");
    assert_eq!(name_field_value(&mut env, &id), "Oriel");

    // Negative control: without --cadence the text is one `type` request.
    env.ok(
        "clear the field again",
        &["action", "--session", &id, NAME_FIELD, "clear"],
    );
    let types_before = count("type");
    env.ok("type without cadence", &["type", "--session", &id, "Quill"]);
    assert_eq!(
        count("type"),
        types_before,
        "a one-shot verb uses the CLI transport"
    );
    assert_eq!(name_field_value(&mut env, &id), "Quill");

    // On the CLI transport, `strict` is refused and best-effort is unpaced.
    let mut cmd = env.ah(&[
        "type",
        "--session",
        &id,
        "--cadence",
        r#"{"backend":"strict"}"#,
        "x",
    ]);
    cmd.env("AH_GUIASSERT_TRANSPORT", "cli");
    let strict = env.run("strict cadence on the CLI transport", cmd);
    assert!(!strict.status.success());
    assert!(
        text(&strict.stderr).contains("strict"),
        "{}",
        text(&strict.stderr)
    );
    assert_eq!(
        name_field_value(&mut env, &id),
        "Quill",
        "nothing was typed"
    );
    let mut cmd = env.ah(&["type", "--session", &id, "--cadence", "{}", "!"]);
    cmd.env("AH_GUIASSERT_TRANSPORT", "cli");
    let best = env.run("best-effort cadence on the CLI transport", cmd);
    assert!(best.status.success(), "{}", text(&best.stderr));
    assert!(
        text(&best.stderr).contains("unpaced"),
        "{}",
        text(&best.stderr)
    );
    assert_eq!(name_field_value(&mut env, &id), "Quill!");
    let cmd = env.ah(&["type", "--session", &id, "--cadence", "human", "x"]);
    let invalid = env.run("invalid cadence", cmd);
    assert!(!invalid.status.success());
    assert!(text(&invalid.stderr).contains("invalid --cadence"));

    // Click motion: a curved approach of `move` requests, then the click,
    // which presses Submit (GuiAssert's tree shows the status label).
    let found = json(&env.ok(
        "find Submit",
        &["find", "--session", &id, "--role", "push button", "--json"],
    ));
    let bounds = found[0]["bounds"].as_array().expect("bounds").clone();
    let cx = (bounds[0].as_f64().unwrap() + bounds[2].as_f64().unwrap() / 2.0).round() as i64;
    let cy = (bounds[1].as_f64().unwrap() + bounds[3].as_f64().unwrap() / 2.0).round() as i64;
    assert!(
        !has_label(&mut env, &id, "Submitted Quill!"),
        "negative control"
    );
    let moves_before = count("move");
    env.ok(
        "click --motion",
        &[
            "click",
            "--session",
            &id,
            "--motion",
            r#"{"curve":"linear","duration_ms":[150,150],"overshoot_rate":0,"endpoint_jitter_px":0}"#,
            &cx.to_string(),
            &cy.to_string(),
        ],
    );
    let runs = logged_runs(&requests);
    assert!(
        count("move") - moves_before >= 5,
        "a path of moves: {runs:?}"
    );
    assert_eq!(
        runs.last().map(|(v, _)| v.as_str()),
        Some("click"),
        "then the click"
    );
    assert!(has_label(&mut env, &id, "Submitted Quill!"));

    // Drag motion: one `drag --path` with the path's duration.
    env.ok(
        "drag --motion",
        &[
            "drag",
            "--session",
            &id,
            "--from",
            "150,300",
            "--to",
            "450,320",
            "--motion",
            r#"{"duration_ms":[200,200],"overshoot_rate":0}"#,
        ],
    );
    let runs = logged_runs(&requests);
    let (_, argv) = runs.last().expect("the drag");
    assert!(argv.contains(&"drag".to_string()), "{argv:?}");
    let flag =
        |name: &str| argv.iter().position(|a| a == name).and_then(|i| argv.get(i + 1)).cloned();
    assert!(
        flag("--path").is_some_and(|p| p.split(';').count() >= 3),
        "{argv:?}"
    );
    assert_eq!(flag("--duration-ms").as_deref(), Some("200"), "{argv:?}");
}

// ---------------------------------------------------------------------------
// Refusals instead of native fallbacks
// ---------------------------------------------------------------------------

/// The ids of GuiAssert's sessions, read by GuiAssert.
fn guiassert_session_ids(env: &mut Env) -> Vec<String> {
    let (code, listed) = env.guiassert("session-list", &["session-list"]);
    assert_eq!(code, Some(0), "{listed}");
    listed["data"]["sessions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s["id"].as_str().map(str::to_string))
        .collect()
}

/// `--new` asks the native lifecycle for a fresh session; on the GuiAssert
/// substrate it is refused with a clear error by every verb that has it, and
/// nothing is started or typed. Positive control: the same verbs without
/// `--new` run in the named session.
#[test]
fn e2e_ah_desktop_new_flag_is_refused_via_guiassert() {
    let test = "e2e_ah_desktop_new_flag_is_refused_via_guiassert";
    let Some(mut env) = Env::new_isolated(test) else {
        return;
    };
    let record = new_session(&mut env, &["--idle-timeout", "0"]);
    let id = record["id"].as_str().expect("id").to_string();
    let sessions_before = guiassert_session_ids(&mut env);
    let field_before = name_field_value(&mut env, &id);
    let shot = env.root().join("new-shot.png").display().to_string();
    let script = env.root().join("noop.js");
    fs::write(&script, "return 1;").unwrap();
    let script = script.display().to_string();
    let refused_verbs: Vec<Vec<&str>> = vec![
        vec!["type", "--new", "Fennick"],
        vec!["tree", "--new", "--json"],
        vec!["find", "--new", "--role", "text"],
        vec!["focus", "--new", NAME_FIELD],
        vec!["click", "--new", "10", "10"],
        vec!["screenshot", "--new", "--output", &shot],
        vec!["run-script", &script, "--new"],
    ];
    for args in &refused_verbs {
        let mut cmd = env.ah(args);
        cmd.env("AH_DESKTOP_SESSION", &id);
        let out = env.run(&format!("{} --new", args[0]), cmd);
        assert!(!out.status.success(), "{args:?} must be refused");
        let stderr = text(&out.stderr);
        assert!(
            stderr.contains("--new is not supported on the GuiAssert desktop substrate"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(
        guiassert_session_ids(&mut env),
        sessions_before,
        "no session was started"
    );
    assert_eq!(
        name_field_value(&mut env, &id),
        field_before,
        "nothing typed"
    );
    assert!(!Path::new(&shot).exists(), "nothing captured");
    let list = json(&env.ok("session list", &["session", "list", "--json"]));
    assert_eq!(list["sessions"].as_array().map(Vec::len), Some(1), "{list}");

    // Positive control: without --new the verb runs in the named session.
    env.ok("type without --new", &["type", "--session", &id, "Fennick"]);
    assert_eq!(
        name_field_value(&mut env, &id),
        format!("{field_before}Fennick")
    );
}

// ---------------------------------------------------------------------------
// JSON results (specs/CLI/desktop.md § "JSON results")
// ---------------------------------------------------------------------------

/// The `--json` result of each verb that has a native counterpart carries
/// the fields the native verb reports, with the same names and values, so a
/// caller that read them before GuiAssert became the Linux default keeps
/// working: `launch` (`launched`, `args`, `pid`, `launch_method`, `app_name`,
/// `app_id`), `type` (`length`; never the text), `key` (`key`), `click`
/// (`x`, `y`, `button`), `scroll` (`x`, `y`, `direction`, `amount`), `drag`
/// (`from` / `to` as `{x, y}`), `action` (`path`, `action`) and `focus`
/// (`path`). GuiAssert's own report rides beside them (`app` / `window`,
/// `input`, `element`), and the launched process is GuiAssert's (its pid is
/// the one GuiAssert recorded the launch under).
#[test]
fn e2e_ah_desktop_json_results_carry_the_native_fields_via_guiassert() {
    let test = "e2e_ah_desktop_json_results_carry_the_native_fields_via_guiassert";
    let Some(mut env) = Env::new(test) else {
        return;
    };
    let data = |env: &mut Env, label: &str, args: &[&str]| -> Value {
        let result = json(&env.ok(label, args));
        assert_eq!(result["success"], true, "{label}: {result}");
        result["data"].clone()
    };

    let launch = data(
        &mut env,
        "launch",
        &[
            "launch",
            "--json",
            "--timeout",
            "2",
            "--",
            "/opt/invented/ledger-app",
            "--profile=demo",
        ],
    );
    assert_eq!(launch["launched"], "/opt/invented/ledger-app", "{launch}");
    assert_eq!(
        launch["args"],
        serde_json::json!(["--profile=demo"]),
        "{launch}"
    );
    assert_eq!(launch["launch_method"], "guiassert", "{launch}");
    let pid = launch["pid"].as_i64().expect("a numeric pid");
    assert_eq!(launch["app"]["pid"].as_i64(), Some(pid), "{launch}");
    assert_eq!(launch["app_name"], launch["app"]["name"], "{launch}");
    assert!(
        launch["app_name"].as_str().is_some_and(|n| !n.is_empty()),
        "{launch}"
    );
    assert_eq!(launch["app_id"], launch["window"]["appId"], "{launch}");
    assert!(
        env.state_dir().join(format!("fixture/launches/{pid}.json")).exists(),
        "GuiAssert recorded the launch under the reported pid"
    );

    let typed = data(&mut env, "type", &["type", "--json", "Brindle"]);
    assert_eq!(typed["length"], 7, "{typed}");
    assert_eq!(typed["input"]["kind"], "type", "{typed}");
    assert!(
        !typed.to_string().contains("Brindle"),
        "the text is not echoed: {typed}"
    );

    let key = data(&mut env, "key", &["key", "--json", "ctrl+a"]);
    assert_eq!(key["key"], "ctrl+a", "{key}");
    assert_eq!(key["input"]["kind"], "key", "{key}");

    let click = data(
        &mut env,
        "click",
        &["click", "--json", "--button", "right", "40", "60"],
    );
    assert_eq!(click["x"], 40.0, "{click}");
    assert_eq!(click["y"], 60.0, "{click}");
    assert_eq!(click["button"], "right", "{click}");
    assert_eq!(click["input"]["at"], serde_json::json!([40, 60]), "{click}");

    let scroll = data(
        &mut env,
        "scroll",
        &[
            "scroll",
            "--json",
            "--x",
            "50",
            "--y",
            "70",
            "--direction",
            "down",
            "--amount",
            "30",
        ],
    );
    assert_eq!(scroll["x"], 50.0, "{scroll}");
    assert_eq!(scroll["y"], 70.0, "{scroll}");
    assert_eq!(scroll["direction"], "down", "{scroll}");
    assert_eq!(scroll["amount"], 30, "{scroll}");
    assert_eq!(scroll["input"]["kind"], "scroll", "{scroll}");

    let drag = data(
        &mut env,
        "drag",
        &["drag", "--json", "--from", "10,20", "--to", "30,40"],
    );
    assert_eq!(
        drag["from"],
        serde_json::json!({"x": 10.0, "y": 20.0}),
        "{drag}"
    );
    assert_eq!(
        drag["to"],
        serde_json::json!({"x": 30.0, "y": 40.0}),
        "{drag}"
    );
    assert_eq!(drag["input"]["kind"], "drag", "{drag}");

    let focus = data(&mut env, "focus", &["focus", "--json", NAME_FIELD]);
    assert_eq!(focus["path"], NAME_FIELD, "{focus}");
    assert_eq!(focus["element"]["path"], NAME_FIELD, "{focus}");
    let action = data(
        &mut env,
        "action",
        &["action", "--json", NAME_FIELD, "focus"],
    );
    assert_eq!(action["path"], NAME_FIELD, "{action}");
    assert_eq!(action["action"], "focus", "{action}");
    assert_eq!(action["element"]["path"], NAME_FIELD, "{action}");
}

// ---------------------------------------------------------------------------
// Agent-owned sessions (`ah agent start --with-desktop`)
// ---------------------------------------------------------------------------

/// The `ah agent start --with-desktop` arguments the probe runs with. The
/// probe (`AH_AGENT_START_WITH_DESKTOP_PROBE`) builds the agent's desktop
/// lifecycle exactly as `ah agent start` does, prints the session id on its
/// first line and the environment the agent would receive on its second
/// (`{"set": {...}, "unset": [...]}`), holds the lifecycle for
/// `AH_AGENT_START_WITH_DESKTOP_PROBE_HOLD_MS`, then drops it as the agent's
/// exit does; no agent is run.
const AGENT_START: [&str; 9] = [
    "agent",
    "start",
    "--no-sandbox",
    "--agent",
    "acp",
    "--non-interactive",
    "--prompt",
    "probe desktop session",
    "--with-desktop",
];

/// A running probe: the child and the two lines it printed.
struct Probe {
    child: std::process::Child,
    session: String,
    env: Value,
}

fn spawn_probe(env: &Env, hold_ms: u64) -> Probe {
    use std::io::BufRead;
    let err_path = env.root().join(format!("probe-{}.err", uuid_like()));
    let mut cmd = env.ah_top();
    cmd.args(AGENT_START)
        .env("AH_AGENT_START_WITH_DESKTOP_PROBE", "1")
        .env(
            "AH_AGENT_START_WITH_DESKTOP_PROBE_HOLD_MS",
            hold_ms.to_string(),
        )
        .stdout(std::process::Stdio::piped())
        .stderr(fs::File::create(&err_path).expect("probe stderr file"));
    let mut child = cmd.spawn().expect("spawn the agent-start probe");
    let mut lines = std::io::BufReader::new(child.stdout.take().expect("piped stdout")).lines();
    let mut line = |what: &str| match lines.next() {
        Some(Ok(line)) => line,
        _ => panic!(
            "the probe printed no {what}: {}",
            fs::read_to_string(&err_path).unwrap_or_default()
        ),
    };
    let session = line("session id line");
    let env_line = line("environment line");
    Probe {
        child,
        session: session.trim().to_string(),
        env: json(&env_line),
    }
}

/// The direct children of `pid` (`/proc/<pid>/task/*/children`).
fn children_of(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    for task in fs::read_dir(format!("/proc/{pid}/task")).into_iter().flatten().flatten() {
        let children = fs::read_to_string(task.path().join("children")).unwrap_or_default();
        out.extend(children.split_whitespace().filter_map(|c| c.parse::<u32>().ok()));
    }
    out
}

/// Whether any live process runs `guiassert-fixture … serve` on `state_dir`
/// (the agent-owned session's daemon), so the tests can show none is left.
fn serve_daemon_running(state_dir: &Path) -> bool {
    let state = state_dir.display().to_string();
    fs::read_dir("/proc").into_iter().flatten().flatten().any(|entry| {
        let Some(pid) = entry.file_name().to_str().and_then(|p| p.parse::<u64>().ok()) else {
            return false;
        };
        let cmdline = fs::read(entry.path().join("cmdline")).unwrap_or_default();
        let args: Vec<String> = cmdline
            .split(|b| *b == 0)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect();
        args.iter().any(|a| a == "serve") && args.iter().any(|a| a == &state) && pid_alive(pid)
    })
}

/// Outside Linux `ah agent start --with-desktop` is refused, naming why, and
/// starts no desktop ([`Env::new_with_desktop`]). The probe the Linux tests
/// use does not exist there, so this is the real launch, which must fail
/// before any agent runs.
#[cfg(not(target_os = "linux"))]
#[test]
fn e2e_ah_agent_start_with_desktop_is_refused_outside_linux() {
    let test = "e2e_ah_agent_start_with_desktop_is_refused_outside_linux";
    let Some(mut env) = Env::new(test) else {
        return;
    };
    let mut cmd = env.ah_top();
    cmd.args(AGENT_START).stdin(std::process::Stdio::null());
    let refused = env.run("agent start --with-desktop", cmd);
    assert!(!refused.status.success(), "--with-desktop must be refused");
    assert!(
        text(&refused.stderr).contains("--with-desktop is only supported on Linux"),
        "{}",
        text(&refused.stderr)
    );
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);
}

/// `ah agent start --with-desktop` on the GuiAssert substrate owns an
/// agent-owned GuiAssert session (`--lifetime owner`, spec § "Sessions"):
/// while the agent runs, GuiAssert reports the session running with the
/// owner lifetime and the Agent Harbor id, the registry resolves it, the
/// agent's environment carries `Session.env` (minus `Session.envUnset`) and
/// Agent Harbor's targeting variables, and an `ah desktop` verb run with
/// exactly that environment lands in the session. When the agent exits, the
/// session, its registry entry, owner record and metadata, and the serve
/// daemon are gone.
#[test]
fn e2e_ah_agent_start_with_desktop_owns_a_guiassert_session() {
    let test = "e2e_ah_agent_start_with_desktop_owns_a_guiassert_session";
    let Some(mut env) = Env::new_with_desktop(test) else {
        return;
    };
    // Negative control: only `host` before the agent starts.
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);

    let mut probe = spawn_probe(&env, 10_000);
    let id = probe.session.clone();
    assert!(id.starts_with("d-"), "{id}");

    // GuiAssert's own reading: running, owner lifetime, named by the id.
    let (code, info) = env.guiassert(
        "session-info of the agent's desktop",
        &["session-info", &id],
    );
    assert_eq!(code, Some(0), "{info}");
    let session = &info["data"]["session"];
    assert_eq!(session["state"], "running", "{info}");
    assert_eq!(session["lifetime"], "owner", "{info}");
    assert_eq!(session["kind"], "headless", "{info}");

    // The registry resolves it like any GuiAssert-backed session.
    let record = json(&env.ok("session info", &["session", "info", &id, "--json"]));
    assert_eq!(record["guiassertSession"], id.as_str(), "{record}");
    assert_eq!(record["state"], "ready", "{record}");
    assert_eq!(
        record["idle_timeout_seconds"], 0,
        "never idle-reaped: {record}"
    );
    assert_eq!(
        record["pid"].as_u64(),
        Some(u64::from(probe.child.id())),
        "{record}"
    );
    let private = env.root().join("metadata/guiassert-ah");
    let owner_record = private.join(format!("owner-{id}.json"));
    assert!(
        owner_record.exists(),
        "the owner record names the agent process"
    );
    let metadata = env.root().join(format!("metadata/{id}.json"));
    assert!(metadata.exists(), "the session metadata is written");

    // The agent's environment: every Session.env variable, Agent Harbor's
    // targeting variables, and Session.envUnset (none of it also set).
    let set = probe.env["set"].as_object().expect("set").clone();
    let unset: Vec<String> = probe.env["unset"]
        .as_array()
        .expect("unset")
        .iter()
        .filter_map(|v| v.as_str().map(str::to_string))
        .collect();
    let session_env = session["env"].as_object().expect("Session.env");
    assert!(!session_env.is_empty(), "{info}");
    for (key, value) in session_env {
        assert_eq!(
            set.get(key),
            Some(value),
            "Session.env {key} reaches the agent"
        );
    }
    assert_eq!(set["AH_DESKTOP_SESSION"], id.as_str());
    assert_eq!(set["AH_DESKTOP_SUBSTRATE"], "guiassert");
    assert_eq!(
        set["AH_GUIASSERT_STATE_DIR"],
        env.state_dir().display().to_string().as_str()
    );
    assert_eq!(
        set["AH_AUTOMATION_SESSIONS_DIR"],
        env.root().join("runtime").display().to_string().as_str()
    );
    let expected_unset: Vec<String> = session["envUnset"]
        .as_array()
        .expect("Session.envUnset")
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|name| !set.contains_key(*name))
        .map(str::to_string)
        .collect();
    assert_eq!(unset, expected_unset);
    assert!(unset.iter().all(|name| !set.contains_key(name)));

    // An `ah desktop` verb with the agent's environment and no --session
    // targets the agent's desktop, not `host` (negative control).
    let host_before = name_field_value(&mut env, "host");
    let mut cmd = Command::new(&env.ah);
    cmd.env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", env.root().join("ah-home"))
        .env("GUIASSERT_BACKEND", "fixture")
        .envs(set.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())))
        .current_dir(env.root())
        .args(["desktop", "type", "Quillon"]);
    let typed = env.run("type with the agent's environment", cmd);
    assert!(typed.status.success(), "{}", text(&typed.stderr));
    assert_eq!(name_field_value(&mut env, &id), "Quillon");
    assert_eq!(name_field_value(&mut env, "host"), host_before);

    // The agent exits: everything it owned is gone.
    let status = probe.child.wait().expect("wait for the probe");
    assert!(status.success(), "the probe exits cleanly: {status}");
    let (code, gone) = env.guiassert("session-info after the agent", &["session-info", &id]);
    assert_eq!(code, Some(3), "the agent's desktop is stopped: {gone}");
    let list = json(&env.ok(
        "session list after the agent",
        &["session", "list", "--json"],
    ));
    assert_eq!(list["sessions"].as_array().map(Vec::len), Some(0), "{list}");
    assert!(!owner_record.exists(), "the owner record is forgotten");
    assert!(!metadata.exists(), "the metadata is removed");
    assert!(
        !serve_daemon_running(&env.state_dir()),
        "no serve daemon is left"
    );
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);
}

/// An agent process killed with SIGKILL runs none of its teardown. Its
/// GuiAssert session still ends: the serve daemon's standard input closes
/// with the agent, and GuiAssert stops the connection's owner sessions
/// (GuiAssert spec §8.7), with no Agent Harbor command run. And when the
/// daemon dies with the agent before it can (both killed), the owner record
/// makes the session an orphan that the next `session list` stops.
#[test]
fn e2e_ah_agent_start_with_desktop_sigkill_stops_its_guiassert_session() {
    let test = "e2e_ah_agent_start_with_desktop_sigkill_stops_its_guiassert_session";
    let Some(mut env) = Env::new_with_desktop(test) else {
        return;
    };
    let kill = |pid: u32| {
        let killed = Command::new("kill").args(["-KILL", &pid.to_string()]).status().expect("kill");
        assert!(killed.success(), "kill -KILL {pid}");
    };

    // 1. The agent alone is killed: the daemon stops the session.
    let mut probe = spawn_probe(&env, 120_000);
    let id = probe.session.clone();
    let (code, info) = env.guiassert("before the kill", &["session-info", &id]);
    assert_eq!(code, Some(0), "{info}");
    assert_eq!(info["data"]["session"]["state"], "running", "{info}");
    kill(probe.child.id());
    let _ = probe.child.wait();
    wait_for(
        "GuiAssert to stop the killed agent's owner session",
        Duration::from_secs(15),
        || env.guiassert("after the kill", &["session-info", &id]).0 == Some(3),
    );
    wait_for("the serve daemon to exit", Duration::from_secs(10), || {
        !serve_daemon_running(&env.state_dir())
    });

    // 2. The agent and its daemon are both killed: nothing stopped the
    //    session (negative control), until the orphan sweep does.
    let mut probe = spawn_probe(&env, 120_000);
    let id = probe.session.clone();
    let daemons = children_of(probe.child.id());
    assert!(!daemons.is_empty(), "the serve daemon is the agent's child");
    for daemon in &daemons {
        kill(*daemon);
    }
    kill(probe.child.id());
    let _ = probe.child.wait();
    wait_for("the daemon to die", Duration::from_secs(10), || {
        daemons.iter().all(|d| !pid_alive(u64::from(*d)))
    });
    let (code, info) = env.guiassert("orphan before the sweep", &["session-info", &id]);
    assert_eq!(code, Some(0), "{info}");
    assert_eq!(info["data"]["session"]["state"], "running", "{info}");
    let owner_record = env.root().join(format!("metadata/guiassert-ah/owner-{id}.json"));
    assert!(owner_record.exists());
    let list = json(&env.ok("session list (sweep)", &["session", "list", "--json"]));
    assert_eq!(list["sessions"].as_array().map(Vec::len), Some(0), "{list}");
    let (code, gone) = env.guiassert("orphan after the sweep", &["session-info", &id]);
    assert_eq!(code, Some(3), "the sweep stopped the orphan: {gone}");
    assert!(!owner_record.exists());
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);
}

/// The agent-owned session on each substrate: with the native substrate
/// selected (the native `mock` backend, as the native desktop-session tests
/// run it) `--with-desktop` creates its native session and starts no
/// GuiAssert session; a `mock` backend under GuiAssert is refused with the
/// same clear error as `session new`, and starts nothing.
#[test]
fn e2e_ah_agent_start_with_desktop_native_opt_out() {
    let test = "e2e_ah_agent_start_with_desktop_native_opt_out";
    let Some(mut env) = Env::new_with_desktop(test) else {
        return;
    };
    let probe = |env: &Env| {
        let mut cmd = env.ah_top();
        cmd.args(AGENT_START)
            .env("AH_AGENT_START_WITH_DESKTOP_PROBE", "1")
            .env("AH_AGENT_START_WITH_DESKTOP_PROBE_HOLD_MS", "0")
            .env("AH_DESKTOP_SESSION_BACKEND", "mock");
        cmd
    };

    let refused = env.run("agent start --with-desktop, guiassert + mock", probe(&env));
    assert!(!refused.status.success());
    let stderr = text(&refused.stderr);
    assert!(
        stderr.contains("AH_DESKTOP_SESSION_BACKEND=mock"),
        "{stderr}"
    );
    assert_eq!(guiassert_session_ids(&mut env), vec!["host".to_string()]);

    let mut native = probe(&env);
    native.env("AH_DESKTOP_SUBSTRATE", "native");
    let created = env.run("agent start --with-desktop, native", native);
    assert!(created.status.success(), "{}", text(&created.stderr));
    let stdout = text(&created.stdout);
    let first = stdout.lines().next().unwrap_or_default();
    assert!(first.starts_with("d-"), "the native session id: {stdout}");
    assert_eq!(
        guiassert_session_ids(&mut env),
        vec!["host".to_string()],
        "the native session is not GuiAssert's"
    );
}

/// A real `ah agent start --with-desktop` launch (the spawn+wait path, no
/// probe): the agent process itself receives `Session.env` and Agent
/// Harbor's targeting variables, and **none** of `Session.envUnset`, even
/// though the launching process has them set (here to invented host values),
/// and its desktop MCP server configuration is loaded and handed to it
/// (`--mcp-config`). When the agent exits its GuiAssert session is stopped.
///
/// The agent is a `#!/bin/sh` stand-in behind the production
/// `AH_CLAUDE_BINARY` override (mock justification: the property is the
/// environment the launch hands its child, observable only from inside that
/// child; no LLM, credential or network is involved, and the API key is an
/// invented placeholder the script never uses). It records its environment
/// and arguments, then waits for the test to release it, so the test can read
/// the session's `env` / `envUnset` from GuiAssert while the agent runs.
/// The launch uses `--working-copy in-place --fs-snapshots disable
/// --no-monitoring`, so no snapshot, branch or database is touched.
#[test]
fn e2e_ah_agent_start_with_desktop_real_agent_never_inherits_env_unset() {
    let test = "e2e_ah_agent_start_with_desktop_real_agent_never_inherits_env_unset";
    let Some(mut env) = Env::new_with_desktop(test) else {
        return;
    };
    let root = env.root().to_path_buf();
    let bin = root.join("bin");
    let work = root.join("work");
    fs::create_dir_all(&bin).expect("bin dir");
    fs::create_dir_all(&work).expect("work dir");
    let agent_env = root.join("agent.env");
    let agent_args = root.join("agent.args");
    let release = root.join("release");
    let agent = bin.join("claude");
    ah_test_process_tree::write_executable(
        &agent,
        format!(
            "#!/bin/sh\n\
             case \"$1\" in --version) echo '1.2.3 (Claude Code)'; exit 0 ;; esac\n\
             printf '%s\\n' \"$*\" > '{args}.tmp' && mv '{args}.tmp' '{args}'\n\
             env > '{env}.tmp' && mv '{env}.tmp' '{env}'\n\
             i=0\n\
             while [ ! -e '{release}' ] && [ $i -lt 600 ]; do sleep 0.1; i=$((i+1)); done\n\
             exit 0\n",
            args = agent_args.display(),
            env = agent_env.display(),
            release = release.display(),
        ),
    )
    .expect("write the stand-in agent");

    // Every variable a GuiAssert session may name in envUnset, set in the
    // launching process to invented host values.
    const HOST_VALUES: [(&str, &str); 6] = [
        ("WAYLAND_DISPLAY", "wayland-host-77"),
        ("DISPLAY", ":77"),
        ("SWAYSOCK", "/run/invented/sway-77.sock"),
        ("AT_SPI_BUS_ADDRESS", "unix:path=/run/invented/at-spi-77"),
        ("NO_AT_BRIDGE", "1"),
        ("XDG_SESSION_TYPE", "x11"),
    ];
    let mut cmd = env.ah_top();
    cmd.args([
        "agent",
        "start",
        "--no-sandbox",
        "--agent",
        "claude",
        "--non-interactive",
        "--no-viewer",
        "--no-monitoring",
        "--working-copy",
        "in-place",
        "--fs-snapshots",
        "disable",
        "--with-desktop",
        "--prompt",
        "probe the desktop environment",
        "--cwd",
    ])
    .arg(&work)
    .current_dir(&work)
    .env("HOME", root.join("home"))
    .env("AH_CLAUDE_BINARY", &agent)
    .env("ANTHROPIC_API_KEY", "sk-ant-not-a-real-key")
    .env_remove("ANTHROPIC_AUTH_TOKEN")
    .env_remove("CLAUDE_CODE_OAUTH_TOKEN")
    .env_remove("AH_SESSION_ID")
    .env_remove("AH_TASK_MANAGER_SOCKET")
    .envs(HOST_VALUES)
    .stdin(std::process::Stdio::null())
    .stdout(fs::File::create(root.join("launch.out")).expect("stdout file"))
    .stderr(fs::File::create(root.join("launch.err")).expect("stderr file"));
    let mut launch = cmd.spawn().expect("spawn ah agent start");
    let launch_log = || {
        format!(
            "stdout: {}\nstderr: {}",
            fs::read_to_string(root.join("launch.out")).unwrap_or_default(),
            fs::read_to_string(root.join("launch.err")).unwrap_or_default()
        )
    };
    let deadline = Instant::now() + Duration::from_secs(60);
    while !agent_env.exists() {
        if let Ok(Some(status)) = launch.try_wait() {
            panic!(
                "the launch ended ({status}) before the agent ran\n{}",
                launch_log()
            );
        }
        assert!(
            Instant::now() < deadline,
            "the agent never ran\n{}",
            launch_log()
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let seen: std::collections::BTreeMap<String, String> = fs::read_to_string(&agent_env)
        .expect("agent env")
        .lines()
        .filter_map(|l| l.split_once('=').map(|(k, v)| (k.to_string(), v.to_string())))
        .collect();
    let id = seen.get("AH_DESKTOP_SESSION").cloned().unwrap_or_else(|| {
        panic!("the agent got no AH_DESKTOP_SESSION\n{}", launch_log());
    });
    assert_eq!(
        seen.get("AH_DESKTOP_SUBSTRATE").map(String::as_str),
        Some("guiassert")
    );

    // GuiAssert's own reading of the agent's session, while the agent runs.
    let (code, info) = env.guiassert(
        "session-info of the agent's desktop",
        &["session-info", &id],
    );
    assert_eq!(code, Some(0), "{info}");
    let session = &info["data"]["session"];
    assert_eq!(session["lifetime"], "owner", "{info}");
    let session_env = session["env"].as_object().expect("Session.env");
    for (key, value) in session_env {
        assert_eq!(
            seen.get(key).map(String::as_str),
            value.as_str(),
            "Session.env {key} reaches the agent"
        );
    }
    let unset: Vec<String> = session["envUnset"]
        .as_array()
        .expect("Session.envUnset")
        .iter()
        .filter_map(|v| v.as_str())
        .filter(|name| !session_env.contains_key(*name))
        .map(str::to_string)
        .collect();
    // Not vacuous: the launching process had at least one of them set.
    let covered: Vec<&String> =
        unset.iter().filter(|name| HOST_VALUES.iter().any(|(k, _)| k == name)).collect();
    assert!(
        !covered.is_empty(),
        "envUnset {unset:?} names none of the host variables this test sets"
    );
    for name in &unset {
        assert!(
            !seen.contains_key(name),
            "Session.envUnset {name} reached the agent as {:?}",
            seen.get(name)
        );
    }
    // The host values that are neither set by the session nor unset still
    // reach the agent (positive control: the launch does pass the parent's
    // environment through).
    for (key, value) in HOST_VALUES {
        if !unset.iter().any(|n| n == key) && !session_env.contains_key(key) {
            assert_eq!(seen.get(key).map(String::as_str), Some(value), "{key}");
        }
    }
    // The desktop MCP server configuration is loaded and handed over.
    let args = fs::read_to_string(&agent_args).expect("agent args");
    assert!(
        args.contains("--mcp-config"),
        "the agent got no MCP config: {args}"
    );

    fs::write(&release, b"").expect("release the agent");
    let deadline = Instant::now() + Duration::from_secs(60);
    let status = loop {
        if let Some(status) = launch.try_wait().expect("wait") {
            break status;
        }
        if Instant::now() > deadline {
            let _ = launch.kill();
            panic!("the launch did not end after the agent\n{}", launch_log());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        status.success(),
        "the launch succeeds: {status}\n{}",
        launch_log()
    );
    let (code, gone) = env.guiassert("session-info after the agent", &["session-info", &id]);
    assert_eq!(code, Some(3), "the agent's desktop is stopped: {gone}");
}

/// A name unique within this process, for per-probe log files.
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}
