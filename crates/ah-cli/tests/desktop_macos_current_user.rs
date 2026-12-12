// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! macOS current-user desktop automation, end to end (Computer-Use M3.a).
//!
//! Every test here drives the **public** `ah desktop` command surface against a
//! **real** Appium Mac2 session attached to the **real** AppKit fixture running
//! in this machine's login session. Nothing is mocked and no in-process hook is
//! used: the fixture is a separate `.app` process, the automation server is a
//! separate `appium` process, and the only thing these tests touch is the `ah`
//! binary's argv and stdout. That is what makes them able to fail for the
//! reasons the milestone cares about.
//!
//! # Preconditions, and why a missing one is a hard failure
//!
//! These tests need a macOS GUI login session, the Accessibility privilege, an
//! Xcode toolchain, and macOS Automation Mode. A machine without them cannot
//! run macOS UI automation at all. They are asserted up front with an
//! actionable message rather than silently skipped — a skipped macOS UI test is
//! indistinguishable from a passing one in CI output, which is exactly how this
//! milestone's contract would rot.
//!
//! # Why the fixture bundle is built under `target/`, not a temp dir
//!
//! Measured while bringing this up: Appium Mac2 resolves the target through
//! `XCUIApplication(bundleIdentifier:)`, which asks LaunchServices. A bundle
//! under `/private/tmp` is registered by `lsregister` and resolvable by
//! `osascript`, yet Mac2 still fails the session with
//! `The app representing dev.agentharbor.computer-use.fixture.appkit could not
//! be found.` The identical bundle copied under the user's home resolves
//! immediately. So the fixture is built below the workspace `target/`
//! directory, which is where a build artifact belongs anyway.

#![cfg(target_os = "macos")]
#![allow(clippy::disallowed_methods)] // tests write diagnostics to stdout/stderr

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_domain_types::desktop_protocol::AccessibilityNode;
use serde_json::Value;

/// The dev shell puts nixpkgs' coreutils ahead of `/usr/bin`, and these tools
/// are all BSD-only in the form they are used here: GNU `stat` has no `-f`
/// format, and `pgrep`/`pkill`/`open` have no GNU equivalent at all. Address
/// them absolutely so the tests do not depend on PATH order.
const SYSTEM_STAT: &str = "/usr/bin/stat";
const SYSTEM_PS: &str = "/bin/ps";
const SYSTEM_OPEN: &str = "/usr/bin/open";
const SYSTEM_KILL: &str = "/bin/kill";

const FIXTURE_APP_NAME: &str = "Agent Harbor Test Fixture";

static LOG_COUNTER: AtomicUsize = AtomicUsize::new(0);

// ---------------------------------------------------------------------------
// Paths
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    // crates/ah-cli -> crates -> <root>
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("ah-cli lives two levels below the workspace root")
        .to_path_buf()
}

fn fixture_source_dir() -> PathBuf {
    repo_root().join("fixtures/computer-use/appkit")
}

fn fixture_build_dir() -> PathBuf {
    repo_root().join("target/computer-use-fixtures/appkit")
}

// ---------------------------------------------------------------------------
// Preconditions
// ---------------------------------------------------------------------------

/// Assert every macOS precondition macOS UI automation needs, or fail loudly.
fn require_macos_ui_automation_preconditions() {
    use ah_process_output::ReliableOutput;
    let console_user = Command::new(SYSTEM_STAT)
        .args(["-f", "%Su", "/dev/console"])
        .reliable_output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string())
        .unwrap_or_default();
    let me = std::env::var("USER").unwrap_or_default();
    assert!(
        !console_user.is_empty() && console_user == me,
        "macOS UI automation needs a GUI login session owned by this user \
         (console user is {console_user:?}, this user is {me:?}). \
         Log in at the console and re-run."
    );

    let automation_mode = Command::new("/usr/bin/automationmodetool")
        .reliable_output()
        .expect("run automationmodetool");
    let automation_mode = String::from_utf8_lossy(&automation_mode.stdout).to_string();
    assert!(
        automation_mode.contains("DOES NOT REQUIRE user authentication"),
        "macOS Automation Mode still requires interactive authentication, so the \
         WebDriverAgentMac XCTest runner will time out with \
         `Timed out while enabling automation mode`. Run:\n\
         \n    sudo automationmodetool enable-automationmode-without-authentication\n\
         \nautomationmodetool reported:\n{automation_mode}"
    );

    let xcodebuild = Command::new("xcodebuild")
        .arg("-version")
        .reliable_output()
        .expect("run xcodebuild (the dev-bin shim must be on PATH)");
    assert!(
        xcodebuild.status.success(),
        "`xcodebuild -version` failed; Appium Mac2 builds WebDriverAgentMac with it.\n\
         stdout: {}\nstderr: {}",
        String::from_utf8_lossy(&xcodebuild.stdout),
        String::from_utf8_lossy(&xcodebuild.stderr)
    );

    assert!(
        which::which("appium").is_ok(),
        "`appium` is not on PATH; run these tests inside the Nix dev shell, which \
         pins Appium and the Mac2 driver."
    );
}

// ---------------------------------------------------------------------------
// The fixture application
// ---------------------------------------------------------------------------

/// A running AppKit fixture process, torn down on drop.
///
/// It is identified by the PID it got and that PID's start time, and only
/// that process is ever signalled: a test kills only the PIDs it started,
/// never by name or command-line pattern (this used to
/// `pkill -f Fixture.app/Contents/MacOS/fixture`, which reaches every
/// worktree's fixture and anything whose command line mentions the path).
struct FixtureApp {
    pid: u32,
    start: String,
    executable: PathBuf,
}

impl FixtureApp {
    /// Build, register and launch the AppKit fixture.
    fn launch() -> Self {
        use ah_process_output::ReliableOutput;
        let source = fixture_source_dir();
        let app_dir = fixture_build_dir().join("Fixture.app");
        let macos_dir = app_dir.join("Contents/MacOS");
        fs::create_dir_all(&macos_dir).expect("create fixture bundle layout");
        fs::copy(
            source.join("Info.plist"),
            app_dir.join("Contents/Info.plist"),
        )
        .expect("copy fixture Info.plist");

        // Built exactly the way tests/computer-use/smoke_all_fixture_apps_*.sh
        // builds it: dev-shell clang, the Nix-pinned SDK, system frameworks
        // only, no Xcode toolchain.
        let build = Command::new("clang")
            .arg("-Wall")
            .arg("-o")
            .arg(macos_dir.join("fixture"))
            .arg(source.join("fixture.m"))
            .args(["-framework", "Cocoa", "-fobjc-arc"])
            .reliable_output()
            .expect("run clang to build the AppKit fixture");
        assert!(
            build.status.success(),
            "building the AppKit fixture failed:\n{}",
            String::from_utf8_lossy(&build.stderr)
        );

        // Make LaunchServices aware of the bundle so Mac2 can resolve
        // `appium:bundleId` to it.
        let lsregister = "/System/Library/Frameworks/CoreServices.framework/Frameworks/\
                          LaunchServices.framework/Support/lsregister";
        let registered = Command::new(lsregister)
            .arg("-f")
            .arg(&app_dir)
            .reliable_output()
            .expect("run lsregister");
        assert!(
            registered.status.success(),
            "registering the fixture bundle with LaunchServices failed:\n{}",
            String::from_utf8_lossy(&registered.stderr)
        );

        // A fixture an earlier, killed run of these tests left behind (its
        // record is in this worktree's build directory): Mac2 resolves the
        // bundle id to a running instance, which must be the one launched here.
        stop_recorded_fixture();
        let executable = app_dir
            .canonicalize()
            .expect("canonical fixture bundle path")
            .join("Contents/MacOS/fixture");
        let before = fixture_pids(&executable);

        let opened = Command::new(SYSTEM_OPEN)
            .arg("-n")
            .arg(&app_dir)
            .reliable_output()
            .expect("run open(1) to launch the fixture");
        assert!(
            opened.status.success(),
            "launching the fixture failed:\n{}",
            String::from_utf8_lossy(&opened.stderr)
        );

        // The instance `open -n` started: one running this exact executable
        // that was not running before.
        let pid = wait_for(Duration::from_secs(30), || {
            fixture_pids(&executable).into_iter().find(|pid| !before.contains(pid))
        })
        .expect("the AppKit fixture did not appear as a running process");
        let start = start_time(pid).expect("the AppKit fixture exited right after it started");
        fs::write(fixture_record(), format!("{pid} {start}")).expect("record the fixture's pid");
        Self {
            pid,
            start,
            executable,
        }
    }

    fn pid(&self) -> u32 {
        self.pid
    }

    fn is_alive(&self) -> bool {
        start_time(self.pid).as_deref() == Some(self.start.as_str())
    }

    /// The processes running this fixture's exact executable.
    fn instances(&self) -> Vec<u32> {
        fixture_pids(&self.executable)
    }
}

impl Drop for FixtureApp {
    fn drop(&mut self) {
        stop_process(self.pid, &self.start);
        let _ = fs::remove_file(fixture_record());
    }
}

/// Where a launched fixture records `<pid> <start time>`, so a later run can
/// stop one a killed run left behind (see [`stop_recorded_fixture`]).
fn fixture_record() -> PathBuf {
    fixture_build_dir().join("fixture.pid")
}

/// Stop the fixture instance the record names, if that PID still has the
/// recorded start time (and so is still that instance), then forget it.
fn stop_recorded_fixture() {
    let record = fixture_record();
    let Ok(text) = fs::read_to_string(&record) else {
        return;
    };
    if let Some((pid, start)) = text.trim().split_once(' ') {
        if let Ok(pid) = pid.parse::<u32>() {
            stop_process(pid, start);
        }
    }
    let _ = fs::remove_file(record);
}

/// `pid`'s start time as `ps -o lstart=` prints it, or `None` if it is not
/// running.
fn start_time(pid: u32) -> Option<String> {
    use ah_process_output::ReliableOutput;
    let out = Command::new(SYSTEM_PS)
        .args(["-o", "lstart=", "-p", &pid.to_string()])
        .reliable_output()
        .ok()?;
    let start = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !start.is_empty()).then_some(start)
}

/// The PIDs of the processes whose executable is exactly `executable`
/// (`ps -o comm=` is the full path a process was executed from on macOS).
/// Used to find the instance `open` started and to observe it, never to pick
/// processes to kill.
fn fixture_pids(executable: &Path) -> Vec<u32> {
    use ah_process_output::ReliableOutput;
    let Ok(out) = Command::new(SYSTEM_PS).args(["-axo", "pid=,comm="]).reliable_output() else {
        return Vec::new();
    };
    let wanted = executable.to_string_lossy();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, command) = line.trim_start().split_once(' ')?;
            (command.trim() == wanted).then(|| pid.parse().ok()).flatten()
        })
        .collect()
}

/// Stop `pid` (SIGTERM, then SIGKILL after 10 s) while it still has start
/// time `start`: the process a test started, never a PID reused since.
fn stop_process(pid: u32, start: &str) {
    let ours = || start_time(pid).as_deref() == Some(start);
    if !ours() {
        return;
    }
    let _ = Command::new(SYSTEM_KILL).args(["-TERM", &pid.to_string()]).status();
    if wait_for(Duration::from_secs(10), || (!ours()).then_some(())).is_none() && ours() {
        let _ = Command::new(SYSTEM_KILL).args(["-KILL", &pid.to_string()]).status();
    }
}

// ---------------------------------------------------------------------------
// The `ah desktop` harness
// ---------------------------------------------------------------------------

/// An isolated `ah desktop` environment plus the desktop session it created.
struct DesktopHarness {
    _tmp: tempfile::TempDir,
    runtime_dir: PathBuf,
    ah_home: PathBuf,
    metadata_dir: PathBuf,
    ah_bin: PathBuf,
    log_path: PathBuf,
    session_id: String,
}

impl DesktopHarness {
    /// Create a real, local macOS desktop session through `ah desktop session new`.
    fn new(test_name: &str) -> Self {
        require_macos_ui_automation_preconditions();

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let runtime_dir = tmp.path().join("runtime");
        let ah_home = tmp.path().join("ah-home");
        let metadata_dir = tmp.path().join("desktop-metadata");
        for dir in [&runtime_dir, &ah_home, &metadata_dir] {
            fs::create_dir_all(dir).expect("create harness dir");
        }

        let log_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("target/test-logs/desktop-macos-current-user");
        fs::create_dir_all(&log_dir).expect("create log dir");
        let ordinal = LOG_COUNTER.fetch_add(1, Ordering::SeqCst);
        let log_path = log_dir.join(format!("{test_name}-{}-{ordinal}.log", std::process::id()));
        fs::write(&log_path, format!("test={test_name}\n")).expect("create log");

        let mut harness = Self {
            _tmp: tmp,
            runtime_dir,
            ah_home,
            metadata_dir,
            ah_bin: assert_cmd::cargo::cargo_bin("ah"),
            log_path,
            session_id: String::new(),
        };

        let created = harness.run("session new", &["desktop", "session", "new", "--json"]);
        harness.assert_success("session new", &created);
        let payload: Value = serde_json::from_slice(&created.stdout)
            .expect("`ah desktop session new --json` must emit JSON");
        harness.session_id =
            payload["id"].as_str().expect("session JSON carries an id").to_string();
        harness
    }

    fn session_id(&self) -> &str {
        &self.session_id
    }

    fn command(&self) -> Command {
        let mut cmd = Command::new(&self.ah_bin);
        cmd.env("AH_AUTOMATION_SESSIONS_DIR", &self.runtime_dir)
            .env("AH_HOME", &self.ah_home)
            .env("AH_DAEMON_DB_PATH", self.ah_home.join("daemon.sqlite"))
            .env("AH_DESKTOP_SESSION_METADATA_DIR", &self.metadata_dir)
            // macOS has no isolated GUI session, so `local` is what the product
            // itself defaults to here. Set explicitly so an inherited value
            // cannot silently turn these into mock-backed tests.
            .env("AH_DESKTOP_SESSION_BACKEND", "local")
            .env_remove("AH_DESKTOP_SESSION");
        cmd
    }

    fn run(&self, label: &str, args: &[&str]) -> Output {
        use ah_process_output::ReliableOutput;
        let output = self
            .command()
            .args(args)
            .reliable_output()
            .unwrap_or_else(|err| panic!("spawn ah {}: {err}", args.join(" ")));
        self.log(label, args, &output);
        output
    }

    fn log(&self, label: &str, args: &[&str], output: &Output) {
        let mut file = fs::OpenOptions::new().append(true).open(&self.log_path).expect("open log");
        writeln!(file, "\n== {label}: ah {} ==", args.join(" ")).unwrap();
        writeln!(file, "status={}", output.status).unwrap();
        writeln!(file, "-- stdout --").unwrap();
        file.write_all(&output.stdout).unwrap();
        writeln!(file, "\n-- stderr --").unwrap();
        file.write_all(&output.stderr).unwrap();
        writeln!(file).unwrap();
    }

    fn assert_success(&self, label: &str, output: &Output) {
        assert!(
            output.status.success(),
            "{label} failed ({}); log={}\nstdout:\n{}\nstderr:\n{}",
            output.status,
            self.log_path.display(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// `ah desktop tree --app <fixture> --json`, parsed into the shared
    /// read-node contract.
    ///
    /// Deserializing into [`AccessibilityNode`] is itself part of the
    /// assertion: if macOS emitted a platform-specific shape instead of the
    /// contract Linux emits, this would fail to parse.
    fn read_tree(&self, label: &str) -> AccessibilityNode {
        let output = self.run(
            label,
            &[
                "desktop",
                "tree",
                "--app",
                FIXTURE_APP_NAME,
                "--session",
                self.session_id(),
                "--json",
            ],
        );
        self.assert_success(label, &output);
        serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
            panic!(
                "`ah desktop tree --json` must emit the shared AccessibilityNode contract: {err}\n\
                 stdout:\n{}",
                String::from_utf8_lossy(&output.stdout)
            )
        })
    }

    /// Try to read the tree, returning the raw output rather than asserting.
    fn try_read_tree(&self, label: &str) -> Output {
        self.run(
            label,
            &[
                "desktop",
                "tree",
                "--app",
                FIXTURE_APP_NAME,
                "--session",
                self.session_id(),
                "--json",
            ],
        )
    }

    fn failure_context(&self) -> String {
        format!("log={}", self.log_path.display())
    }
}

impl Drop for DesktopHarness {
    fn drop(&mut self) {
        use ah_process_output::ReliableOutput;
        if self.session_id.is_empty() {
            return;
        }
        let _ = self
            .command()
            .args(["desktop", "session", "kill", &self.session_id])
            .reliable_output();
    }
}

// ---------------------------------------------------------------------------
// Tree helpers
// ---------------------------------------------------------------------------

fn flatten(node: &AccessibilityNode) -> Vec<&AccessibilityNode> {
    let mut out = vec![node];
    let mut index = 0;
    while index < out.len() {
        let current: &AccessibilityNode = out[index];
        out.extend(current.children.iter());
        index += 1;
    }
    out
}

fn find_one<'a>(tree: &'a AccessibilityNode, role: &str, name: &str) -> &'a AccessibilityNode {
    let matches: Vec<_> = flatten(tree)
        .into_iter()
        .filter(|node| node.role == role && node.name == name)
        .collect();
    match matches.as_slice() {
        [node] => node,
        [] => panic!(
            "no `{role}` named `{name}` in the tree; present: {:?}",
            flatten(tree).iter().map(|n| (&n.role, &n.name)).collect::<Vec<_>>()
        ),
        many => panic!(
            "`{role}` named `{name}` is ambiguous: {} matches",
            many.len()
        ),
    }
}

fn status_text(tree: &AccessibilityNode) -> String {
    flatten(tree)
        .into_iter()
        .filter(|node| node.role == "label" && node.name.starts_with("Status: "))
        .map(|node| node.name.clone())
        .next()
        .unwrap_or_else(|| {
            panic!(
                "no `Status: …` label in the tree; labels present: {:?}",
                flatten(tree)
                    .iter()
                    .filter(|n| n.role == "label")
                    .map(|n| n.name.clone())
                    .collect::<Vec<_>>()
            )
        })
}

fn wait_for<T>(timeout: Duration, mut probe: impl FnMut() -> Option<T>) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = probe() {
            return Some(value);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Poll `ah desktop tree` until the fixture's status label reaches `expected`.
///
/// Reading through the public API in a loop is deliberate: the fixture updates
/// its label on the main thread in response to an event this test synthesized
/// from outside the process, so the only honest way to observe the change is a
/// follow-up accessibility read. No in-process callback is available and none
/// is used.
fn wait_for_status(harness: &DesktopHarness, label: &str, expected: &str) -> String {
    let observed = wait_for(Duration::from_secs(20), || {
        let text = status_text(&harness.read_tree(label));
        (text == expected).then_some(text)
    });
    observed.unwrap_or_else(|| {
        let actual = status_text(&harness.read_tree(label));
        panic!(
            "fixture status never became `{expected}`; last read `{actual}`; {}",
            harness.failure_context()
        )
    })
}

// ---------------------------------------------------------------------------
// M3.a verification: tree query
// ---------------------------------------------------------------------------

/// Computer-Use M3.a — `e2e_macos_current_user_tree_query_against_appkit_fixture`.
///
/// Launches the AppKit fixture in the current user session, calls
/// `desktop_get_tree` through the real Mac2 session, and asserts the normalized
/// tree matches the frozen golden contract at
/// `fixtures/computer-use/appkit/golden-contract.json` — root, labels, buttons,
/// role names and states.
///
/// The expectations are read out of that contract file rather than restated
/// here, so the test cannot drift away from the artifact that defines the
/// contract.
#[test]
fn e2e_macos_current_user_tree_query_against_appkit_fixture() {
    let fixture = FixtureApp::launch();
    let harness = DesktopHarness::new("tree_query_against_appkit_fixture");

    let contract: Value = serde_json::from_slice(
        &fs::read(fixture_source_dir().join("golden-contract.json"))
            .expect("read the AppKit golden contract"),
    )
    .expect("the AppKit golden contract is valid JSON");

    let tree = harness.read_tree("tree");

    // --- root ---
    assert_eq!(
        tree.role,
        contract["tree"]["role"].as_str().unwrap(),
        "root role must match the golden contract; {}",
        harness.failure_context()
    );
    assert_eq!(
        tree.name,
        contract["tree"]["name"].as_str().unwrap(),
        "root name must match the golden contract; {}",
        harness.failure_context()
    );

    // --- the window the contract describes ---
    let contract_window = &contract["tree"]["children"][0];
    let window = find_one(
        &tree,
        contract_window["role"].as_str().unwrap(),
        contract_window["name"].as_str().unwrap(),
    );

    // --- every child the contract names, with its states ---
    //
    // A subset/shape contract: the live tree additionally carries the two
    // "… Label" static texts, the window's close/zoom/minimise buttons and the
    // menu bar. The contract asserts what must be there, not what must not.
    for expected in contract_window["children"].as_array().unwrap() {
        let role = expected["role"].as_str().unwrap();
        let name = expected["name"].as_str().unwrap();
        let node = find_one(&tree, role, name);

        assert!(
            window.children.iter().any(|child| child.path == node.path),
            "`{role}` named `{name}` must be a child of the contract window; {}",
            harness.failure_context()
        );

        if let Some(states) = expected["states"].as_array() {
            for state in states {
                let state = state.as_str().unwrap();
                assert!(
                    node.states.iter().any(|actual| actual == state),
                    "`{role}` named `{name}` must report state `{state}`; it reports {:?}; {}",
                    node.states,
                    harness.failure_context()
                );
            }
        }
    }

    // --- required role vocabulary ---
    let produced_roles: Vec<&str> = flatten(&tree).iter().map(|n| n.role.as_str()).collect();
    for role in contract["requiredRoles"].as_array().unwrap() {
        let role = role.as_str().unwrap();
        assert!(
            produced_roles.contains(&role),
            "required role `{role}` is absent from the normalized tree; produced {:?}; {}",
            produced_roles,
            harness.failure_context()
        );
    }

    // --- the states the contract requires the platform to be able to express ---
    //
    // `enabled`, `disabled` and `focusable` all appear in the static tree.
    // `focused` is the fourth required state and does not: it is a property of
    // the moment, so it is asserted where it is actually produced, by
    // `e2e_macos_current_user_form_fill_and_shortcut`.
    let produced_states: Vec<&str> = flatten(&tree)
        .iter()
        .flat_map(|n| n.states.iter().map(String::as_str))
        .collect();
    for state in ["enabled", "disabled", "focusable"] {
        assert!(
            produced_states.contains(&state),
            "required state `{state}` is absent from the normalized tree; produced {:?}; {}",
            produced_states,
            harness.failure_context()
        );
    }

    // --- bounds are real screen geometry, not placeholders ---
    let login = find_one(&tree, "push button", "Login");
    let bounds = login.bounds.unwrap_or_else(|| {
        panic!(
            "the Login button must carry bounds; {}",
            harness.failure_context()
        )
    });
    assert!(
        bounds[2] > 0.0 && bounds[3] > 0.0,
        "the Login button must have a positive size, got {bounds:?}; {}",
        harness.failure_context()
    );

    assert!(
        fixture.is_alive(),
        "the fixture must survive a read; reads must never restart the target application"
    );
}

// ---------------------------------------------------------------------------
// M3.a verification: form fill and keyboard shortcut
// ---------------------------------------------------------------------------

/// Computer-Use M3.a — `e2e_macos_current_user_form_fill_and_shortcut`.
///
/// Fills the AppKit fixture's form through accessibility actions, triggers Save
/// through the production keyboard path, and asserts the fixture's status text
/// changes — every step through the public `ah desktop` CLI, and every
/// observation through a follow-up accessibility read.
///
/// Nothing here relies on an in-process callback. The fixture is a separate
/// process; the only channel into it is the automation stack, and the only
/// channel out of it is its accessibility tree.
#[test]
fn e2e_macos_current_user_form_fill_and_shortcut() {
    let fixture = FixtureApp::launch();
    let harness = DesktopHarness::new("form_fill_and_shortcut");

    let before = harness.read_tree("tree before");
    assert_eq!(
        status_text(&before),
        "Status: Ready",
        "the fixture must start in its Ready state; {}",
        harness.failure_context()
    );

    let username = find_one(&before, "text", "Username").path.clone();
    let password = find_one(&before, "password text", "Password").path.clone();

    // --- 1. write into the username field through an accessibility action ---
    let set_username = harness.run(
        "set username",
        &[
            "desktop",
            "action",
            &username,
            "set_value",
            "--value",
            "agent",
            "--app",
            FIXTURE_APP_NAME,
            "--session",
            harness.session_id(),
            "--json",
        ],
    );
    harness.assert_success("set username", &set_username);

    // --- 2. and into the password field, which is the secure one ---
    let set_password = harness.run(
        "set password",
        &[
            "desktop",
            "action",
            &password,
            "set_value",
            "--value",
            "hunter2",
            "--app",
            FIXTURE_APP_NAME,
            "--session",
            harness.session_id(),
            "--json",
        ],
    );
    harness.assert_success("set password", &set_password);

    let filled = harness.read_tree("tree after fill");
    assert_eq!(
        find_one(&filled, "text", "Username").value.as_deref(),
        Some("agent"),
        "the username field must read back what was written into it; {}",
        harness.failure_context()
    );
    // A secure field deliberately does not publish its plaintext; what it does
    // publish is that it now holds content. Asserting the bullets rather than
    // the password is the honest check, and it still fails if nothing was typed.
    let password_value =
        find_one(&filled, "password text", "Password").value.clone().unwrap_or_default();
    assert_eq!(
        password_value.chars().count(),
        "hunter2".len(),
        "the secure field must hold one obscured character per typed character, got \
         {password_value:?}; {}",
        harness.failure_context()
    );
    assert!(
        !password_value.contains("hunter2"),
        "a secure text field must not publish its plaintext; {}",
        harness.failure_context()
    );

    // --- 3. focus a control, and observe the `focused` state ---
    //
    // This is where the golden contract's fourth required state is produced.
    let focus = harness.run(
        "focus username",
        &[
            "desktop",
            "focus",
            &username,
            "--app",
            FIXTURE_APP_NAME,
            "--session",
            harness.session_id(),
            "--json",
        ],
    );
    harness.assert_success("focus username", &focus);

    let focused_tree = harness.read_tree("tree after focus");
    let focused = find_one(&focused_tree, "text", "Username");
    assert!(
        focused.states.iter().any(|state| state == "focused"),
        "the focused field must report the `focused` state, it reports {:?}; {}",
        focused.states,
        harness.failure_context()
    );

    // --- 4. activate Login through its accessibility action ---
    let login = find_one(&focused_tree, "push button", "Login").path.clone();
    let click = harness.run(
        "click login",
        &[
            "desktop",
            "action",
            &login,
            "click",
            "--app",
            FIXTURE_APP_NAME,
            "--session",
            harness.session_id(),
            "--json",
        ],
    );
    harness.assert_success("click login", &click);
    wait_for_status(&harness, "tree after login", "Status: Logged in");

    // --- 5. Save through the production keyboard path ---
    //
    // `ah desktop key cmd+s` synthesizes a real CGEvent key stroke. The fixture
    // has no handler for it; AppKit routes it to the Save menu item's key
    // equivalent, which is precisely the production path a user exercises.
    let key = harness.run(
        "cmd+s",
        &[
            "desktop",
            "key",
            "cmd+s",
            "--app",
            FIXTURE_APP_NAME,
            "--session",
            harness.session_id(),
            "--json",
        ],
    );
    harness.assert_success("cmd+s", &key);

    let saved = wait_for_status(&harness, "tree after save", "Status: Saved");
    assert_eq!(saved, "Status: Saved");

    assert!(
        fixture.is_alive(),
        "the fixture must survive the whole interaction; automation must not restart it"
    );
}

// ---------------------------------------------------------------------------
// M3.a verification: Appium restart recovery
// ---------------------------------------------------------------------------

/// Computer-Use M3.a — `e2e_macos_current_user_driver_restart_recovers_cleanly`.
///
/// Creates a current-user macOS desktop session, performs one successful read,
/// stops the Appium server unexpectedly by killing the real process, restarts
/// it through the public session manager, and asserts a second read succeeds —
/// without rebuilding the fixture session.
///
/// The middle assertion is what keeps this honest: between the kill and the
/// restart, a read must *fail*. If reads transparently resurrected the server,
/// `restart-appium` would be doing nothing observable and this test would pass
/// no matter what the recovery path did.
#[test]
fn e2e_macos_current_user_driver_restart_recovers_cleanly() {
    let fixture = FixtureApp::launch();
    let harness = DesktopHarness::new("driver_restart_recovers_cleanly");
    let fixture_pid = fixture.pid();

    // --- 1. one successful read establishes the baseline ---
    let before = harness.read_tree("read before crash");
    assert_eq!(status_text(&before), "Status: Ready");

    // --- 2. find the real Appium process this session owns ---
    let record_path = harness.metadata_dir.join(format!("{}.appium.json", harness.session_id()));
    let record: Value = serde_json::from_slice(&fs::read(&record_path).unwrap_or_else(|err| {
        panic!(
            "the macOS desktop session must record its Appium server at {}: {err}; {}",
            record_path.display(),
            harness.failure_context()
        )
    }))
    .expect("the Appium server record is valid JSON");
    let original_pid = record["pid"].as_u64().expect("the record carries a pid") as u32;
    // SEC-498: the endpoint carries the server's secret base path; without it the
    // server answers nothing a client could drive.
    let original_endpoint =
        record["endpoint"].as_str().expect("the record carries an endpoint").to_string();
    let base_path = url::Url::parse(&original_endpoint).expect("endpoint URL").path().to_string();
    assert!(
        base_path.starts_with("/ah-") && base_path.len() == 4 + 64,
        "the session's Appium endpoint must carry a secret base path, got {base_path:?}; {}",
        harness.failure_context()
    );
    assert_eq!(
        record["restartCount"].as_u64(),
        Some(0),
        "a freshly created session has not been restarted yet"
    );
    assert!(
        process_is_alive(original_pid),
        "the recorded Appium pid {original_pid} must be a live process; {}",
        harness.failure_context()
    );

    // --- 3. kill it, the way a crash would ---
    //
    // SIGKILL, not SIGTERM: this must look like a crash, not a clean shutdown,
    // so nothing gets a chance to run an orderly teardown.
    let killed = Command::new(SYSTEM_KILL)
        .args(["-9", &original_pid.to_string()])
        .status()
        .expect("kill the Appium server");
    assert!(killed.success(), "killing the Appium server failed");
    assert!(
        wait_for(Duration::from_secs(20), || (!process_is_alive(
            original_pid
        ))
        .then_some(()))
        .is_some(),
        "the Appium server did not die; {}",
        harness.failure_context()
    );

    // --- 4. a read must now fail, and say something useful ---
    let broken = harness.try_read_tree("read while crashed");
    assert!(
        !broken.status.success(),
        "a read must fail while the session's Appium server is dead, otherwise the \
         recovery path is unobservable; {}",
        harness.failure_context()
    );
    let diagnostic = String::from_utf8_lossy(&broken.stderr);
    assert!(
        diagnostic.contains("restart-appium"),
        "the failure must point at the recovery command; it said:\n{diagnostic}\n{}",
        harness.failure_context()
    );

    // --- 5. recover through the public session manager ---
    let restart = harness.run(
        "restart-appium",
        &[
            "desktop",
            "session",
            "restart-appium",
            "--session",
            harness.session_id(),
            "--json",
        ],
    );
    harness.assert_success("restart-appium", &restart);
    let restart: Value =
        serde_json::from_slice(&restart.stdout).expect("restart-appium emits JSON");

    assert_eq!(
        restart["sessionId"].as_str(),
        Some(harness.session_id()),
        "recovery must preserve the desktop session id; {}",
        harness.failure_context()
    );
    let new_pid = restart["pid"].as_u64().expect("the restart reports a pid") as u32;
    assert_ne!(
        new_pid,
        original_pid,
        "recovery must produce a new server process; {}",
        harness.failure_context()
    );
    assert_eq!(
        restart["restartCount"].as_u64(),
        Some(1),
        "the restart count must advance; {}",
        harness.failure_context()
    );
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&record_path).unwrap()).unwrap()["endpoint"]
            .as_str(),
        Some(original_endpoint.as_str()),
        "recovery must re-use the session's endpoint, base path included; {}",
        harness.failure_context()
    );
    let shown = restart["endpoint"].as_str().expect("the restart reports its endpoint");
    assert!(
        !shown.contains(&base_path[4..]),
        "restart-appium printed the secret base path: {shown}; {}",
        harness.failure_context()
    );

    // --- 6. a second read succeeds ---
    let after = harness.read_tree("read after recovery");
    assert_eq!(
        status_text(&after),
        "Status: Ready",
        "the recovered session must read the same application state; {}",
        harness.failure_context()
    );
    assert_eq!(
        after.name,
        before.name,
        "the recovered session must be attached to the same application; {}",
        harness.failure_context()
    );

    // --- 7. and none of it rebuilt the fixture session ---
    assert_eq!(
        fixture.instances(),
        vec![fixture_pid],
        "the fixture application must be the same process throughout: recovery replaces \
         the automation server, not the desktop session it automates; {}",
        harness.failure_context()
    );
    assert!(fixture.is_alive());
}

fn process_is_alive(pid: u32) -> bool {
    Command::new(SYSTEM_KILL)
        .args(["-0", &pid.to_string()])
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}
