// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Connect M4: the per-user login registration, at its lowest layer.
//!
//! Every backend is driven through injected paths and an injected command
//! runner, so all three platforms and the unsupported case are reachable from
//! any host. Nothing here touches the developer's real login items.
//!
//! Per the project's test-writing guidelines each test writes a unique log file
//! and prints only its path on failure.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use ah_core::resident::autostart::{
    AutostartEngine, AutostartError, AutostartPaths, AutostartPlatform, AutostartSpec,
    AutostartState, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec, DAEMON_APP,
    LingerState, RealHostGuard, StartScope, WINDOWS_RUN_KEY_PATH, parse_macos_plist_argv,
};
use ah_core::resident::{ModeStatus, ModeUnavailable};

// =============================================================================
// Test log
// =============================================================================

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-core/resident-autostart");
        fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{name}-{}.log", std::process::id()));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!("log={} ({size} bytes)", self.path.display())
    }
}

// =============================================================================
// A command runner that records everything and emulates just enough supervisor
// =============================================================================

/// Records every command the engine runs and answers the probes.
///
/// Recording is the point: `test_resident_mode_toggles_never_elevate` and
/// `test_linux_autostart_explains_linger_without_applying_it` are both
/// assertions about the *set of commands that ran*, and a runner that only
/// returned values could not support either.
#[derive(Default)]
struct FakeSupervisor {
    commands: Mutex<Vec<CommandSpec>>,
    /// `HKCU\…\Run` contents, keyed by value name.
    run_key: Mutex<BTreeMap<String, String>>,
    /// What `loginctl show-user … --property=Linger` answers, if anything.
    linger: Mutex<Option<bool>>,
    /// What `systemctl --user is-enabled` answers, if anything.
    systemd_is_enabled: Mutex<Option<String>>,
    /// Labels `launchctl print-disabled` reports as disabled.
    launchd_disabled: Mutex<Vec<String>>,
    /// What `systemctl --user show <unit> --property=…` answers, if anything.
    systemd_show: Mutex<Option<String>>,
    /// What `launchctl print gui/<uid>/<label>` answers, if anything.
    launchd_print: Mutex<Option<String>>,
    /// What `systemctl --user is-active graphical-session.target` answers, if
    /// anything (`None`: no user bus, the command fails).
    graphical_session: Mutex<Option<String>>,
}

impl FakeSupervisor {
    fn with_linger(self, linger: bool) -> Self {
        *self.linger.lock().expect("linger") = Some(linger);
        self
    }

    // Only the Unix-only graphical-session test sets an answer.
    #[cfg(unix)]
    fn with_graphical_session(self, answer: Option<&str>) -> Self {
        *self.graphical_session.lock().expect("graphical session") = answer.map(str::to_owned);
        self
    }

    fn recorded(&self) -> Vec<String> {
        self.commands
            .lock()
            .expect("commands")
            .iter()
            .map(CommandSpec::rendered)
            .collect()
    }

    fn ran_any(&self, needle: &str) -> bool {
        self.recorded().iter().any(|command| command.contains(needle))
    }

    fn run_value(&self, name: &str) -> Option<String> {
        self.run_key.lock().expect("run key").get(name).cloned()
    }

    fn set_run_value(&self, name: &str, value: &str) {
        self.run_key.lock().expect("run key").insert(name.to_owned(), value.to_owned());
    }

    fn clear_run_value(&self, name: &str) {
        self.run_key.lock().expect("run key").remove(name);
    }

    fn run_key_len(&self) -> usize {
        self.run_key.lock().expect("run key").len()
    }
}

fn ok(stdout: impl Into<String>) -> anyhow::Result<CommandOutput> {
    Ok(CommandOutput {
        code: Some(0),
        stdout: stdout.into(),
        stderr: String::new(),
    })
}

fn failed() -> anyhow::Result<CommandOutput> {
    Ok(CommandOutput {
        code: Some(1),
        stdout: String::new(),
        stderr: String::new(),
    })
}

impl CommandRunner for FakeSupervisor {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands").push(command.clone());
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        match (command.program.as_str(), args.as_slice()) {
            ("loginctl", ["show-user", _, "--property=Linger"]) => {
                match *self.linger.lock().expect("linger") {
                    Some(true) => ok("Linger=yes\n"),
                    Some(false) => ok("Linger=no\n"),
                    None => failed(),
                }
            }
            ("systemctl", ["--user", "is-enabled", _]) => {
                match self.systemd_is_enabled.lock().expect("is-enabled").clone() {
                    Some(answer) => ok(format!("{answer}\n")),
                    None => failed(),
                }
            }
            ("systemctl", ["--user", "is-active", "graphical-session.target"]) => {
                match self.graphical_session.lock().expect("graphical session").clone() {
                    // `is-active` prints the state and exits non-zero (3)
                    // unless it is active; the word on stdout is what counts.
                    Some(answer) => Ok(CommandOutput {
                        code: Some(if answer == "active" { 0 } else { 3 }),
                        stdout: format!("{answer}\n"),
                        stderr: String::new(),
                    }),
                    None => failed(),
                }
            }
            ("systemctl", ["--user", "show", _, _]) => {
                match self.systemd_show.lock().expect("show").clone() {
                    Some(answer) => ok(answer),
                    None => failed(),
                }
            }
            ("launchctl", ["print", _]) => {
                match self.launchd_print.lock().expect("print").clone() {
                    Some(answer) => ok(answer),
                    None => failed(),
                }
            }
            ("launchctl", ["print-disabled", _]) => {
                let disabled = self.launchd_disabled.lock().expect("disabled");
                let mut out = String::from("disabled services = {\n");
                for label in disabled.iter() {
                    out.push_str(&format!("\t\"{label}\" => disabled\n"));
                }
                out.push_str("}\n");
                ok(out)
            }
            ("reg", ["add", _, "/v", name, "/t", _, "/d", data, "/f"]) => {
                self.set_run_value(name, data);
                ok("")
            }
            ("reg", ["delete", _, "/v", name, "/f"]) => {
                self.clear_run_value(name);
                ok("")
            }
            ("reg", ["query", key, "/v", name]) => match self.run_value(name) {
                Some(data) => ok(format!("{key}\n    {name}    REG_SZ    {data}\n")),
                None => failed(),
            },
            _ => ok(""),
        }
    }
}

// =============================================================================
// Fixture
// =============================================================================

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    paths: AutostartPaths,
    program: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("tempdir");
        let root = temp.path().to_path_buf();
        let paths = AutostartPaths::for_test(root.join("home"), Some(root.join("xdg-config")));
        let program = Self::make_program(&root, "v1");
        Self {
            _temp: temp,
            root,
            paths,
            program,
        }
    }

    /// A real file on disk, because `status` treats "the program the build would
    /// register is missing" as `unmanaged`.
    fn make_program(root: &Path, generation: &str) -> PathBuf {
        let program = root.join(generation).join("bin").join("ah");
        fs::create_dir_all(program.parent().expect("parent")).expect("create program dir");
        fs::write(&program, b"#!/bin/sh\nexit 0\n").expect("write program");
        program
    }

    fn spec(&self) -> AutostartSpec {
        AutostartSpec::new(DAEMON_APP, &self.program)
            .with_args(["server", "start", "--no-access-point-loop"])
            .with_environment([("AH_HOME", self.root.join("ah-home").display().to_string())])
    }
}

/// The three real backends, so every per-platform assertion runs on every host.
const BACKENDS: [AutostartPlatform; 3] = [
    AutostartPlatform::Linux,
    AutostartPlatform::Macos,
    AutostartPlatform::Windows,
];

// =============================================================================
// test_autostart_status_reflects_external_removal
// =============================================================================

/// Removing the registration outside Agent Harbor makes `status` report
/// `disabled` rather than echoing Agent Harbor's own last-written intent, and a
/// build with no resident unit reports `unmanaged`.
///
/// The falsifiable core is the *order*: `enable` is what records the intent, so
/// a status that remembered anything would still say `enabled` after the
/// artifact is gone. The removal is done with `fs::remove_file` / a direct
/// registry edit — never through the engine — so nothing in the production path
/// is told it happened.
#[test]
fn test_autostart_status_reflects_external_removal() {
    let mut log = TestLog::create("test_autostart_status_reflects_external_removal");

    for platform in BACKENDS {
        let fixture = Fixture::new();
        let runner = FakeSupervisor::default().with_linger(false);
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501);
        let spec = fixture.spec();

        let enabled = engine.enable(&spec).expect("enable must succeed");
        log.record(format!("{platform:?} after enable: {:?}", enabled.status));
        assert_eq!(
            enabled.status.state,
            AutostartState::Enabled,
            "{platform:?}: enable must leave the supervisor holding a registration; {}",
            log.hint()
        );
        let registration = enabled
            .status
            .registration
            .clone()
            .unwrap_or_else(|| panic!("{platform:?}: an enabled registration has an id"));

        // Remove it behind Agent Harbor's back.
        match platform {
            AutostartPlatform::Linux | AutostartPlatform::Macos => {
                fs::remove_file(&registration).expect("remove the registration file");
            }
            AutostartPlatform::Windows => {
                runner.clear_run_value(DAEMON_APP.display_name);
            }
            AutostartPlatform::Unsupported => unreachable!(),
        }

        let after = engine.status(&spec);
        log.record(format!("{platform:?} after external removal: {after:?}"));
        assert_eq!(
            after.state,
            AutostartState::Disabled,
            "{platform:?}: a registration removed outside Agent Harbor must read disabled, \
             not the intent `enable` recorded; {}",
            log.hint()
        );
        assert!(
            !after.enabled(),
            "{platform:?}: the convenience accessor must agree; {}",
            log.hint()
        );
        assert_eq!(
            after.registration,
            None,
            "{platform:?}: there is no registration to name; {}",
            log.hint()
        );

        // And the shared onboarding shape says "off", not "unavailable": the
        // user may turn it back on.
        let mode = ModeStatus::from(&after);
        assert!(
            !mode.enabled && mode.available(),
            "{platform:?}: externally removed is off-but-switchable; mode={mode:?}; {}",
            log.hint()
        );
    }

    // A build that ships no resident unit: the program the registration would
    // name is not on disk.
    for platform in BACKENDS {
        let fixture = Fixture::new();
        let runner = FakeSupervisor::default();
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501);
        let missing = AutostartSpec::new(DAEMON_APP, fixture.root.join("no-such-build").join("ah"));

        let status = engine.status(&missing);
        log.record(format!("{platform:?} unmanaged: {status:?}"));
        assert_eq!(
            status.state,
            AutostartState::Unmanaged,
            "{platform:?}: a build with no resident unit reports unmanaged; {}",
            log.hint()
        );
        assert!(
            status.reason.as_deref().is_some_and(|reason| reason.contains("no-such-build")),
            "{platform:?}: the reason must name what is missing; reason={:?}; {}",
            status.reason,
            log.hint()
        );
        assert_eq!(
            ModeStatus::from(&status).unavailable_reason,
            Some(ModeUnavailable::Unmanaged),
            "{platform:?}: onboarding renders this disabled with a reason, not hidden; {}",
            log.hint()
        );

        // Nothing was written while answering an unmanaged status.
        assert!(
            !fixture.paths.home_dir.exists(),
            "{platform:?}: reporting status must not create the user's login-item \
             directories; {}",
            log.hint()
        );
    }
}

// =============================================================================
// test_autostart_enable_rewrites_stale_program_path
// =============================================================================

/// A registration pointing at a moved binary is rewritten **in place** on the
/// next `enable`, and remains a single registration rather than a duplicate.
///
/// This is the upgrade / new-Nix-generation case. Both halves are asserted
/// because either one alone is satisfiable by a bug: a backend that wrote a
/// second unit under a new name would still "point at the new binary", and a
/// backend that refused to touch an existing registration would still "leave one
/// registration".
#[test]
fn test_autostart_enable_rewrites_stale_program_path() {
    let mut log = TestLog::create("test_autostart_enable_rewrites_stale_program_path");

    for platform in BACKENDS {
        let fixture = Fixture::new();
        let runner = FakeSupervisor::default().with_linger(false);
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501);

        let old_spec = fixture.spec();
        let first = engine.enable(&old_spec).expect("first enable");
        assert_eq!(
            first.action.as_str(),
            "installed",
            "{platform:?}: the first enable installs; {}",
            log.hint()
        );

        // Enabling again with the same spec must be a no-op.
        let again = engine.enable(&old_spec).expect("idempotent enable");
        assert_eq!(
            again.action.as_str(),
            "unchanged",
            "{platform:?}: enabling twice is a no-op; {}",
            log.hint()
        );

        // The binary moves, as it does across an upgrade.
        let new_program = Fixture::make_program(&fixture.root, "v2");
        let new_spec = AutostartSpec::new(DAEMON_APP, &new_program)
            .with_args(["server", "start", "--no-access-point-loop"])
            .with_environment([(
                "AH_HOME",
                fixture.root.join("ah-home").display().to_string(),
            )]);

        let stale = engine.status(&new_spec);
        log.record(format!("{platform:?} stale status: {stale:?}"));
        assert!(
            stale.stale,
            "{platform:?}: a registration naming the old path must read stale; {}",
            log.hint()
        );

        let rewritten = engine.enable(&new_spec).expect("self-healing enable");
        log.record(format!("{platform:?} rewritten: {rewritten:?}"));
        assert_eq!(
            rewritten.action.as_str(),
            "rewritten",
            "{platform:?}: a stale registration is rewritten, not reinstalled; {}",
            log.hint()
        );
        assert!(
            !rewritten.status.stale,
            "{platform:?}: after the rewrite nothing is stale; {}",
            log.hint()
        );
        assert_eq!(
            rewritten.status.program.as_deref(),
            Some(new_program.as_path()),
            "{platform:?}: the registration must name the moved binary; {}",
            log.hint()
        );

        // Exactly one registration, and the old path appears nowhere in it.
        match platform {
            AutostartPlatform::Linux => {
                let unit_dir = fixture.paths.linux_user_unit_dir();
                let units: Vec<PathBuf> = fs::read_dir(&unit_dir)
                    .expect("read unit dir")
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .filter(|path| path.extension().is_some_and(|ext| ext == "service"))
                    .collect();
                log.record(format!("units={units:?}"));
                assert_eq!(
                    units.len(),
                    1,
                    "{platform:?}: one unit, not a duplicate; found {units:?}; {}",
                    log.hint()
                );
                let unit = fs::read_to_string(&units[0]).expect("read unit");
                assert!(
                    !unit.contains(&fixture.program.display().to_string()),
                    "{platform:?}: the old path must be gone from the unit; {}",
                    log.hint()
                );
                // The enable symlink still points at the one unit.
                assert_eq!(
                    fs::read_link(fixture.paths.linux_wants_symlink_path(&DAEMON_APP))
                        .expect("read wants symlink"),
                    fixture.paths.linux_unit_path(&DAEMON_APP),
                    "{platform:?}: the enable symlink must still resolve; {}",
                    log.hint()
                );
            }
            AutostartPlatform::Macos => {
                let dir = fixture.paths.macos_launch_agents_dir();
                let plists: Vec<PathBuf> = fs::read_dir(&dir)
                    .expect("read LaunchAgents")
                    .filter_map(Result::ok)
                    .map(|entry| entry.path())
                    .collect();
                log.record(format!("plists={plists:?}"));
                assert_eq!(
                    plists.len(),
                    1,
                    "{platform:?}: one LaunchAgent, not a duplicate; found {plists:?}; {}",
                    log.hint()
                );
                let plist = fs::read_to_string(&plists[0]).expect("read plist");
                assert_eq!(
                    parse_macos_plist_argv(&plist).and_then(|argv| argv.first().cloned()),
                    Some(new_program.display().to_string()),
                    "{platform:?}: ProgramArguments must name the moved binary; {}",
                    log.hint()
                );
            }
            AutostartPlatform::Windows => {
                assert_eq!(
                    runner.run_key_len(),
                    1,
                    "{platform:?}: one Run value, not a duplicate; {}",
                    log.hint()
                );
                let value =
                    runner.run_value(DAEMON_APP.display_name).expect("the Run value exists");
                assert!(
                    value.contains(&new_program.display().to_string())
                        && !value.contains(&fixture.program.display().to_string()),
                    "{platform:?}: the Run value must name only the moved binary; value={value}; {}",
                    log.hint()
                );
            }
            AutostartPlatform::Unsupported => unreachable!(),
        }
    }
}

// =============================================================================
// test_autostart_reports_unsupported_without_failing_open
// =============================================================================

/// On a platform with no non-elevating mechanism, `status` reports `unsupported`
/// and `enable` returns a naming error instead of falling back to an elevated
/// path.
///
/// "Without failing open" is the part that needs teeth: it is asserted as *no
/// bytes written anywhere under the user's home* and *no command executed at
/// all*, so a backend that quietly shelled out to `sudo` — or that wrote a
/// system-scope unit and called it success — fails here rather than in
/// production.
#[test]
fn test_autostart_reports_unsupported_without_failing_open() {
    let mut log = TestLog::create("test_autostart_reports_unsupported_without_failing_open");
    let fixture = Fixture::new();
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Unsupported,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    let spec = fixture.spec();

    let status = engine.status(&spec);
    log.record(format!("status={status:?}"));
    assert_eq!(
        status.state,
        AutostartState::Unsupported,
        "an unsupported platform reports unsupported; {}",
        log.hint()
    );
    assert_eq!(
        status.registration,
        None,
        "there is no registration to name; {}",
        log.hint()
    );
    assert_eq!(
        ModeStatus::from(&status).unavailable_reason,
        Some(ModeUnavailable::UnsupportedPlatform),
        "onboarding omits or disables the checkbox rather than degrading it; {}",
        log.hint()
    );

    for (direction, result) in [
        ("enable", engine.enable(&spec)),
        ("disable", engine.disable(&spec)),
    ] {
        let err = match result {
            Err(err) => err,
            Ok(outcome) => panic!(
                "{direction} must refuse on an unsupported platform, got {outcome:?}; {}",
                log.hint()
            ),
        };
        log.record(format!("{direction} error: {err}"));
        assert!(
            matches!(err, AutostartError::UnsupportedPlatform { .. }),
            "{direction} must refuse with the naming error, got {err:?}; {}",
            log.hint()
        );
        let message = err.to_string();
        assert!(
            message.contains(std::env::consts::OS),
            "{direction}'s error must name the platform; message={message}; {}",
            log.hint()
        );
        assert!(
            message.contains("without administrator privileges"),
            "{direction}'s error must say why, in the user's terms; message={message}; {}",
            log.hint()
        );
        for forbidden in ["sudo", "run as administrator", "try again with"] {
            assert!(
                !message.to_lowercase().contains(forbidden),
                "{direction}'s error must not suggest an elevated alternative ({forbidden:?}); \
                 message={message}; {}",
                log.hint()
            );
        }
    }

    assert!(
        runner.recorded().is_empty(),
        "an unsupported platform must run no command at all, ran {:?}; {}",
        runner.recorded(),
        log.hint()
    );
    assert!(
        !fixture.paths.home_dir.exists(),
        "an unsupported platform must write nothing under the user's home; {}",
        log.hint()
    );
}

// =============================================================================
// test_linux_autostart_explains_linger_without_applying_it
// =============================================================================

/// With lingering disabled, `enable` succeeds, reports login-scoped start,
/// prints the `loginctl` command, and does not invoke it.
///
/// The negative half is asserted over the recorded command list rather than over
/// the message, because "we printed the right words" and "we did not run it" are
/// independent claims and only the second one is the policy.
#[test]
fn test_linux_autostart_explains_linger_without_applying_it() {
    let mut log = TestLog::create("test_linux_autostart_explains_linger_without_applying_it");

    let fixture = Fixture::new();
    let runner = FakeSupervisor::default().with_linger(false);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(1000);
    let spec = fixture.spec();

    let outcome = engine.enable(&spec).expect("enable must succeed with lingering off");
    log.record(format!("outcome={outcome:?}"));
    log.record(format!("commands={:?}", runner.recorded()));

    assert_eq!(
        outcome.status.state,
        AutostartState::Enabled,
        "lingering being off must not stop the registration; {}",
        log.hint()
    );
    assert_eq!(
        outcome.status.linger,
        Some(LingerState::Disabled),
        "the detected linger state must be reported; {}",
        log.hint()
    );
    assert_eq!(
        outcome.status.start_scope,
        Some(StartScope::Login),
        "without lingering the daemon starts at login, not at boot; {}",
        log.hint()
    );

    let explanation = outcome
        .status
        .notes
        .iter()
        .find(|note| note.contains("loginctl enable-linger"))
        .unwrap_or_else(|| {
            panic!(
                "enable must print the loginctl command; notes={:?}; {}",
                outcome.status.notes,
                log.hint()
            )
        });
    assert!(
        explanation.contains("loginctl enable-linger 1000"),
        "the printed command must name this user; explanation={explanation}; {}",
        log.hint()
    );
    assert!(
        explanation.contains("log in") && explanation.contains("boot"),
        "the explanation must contrast login-scoped with boot-scoped start; \
         explanation={explanation}; {}",
        log.hint()
    );

    // The policy: detected and explained, never applied.
    assert!(
        runner.ran_any("loginctl show-user"),
        "the linger state must actually be probed, or the explanation is a guess; \
         commands={:?}; {}",
        runner.recorded(),
        log.hint()
    );
    assert!(
        !runner.ran_any("enable-linger"),
        "`loginctl enable-linger` is a system-level policy change and must never be run; \
         commands={:?}; {}",
        runner.recorded(),
        log.hint()
    );
    for command in runner.recorded() {
        assert!(
            !command.starts_with("sudo") && !command.starts_with("pkexec"),
            "no command in the enable path may escalate; command={command}; {}",
            log.hint()
        );
    }

    // Positive control: with lingering on, the scope is boot and the hint is
    // absent — so the assertions above are pinning behaviour, not a constant.
    let fixture = Fixture::new();
    let lingering = FakeSupervisor::default().with_linger(true);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &lingering,
    )
    .with_uid(1000);
    let outcome = engine.enable(&fixture.spec()).expect("enable with lingering on");
    log.record(format!("lingering outcome={outcome:?}"));
    assert_eq!(
        outcome.status.linger,
        Some(LingerState::Enabled),
        "lingering on must be detected as on; {}",
        log.hint()
    );
    assert_eq!(
        outcome.status.start_scope,
        Some(StartScope::Boot),
        "with lingering the daemon starts at boot; {}",
        log.hint()
    );
    assert!(
        !outcome.status.notes.iter().any(|note| note.contains("enable-linger")),
        "there is nothing to suggest when lingering is already on; notes={:?}; {}",
        outcome.status.notes,
        log.hint()
    );
    assert!(
        !lingering.ran_any("enable-linger"),
        "still never applied; commands={:?}; {}",
        lingering.recorded(),
        log.hint()
    );
}

// =============================================================================
// Supporting contracts
// =============================================================================

/// The two apps must not collide on any of the four platform-visible names.
///
/// Collapsing them would make `ah server autostart disable` silently unregister
/// the Tier-1 launcher too.
#[test]
fn daemon_and_tier1_registrations_are_independent() {
    let mut log = TestLog::create("daemon_and_tier1_registrations_are_independent");
    log.record(format!("tier1={BACKGROUND_APP:?} daemon={DAEMON_APP:?}"));
    assert_ne!(BACKGROUND_APP.app_id, DAEMON_APP.app_id, "{}", log.hint());
    assert_ne!(
        BACKGROUND_APP.display_name,
        DAEMON_APP.display_name,
        "{}",
        log.hint()
    );
    assert_ne!(
        BACKGROUND_APP.systemd_unit_name,
        DAEMON_APP.systemd_unit_name,
        "{}",
        log.hint()
    );
    assert!(
        WINDOWS_RUN_KEY_PATH.starts_with("HKCU"),
        "the Run key must be the per-user hive, never HKLM; {}",
        log.hint()
    );
}

/// The registration round-trips: whatever each renderer writes, the matching
/// parser reads back unchanged.
///
/// `status` decides staleness by comparing the parsed registration against the
/// desired one, so a renderer/parser pair that disagreed would report every
/// registration stale and rewrite it on every `enable`.
#[test]
fn rendered_registrations_round_trip_through_their_parsers() {
    use ah_core::resident::autostart::{
        parse_linux_unit_argv, parse_linux_unit_environment, parse_macos_plist_environment,
        parse_windows_run_argv, render_linux_systemd_unit, render_macos_launchd_plist,
        render_windows_run_value,
    };

    let mut log = TestLog::create("rendered_registrations_round_trip_through_their_parsers");
    // Deliberately awkward: spaces, an ampersand, a percent and a dollar, all of
    // which one escaping scheme or another has to survive.
    let spec = AutostartSpec::new(DAEMON_APP, "/opt/Agent & Harbor/100% $HOME/ah")
        .with_args(["server", "start", "--no-access-point-loop"])
        .with_environment([
            ("AH_HOME", "/Users/a b/Library/Application Support/ah"),
            ("XDG_STATE_HOME", "/tmp/100%/state"),
        ]);

    let unit = render_linux_systemd_unit(&spec).expect("render unit");
    log.record(unit.clone());
    assert_eq!(
        parse_linux_unit_argv(&unit),
        Some(spec.argv().expect("argv")),
        "systemd argv round-trip; {}",
        log.hint()
    );
    assert_eq!(
        parse_linux_unit_environment(&unit),
        spec.environment,
        "systemd environment round-trip; {}",
        log.hint()
    );

    let plist = render_macos_launchd_plist(&spec).expect("render plist");
    log.record(plist.clone());
    assert_eq!(
        parse_macos_plist_argv(&plist),
        Some(spec.argv().expect("argv")),
        "launchd argv round-trip; {}",
        log.hint()
    );
    assert_eq!(
        parse_macos_plist_environment(&plist),
        spec.environment,
        "launchd environment round-trip; {}",
        log.hint()
    );
    assert!(
        plist.contains("<key>RunAtLoad</key>"),
        "a registration that does not start at load is not a registration; {}",
        log.hint()
    );

    let value = render_windows_run_value(&spec).expect("render run value");
    log.record(value.clone());
    assert_eq!(
        parse_windows_run_argv(&value),
        Some(spec.argv().expect("argv")),
        "Run value argv round-trip; {}",
        log.hint()
    );
}

/// The environment capture takes the `DAEMON_IDENTITY_ENV` allowlist and
/// nothing else — not the per-invocation variables, and not the session-scoped
/// `AH_*` variables a developer or Nix shell exports.
#[test]
fn daemon_identity_environment_captures_what_pins_the_daemon() {
    use ah_core::resident::autostart::daemon_identity_environment_from;

    let mut log = TestLog::create("daemon_identity_environment_captures_what_pins_the_daemon");
    let captured = daemon_identity_environment_from([
        ("HOME".to_owned(), "/home/a".to_owned()),
        ("AH_HOME".to_owned(), "/home/a/.ah".to_owned()),
        (
            "XDG_STATE_HOME".to_owned(),
            "/home/a/.local/state".to_owned(),
        ),
        (
            "AH_DAEMON_CONTROL_SOCK".to_owned(),
            "/run/a/d.sock".to_owned(),
        ),
        ("AH_REST_PORT".to_owned(), "0".to_owned()),
        (
            "AH_DAEMON_PAYLOAD_VERSION".to_owned(),
            "deadbeef".to_owned(),
        ),
        ("AH_DAEMON_READY_TOKEN".to_owned(), "one-shot".to_owned()),
        ("_AH_TEST_HOME".to_owned(), "/tmp/decoy".to_owned()),
        // A session-scoped AH_* variable a Nix dev shell exports. Freezing this
        // into a login item would make the registration stale the moment the
        // shell moved on.
        (
            "AH_INSTALLED_CODEX_VERSIONS".to_owned(),
            "/nix/store/aaa-codex-1;/nix/store/bbb-codex-2".to_owned(),
        ),
        ("PATH".to_owned(), "/usr/bin".to_owned()),
        ("XDG_CONFIG_HOME".to_owned(), String::new()),
    ]);
    log.record(format!("captured={captured:?}"));

    let names: Vec<&str> = captured.iter().map(|(k, _)| k.as_str()).collect();
    for required in [
        "HOME",
        "AH_HOME",
        "XDG_STATE_HOME",
        "AH_DAEMON_CONTROL_SOCK",
        "AH_REST_PORT",
    ] {
        assert!(
            names.contains(&required),
            "{required} decides which daemon this is and must be carried; names={names:?}; {}",
            log.hint()
        );
    }
    for denied in [
        "AH_DAEMON_PAYLOAD_VERSION",
        "AH_DAEMON_READY_TOKEN",
        "_AH_TEST_HOME",
    ] {
        assert!(
            !names.contains(&denied),
            "{denied} is per-invocation and must never be frozen into a registration; {}",
            log.hint()
        );
    }
    assert!(
        !names.contains(&"AH_INSTALLED_CODEX_VERSIONS"),
        "a session-scoped AH_* variable is not daemon identity and must not be frozen \
         into a login item; names={names:?}; {}",
        log.hint()
    );
    assert!(
        !names.contains(&"PATH") && !names.contains(&"XDG_CONFIG_HOME"),
        "unrelated and empty variables are not captured; names={names:?}; {}",
        log.hint()
    );

    // Deterministic order, so re-enabling writes byte-identical bytes.
    let again = daemon_identity_environment_from([
        ("AH_REST_PORT".to_owned(), "0".to_owned()),
        (
            "XDG_STATE_HOME".to_owned(),
            "/home/a/.local/state".to_owned(),
        ),
        (
            "AH_DAEMON_CONTROL_SOCK".to_owned(),
            "/run/a/d.sock".to_owned(),
        ),
        ("AH_HOME".to_owned(), "/home/a/.ah".to_owned()),
        ("HOME".to_owned(), "/home/a".to_owned()),
    ]);
    assert_eq!(
        again.iter().map(|(k, _)| k.as_str()).collect::<Vec<_>>(),
        vec![
            "HOME",
            "AH_HOME",
            "XDG_STATE_HOME",
            "AH_DAEMON_CONTROL_SOCK",
            "AH_REST_PORT"
        ],
        "the capture order must not depend on the environment's order, or every \
         re-enable would rewrite the registration; {}",
        log.hint()
    );
}

/// The identity allowlist is partitioned into "which profile" and "which
/// build", exhaustively and without overlap.
///
/// The daemon-start self-heal decides whether a registration belongs to the
/// daemon that is running by comparing the profile half
/// (`autostart_self_heal_targets_this_daemon` in `ah-cli`'s daemon runtime), and
/// it heals the build half. A variable that belonged to neither list would be
/// silently ignored by that decision: a registration naming a different
/// `AH_SOMETHING_NEW` would compare equal to this daemon's and be rewritten
/// under it. So the partition is the invariant, not either list on its own.
#[test]
fn daemon_identity_env_is_partitioned_into_profile_and_healable() {
    use ah_core::resident::autostart::{
        AUTOSTART_HEALABLE_ENV, DAEMON_IDENTITY_ENV, DAEMON_PROFILE_ENV, daemon_profile_environment,
    };

    let mut log = TestLog::create("daemon_identity_env_is_partitioned_into_profile_and_healable");
    log.record(format!(
        "identity={DAEMON_IDENTITY_ENV:?}\nprofile={DAEMON_PROFILE_ENV:?}\nhealable={AUTOSTART_HEALABLE_ENV:?}"
    ));

    for name in DAEMON_IDENTITY_ENV {
        let in_profile = DAEMON_PROFILE_ENV.contains(name);
        let in_healable = AUTOSTART_HEALABLE_ENV.contains(name);
        assert!(
            in_profile ^ in_healable,
            "{name} is part of a daemon's identity but is classified as \
             profile={in_profile} healable={in_healable}; every identity variable must be \
             exactly one of the two, or the self-heal's ownership check silently ignores \
             it; {}",
            log.hint()
        );
    }
    for name in DAEMON_PROFILE_ENV.iter().chain(AUTOSTART_HEALABLE_ENV) {
        assert!(
            DAEMON_IDENTITY_ENV.contains(name),
            "{name} is classified but is not captured into a registration at all; {}",
            log.hint()
        );
    }
    // `AH_BIN` is the one that must be healable: a new Nix generation exports a
    // new `/nix/store/…/bin/ah` and garbage-collects the old one, which is
    // precisely the staleness the self-heal exists to repair. Pinning it by name
    // keeps a future edit from "simplifying" the partition into "everything is
    // profile", which would make the self-heal a no-op on its own motivating
    // case.
    assert_eq!(
        AUTOSTART_HEALABLE_ENV,
        ["AH_BIN"],
        "the upgrade case is exactly AH_BIN moving; {}",
        log.hint()
    );

    // The filter normalizes: declaration order on both sides, absent means
    // absent. Two registrations that name the same profile in a different order
    // must compare equal, or every daemon start would rewrite the login item.
    let scoped = vec![
        ("AH_HOME".to_owned(), "/scratch/agent/ah".to_owned()),
        ("HOME".to_owned(), "/home/a".to_owned()),
        ("AH_BIN".to_owned(), "/nix/store/new/bin/ah".to_owned()),
    ];
    let real = vec![
        ("HOME".to_owned(), "/home/a".to_owned()),
        (
            "AH_HOME".to_owned(),
            "/home/a/.config/agent-harbor".to_owned(),
        ),
        ("AH_BIN".to_owned(), "/nix/store/old/bin/ah".to_owned()),
    ];
    let reordered_real = vec![
        ("AH_BIN".to_owned(), "/nix/store/old/bin/ah".to_owned()),
        (
            "AH_HOME".to_owned(),
            "/home/a/.config/agent-harbor".to_owned(),
        ),
        ("HOME".to_owned(), "/home/a".to_owned()),
    ];
    assert_eq!(
        daemon_profile_environment(&real),
        daemon_profile_environment(&reordered_real),
        "order must not decide ownership; {}",
        log.hint()
    );
    assert_ne!(
        daemon_profile_environment(&real),
        daemon_profile_environment(&scoped),
        "a scoped AH_HOME names a different daemon; {}",
        log.hint()
    );
    assert_ne!(
        daemon_profile_environment(&real),
        daemon_profile_environment(&[]),
        "a registration carrying no profile at all is not the same daemon as one that \
         names a profile; {}",
        log.hint()
    );
    assert!(
        daemon_profile_environment(&real).iter().all(|(key, _)| key != "AH_BIN"),
        "AH_BIN must not participate in the ownership decision; {}",
        log.hint()
    );
}

/// Regression: the rendered `systemd --user` unit must document a repository
/// that actually exists.
///
/// `render_linux_systemd_unit` bakes a `Documentation=` line into a unit file
/// that is written onto real user machines, where a dead URL survives every
/// upgrade until someone hand-edits `~/.config/systemd/user`. The line shipped
/// `https://github.com/SchellingPoint/agent-harbor` — an organization that does
/// not exist — and nothing asserted it, so the typo was invisible to the suite.
///
/// The canonical home is `https://github.com/agent-harbor/agent-harbor`, which
/// is also what the checked-in units under `packaging/systemd/` and the
/// renderer in `crates/ah-cli/src/service/systemd.rs` use; this test pins the
/// exact line so the three cannot drift apart again.
///
/// systemd.unit(5) `Documentation=`: a space-separated list of URIs.
#[test]
fn rendered_systemd_unit_documents_a_live_repository() {
    use ah_core::resident::autostart::render_linux_systemd_unit;

    let mut log = TestLog::create("rendered_systemd_unit_documents_a_live_repository");
    let spec = AutostartSpec::new(DAEMON_APP, "/usr/bin/ah").with_args(["server", "start"]);
    let unit = render_linux_systemd_unit(&spec).expect("render unit");
    log.record(unit.clone());

    assert!(
        unit.contains("\nDocumentation=https://github.com/agent-harbor/agent-harbor\n"),
        "the unit must point at the live canonical repository; {}",
        log.hint()
    );
    // Guard the whole class rather than the one typo: any organization segment
    // other than `agent-harbor` in a github.com URL is a stale-org regression.
    for line in unit.lines().filter(|line| line.contains("github.com/")) {
        assert!(
            line.contains("github.com/agent-harbor/"),
            "unit references a non-canonical GitHub organization: {line:?}; {}",
            log.hint()
        );
    }
}

/// The unit carries the spec's success exit statuses as one `SuccessExitStatus=`
/// line in `[Service]`, and none when there are none; a unit written without
/// the statuses the build declares reads stale, so the daemon's self-heal
/// rewrites it.
///
/// The daemon's unit lists the status of a daemon start that found a running
/// daemon; a unit without it restarts in a loop beside that daemon
/// (Auto-Daemonization.md § "Toggling afterwards"). systemd.service(5)
/// `SuccessExitStatus=`: a space-separated list, read by `Restart=on-failure`.
#[test]
fn test_systemd_unit_success_exit_statuses_render_and_count_for_staleness() {
    use ah_core::resident::autostart::{
        parse_linux_unit_success_exit_statuses, render_linux_systemd_unit,
    };

    let mut log =
        TestLog::create("test_systemd_unit_success_exit_statuses_render_and_count_for_staleness");
    let fixture = Fixture::new();
    let plain = fixture.spec();
    let with_statuses = fixture.spec().with_success_exit_statuses([3, 75]);

    let unit = render_linux_systemd_unit(&plain).expect("render unit");
    log.record(format!("--- without statuses ---\n{unit}"));
    assert!(
        !unit.contains("SuccessExitStatus="),
        "a spec without success statuses writes no SuccessExitStatus= line; {}",
        log.hint()
    );

    let unit = render_linux_systemd_unit(&with_statuses).expect("render unit");
    log.record(format!("--- with statuses ---\n{unit}"));
    let service = unit
        .split("[Service]\n")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("the unit has a [Service] section");
    assert!(
        service.lines().any(|line| line == "SuccessExitStatus=3 75"),
        "the statuses are one space-separated SuccessExitStatus= line in [Service]; {}",
        log.hint()
    );
    assert_eq!(parse_linux_unit_success_exit_statuses(&unit), vec![3, 75]);

    // Staleness: a unit an earlier build wrote without the statuses.
    let runner = FakeSupervisor::default().with_linger(false);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    engine.enable(&plain).expect("enable the earlier unit");
    let status = engine.status(&with_statuses);
    log.record(format!("status of the earlier unit: {status:?}"));
    assert!(
        status.stale,
        "a unit without the declared success statuses must read stale; {}",
        log.hint()
    );
    engine.enable(&with_statuses).expect("rewrite the unit");
    let status = engine.status(&with_statuses);
    log.record(format!("status after the rewrite: {status:?}"));
    assert!(
        !status.stale,
        "the rewritten unit matches the spec; {}",
        log.hint()
    );
}

// =============================================================================
// The per-user startup service, installed by an installer
// =============================================================================

/// A startup-service registration an installer owns is reported as theirs and
/// is never rewritten or removed by `enable` / `disable` (Packaging.md
/// §"Installed Services vs. Activated Modes"; Auto-Daemonization.md §"Toggling
/// afterwards"; product-owner decision of 2026-11-04).
///
/// Three ways an installer's unit is recognised, each its own case: the
/// `AH_STARTUP_SERVICE_MANAGER` marker in the unit (Home Manager, NixOS,
/// nix-darwin all set it); a symlink in the user's unit directory (Home
/// Manager links into the Nix store, so writing through it would fail or
/// worse); a unit found only in a system-wide user-unit directory (the NixOS
/// module's `/etc/systemd/user`). The artifact bytes must survive both verbs.
#[test]
fn test_installer_managed_startup_service_is_reported_and_left_alone() {
    use ah_core::resident::autostart::{
        AutostartAction, STARTUP_SERVICE_MANAGER_ENV, render_linux_systemd_unit,
        render_macos_launchd_plist,
    };
    let mut log =
        TestLog::create("test_installer_managed_startup_service_is_reported_and_left_alone");

    #[derive(Debug, Clone, Copy)]
    enum Case {
        LinuxMarker,
        // The fixture is a Unix symlink (`std::os::unix::fs::symlink`); on
        // Windows a symlink needs a privilege a test host may lack, and the
        // case it stands for (Home Manager linking a unit into the Nix store)
        // exists only on Unix. The other three cases run everywhere.
        #[cfg(unix)]
        LinuxSymlink,
        LinuxSystemDir,
        MacosMarker,
    }

    for case in [
        Case::LinuxMarker,
        #[cfg(unix)]
        Case::LinuxSymlink,
        Case::LinuxSystemDir,
        Case::MacosMarker,
    ] {
        let fixture = Fixture::new();
        let system_dir = fixture.root.join("etc-systemd-user");
        let paths = fixture.paths.clone().with_linux_system_unit_dirs(vec![system_dir.clone()]);
        // What the installer wrote: a different program and environment, so
        // that AH's own spec would call it stale if it were AH's.
        let installer_spec = |manager: Option<&str>| {
            let mut environment = vec![("AH_BIN".to_owned(), "/nix/store/x-ah/bin/ah".to_owned())];
            if let Some(manager) = manager {
                environment.push((STARTUP_SERVICE_MANAGER_ENV.to_owned(), manager.to_owned()));
            }
            AutostartSpec::new(DAEMON_APP, "/nix/store/x-ah/bin/ah")
                .with_args(["server", "start", "--no-access-point-loop", "--at-startup"])
                .with_environment(environment)
                .with_success_exit_statuses([3])
        };
        let (platform, artifact_path, artifact, expected_manager) = match case {
            Case::LinuxMarker => {
                let path = paths.linux_unit_path(&DAEMON_APP);
                let unit = render_linux_systemd_unit(&installer_spec(Some("home-manager")))
                    .expect("render");
                fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                fs::write(&path, &unit).expect("write unit");
                (
                    AutostartPlatform::Linux,
                    path,
                    unit,
                    "home-manager".to_owned(),
                )
            }
            #[cfg(unix)]
            Case::LinuxSymlink => {
                let store = fixture.root.join("store").join(DAEMON_APP.systemd_unit_name);
                let unit = render_linux_systemd_unit(&installer_spec(None)).expect("render");
                fs::create_dir_all(store.parent().expect("parent")).expect("mkdir");
                fs::write(&store, &unit).expect("write store unit");
                let path = paths.linux_unit_path(&DAEMON_APP);
                fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                std::os::unix::fs::symlink(&store, &path).expect("symlink unit");
                (AutostartPlatform::Linux, path, unit, "symlink".to_owned())
            }
            Case::LinuxSystemDir => {
                let path = system_dir.join(DAEMON_APP.systemd_unit_name);
                let unit = render_linux_systemd_unit(&installer_spec(None)).expect("render");
                fs::create_dir_all(&system_dir).expect("mkdir");
                fs::write(&path, &unit).expect("write system unit");
                (
                    AutostartPlatform::Linux,
                    path,
                    unit,
                    system_dir.display().to_string(),
                )
            }
            Case::MacosMarker => {
                let path = paths.macos_plist_path(&DAEMON_APP);
                let plist = render_macos_launchd_plist(&installer_spec(Some("nix-darwin")))
                    .expect("render");
                fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
                fs::write(&path, &plist).expect("write plist");
                (
                    AutostartPlatform::Macos,
                    path,
                    plist,
                    "nix-darwin".to_owned(),
                )
            }
        };
        let runner = FakeSupervisor::default().with_linger(false);
        *runner.systemd_is_enabled.lock().expect("is-enabled") = Some("enabled".to_owned());
        let engine =
            AutostartEngine::new(platform, paths.clone(), DAEMON_APP, &runner).with_uid(501);

        let status = engine.status(&fixture.spec());
        log.record(format!("{case:?}: status {status:?}"));
        let manager = status.managed_by.clone().unwrap_or_default();
        assert!(
            manager.contains(&expected_manager),
            "{case:?}: the registration must name its installer ({expected_manager}), got \
             {manager:?}; {}",
            log.hint()
        );
        assert_eq!(
            status.registration.as_deref().map(PathBuf::from),
            Some(artifact_path.clone()),
            "{case:?}: status reports where the installer put it; {}",
            log.hint()
        );
        assert_eq!(
            status.state,
            AutostartState::Enabled,
            "{case:?}; {}",
            log.hint()
        );
        assert!(
            !status.stale,
            "{case:?}: an installer's registration is never stale for AH to rewrite; {}",
            log.hint()
        );

        let enabled = engine.enable(&fixture.spec()).expect("enable");
        assert_eq!(
            enabled.action,
            AutostartAction::ManagedElsewhere,
            "{case:?}; {}",
            log.hint()
        );
        let disabled = engine.disable(&fixture.spec()).expect("disable");
        assert_eq!(
            disabled.action,
            AutostartAction::ManagedElsewhere,
            "{case:?}; {}",
            log.hint()
        );
        assert_eq!(
            fs::read_to_string(&artifact_path).ok().as_deref(),
            Some(artifact.as_str()),
            "{case:?}: neither verb may rewrite or remove the installer's artifact; {}",
            log.hint()
        );
        if matches!(case, Case::LinuxSystemDir) {
            assert!(
                !paths.linux_unit_path(&DAEMON_APP).exists(),
                "a user unit of the same name would shadow the installer's; {}",
                log.hint()
            );
        }
        log.record(format!("{case:?}: commands {:?}", runner.recorded()));
    }
}

/// `enable` with `start_now` off registers for the next login and does not
/// start the registration now. The daemon's startup service uses it beside a
/// running daemon (issue 2026-11-04, "enable starts the unit beside a running
/// daemon").
#[test]
fn test_enable_without_start_now_registers_without_starting() {
    let mut log = TestLog::create("test_enable_without_start_now_registers_without_starting");
    for (platform, start_command) in [
        (AutostartPlatform::Linux, "systemctl --user start"),
        (AutostartPlatform::Macos, "launchctl bootstrap"),
    ] {
        let fixture = Fixture::new();
        let runner = FakeSupervisor::default().with_linger(false);
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501);
        let outcome = engine.enable(&fixture.spec().with_start_now(false)).expect("enable");
        log.record(format!(
            "{platform:?}: {outcome:?}\ncommands {:?}",
            runner.recorded()
        ));
        assert!(
            outcome.status.registration.is_some(),
            "{platform:?}: the registration is written; {}",
            log.hint()
        );
        assert!(
            !runner.ran_any(start_command),
            "{platform:?}: start_now off must not run `{start_command}`; {}",
            log.hint()
        );

        // The default still starts it, which is what the background process
        // and a daemon-less `enable` rely on.
        let fixture = Fixture::new();
        let runner = FakeSupervisor::default().with_linger(false);
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501);
        engine.enable(&fixture.spec()).expect("enable");
        assert!(
            runner.ran_any(start_command),
            "{platform:?}: the default enable runs `{start_command}`; {}",
            log.hint()
        );
    }
}

/// `status` reports what the supervisor last recorded about the registration's
/// runs, and says so in a note when the last run failed (issue 2026-11-04,
/// "status does not report that the unit is failing"). A deliberate exit — 0,
/// or a declared success status such as 3 — is not a failure.
#[test]
fn test_status_reports_the_startup_services_last_failure() {
    let mut log = TestLog::create("test_status_reports_the_startup_services_last_failure");

    let cases: [(AutostartPlatform, &str, bool, Option<i32>); 5] = [
        (
            AutostartPlatform::Linux,
            "ActiveState=failed\nResult=exit-code\nExecMainStatus=1\n",
            true,
            Some(1),
        ),
        (
            AutostartPlatform::Linux,
            "ActiveState=inactive\nResult=success\nExecMainStatus=0\n",
            false,
            Some(0),
        ),
        (
            AutostartPlatform::Macos,
            "gui/501/com.agent-harbor.daemon = {\n\tstate = not running\n\tlast exit code = 1\n}\n",
            true,
            Some(1),
        ),
        (
            AutostartPlatform::Macos,
            "gui/501/com.agent-harbor.daemon = {\n\tstate = not running\n\tlast exit code = 3\n}\n",
            false,
            Some(3),
        ),
        (
            AutostartPlatform::Macos,
            "gui/501/com.agent-harbor.daemon = {\n\tstate = running\n\tlast exit code = (never exited)\n}\n",
            false,
            None,
        ),
    ];
    for (platform, answer, failed, exit_status) in cases {
        let fixture = Fixture::new();
        let runner = FakeSupervisor::default().with_linger(false);
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501);
        let spec = fixture.spec().with_success_exit_statuses([3]);
        engine.enable(&spec).expect("enable");
        match platform {
            AutostartPlatform::Linux => {
                *runner.systemd_show.lock().expect("show") = Some(answer.to_owned());
            }
            _ => *runner.launchd_print.lock().expect("print") = Some(answer.to_owned()),
        }
        let status = engine.status(&spec);
        log.record(format!("{platform:?} {answer:?}: {status:?}"));
        let run = status.last_run.clone().unwrap_or_else(|| {
            panic!(
                "{platform:?}: status must carry the supervisor's last-run record; {}",
                log.hint()
            )
        });
        assert_eq!(
            run.failed,
            failed,
            "{platform:?} {answer:?}; {}",
            log.hint()
        );
        assert_eq!(
            run.last_exit_status,
            exit_status,
            "{platform:?} {answer:?}; {}",
            log.hint()
        );
        let noted = status.notes.iter().any(|note| note.contains("last run failed"));
        assert_eq!(
            noted,
            failed,
            "{platform:?}: a failed last run is noted, a deliberate exit is not; {}",
            log.hint()
        );
    }

    // A supervisor that does not answer is not reported as a run.
    let fixture = Fixture::new();
    let runner = FakeSupervisor::default().with_linger(false);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    engine.enable(&fixture.spec()).expect("enable");
    assert_eq!(
        engine.status(&fixture.spec()).last_run,
        None,
        "{}",
        log.hint()
    );
}

/// The supervisor parsers on the forms the status probe must not misread.
///
/// **The inputs are hand-written**, not captured: no macOS host is available
/// to this suite. The `launchctl print` lines follow the shape of the fixture
/// in `ah-cli`'s `use_cmd::desktop::macos_isolated` tests and the
/// `last exit code = 78: EX_CONFIG` form recorded in
/// `nix/vm-recipes/macos-executor/README.md`; the `last terminating signal`
/// line follows launchd's documented `print` output and is unverified against
/// a real capture. The `systemctl show` forms are systemd's `KEY=VALUE`
/// property output (org.freedesktop.systemd1(5)).
#[test]
fn test_supervisor_run_parsers_read_suffixed_codes_signals_and_unloaded_units() {
    use ah_core::resident::autostart::{
        parse_launchctl_last_exit_code, parse_launchctl_print_run, parse_systemctl_show_run,
    };
    let mut log = TestLog::create(
        "test_supervisor_run_parsers_read_suffixed_codes_signals_and_unloaded_units",
    );

    // launchd appends the sysexits(3) name to the code.
    let suffixed = "gui/501/com.agent-harbor.daemon = {\n\tstate = not running\n\tlast exit code = 78: EX_CONFIG\n}\n";
    assert_eq!(
        parse_launchctl_last_exit_code(suffixed),
        Some(78),
        "{}",
        log.hint()
    );
    let run = parse_launchctl_print_run(suffixed, &[3]).expect("a run");
    log.record(format!("suffixed: {run:?}"));
    assert!(
        run.failed && run.last_exit_status == Some(78),
        "{}",
        log.hint()
    );

    // A job killed by a signal reports the signal instead of an exit code.
    let signalled = "gui/501/com.agent-harbor.daemon = {\n\tstate = not running\n\tlast terminating signal = Killed: 9\n}\n";
    let run = parse_launchctl_print_run(signalled, &[3]).expect("a run");
    log.record(format!("signalled: {run:?}"));
    assert!(
        run.failed,
        "a terminating signal is a failure; {}",
        log.hint()
    );
    assert_eq!(
        run.result.as_deref(),
        Some("signal: Killed: 9"),
        "{}",
        log.hint()
    );

    // The deliberate exits stay successes.
    let already_running = "\tlast exit code = 3\n";
    assert!(!parse_launchctl_print_run(already_running, &[3]).expect("a run").failed);
    assert_eq!(
        parse_launchctl_last_exit_code("\tlast exit code = (never exited)\n"),
        None
    );

    // systemd answers for a unit it never loaded with inactive/success, which
    // must not read as a clean last run.
    assert_eq!(
        parse_systemctl_show_run(
            "LoadState=not-found\nActiveState=inactive\nResult=success\nExecMainStatus=0\n"
        ),
        None,
        "{}",
        log.hint()
    );
    let loaded = parse_systemctl_show_run(
        "LoadState=loaded\nActiveState=failed\nResult=exit-code\nExecMainStatus=1\n",
    )
    .expect("a loaded unit's run");
    assert!(
        loaded.failed && loaded.last_exit_status == Some(1),
        "{}",
        log.hint()
    );
}

/// The LaunchAgent restarts after a crash only when the spec asks for it
/// (`KeepAlive = { SuccessfulExit = false; }`, launchd.plist(5)); the default,
/// which the background process keeps, is not kept alive at all.
#[test]
fn test_launch_agent_keep_alive_after_failure_renders_successful_exit_false() {
    use ah_core::resident::autostart::render_macos_launchd_plist;
    let mut log =
        TestLog::create("test_launch_agent_keep_alive_after_failure_renders_successful_exit_false");
    let fixture = Fixture::new();

    let default = render_macos_launchd_plist(&fixture.spec()).expect("render");
    log.record(format!("--- default ---\n{default}"));
    assert!(
        default.contains("\t<key>KeepAlive</key>\n\t<false/>\n"),
        "the default plist is not kept alive; {}",
        log.hint()
    );

    let kept = render_macos_launchd_plist(&fixture.spec().with_keep_alive_after_failure(true))
        .expect("render");
    log.record(format!("--- keep alive after failure ---\n{kept}"));
    assert!(
        kept.contains(
            "\t<key>KeepAlive</key>\n\t<dict>\n\t\t<key>SuccessfulExit</key>\n\t\t<false/>\n\t</dict>\n"
        ),
        "the daemon's plist restarts only an unsuccessful exit; {}",
        log.hint()
    );
    assert!(
        parse_macos_plist_argv(&kept).is_some(),
        "the dictionary form keeps the plist parseable; {}",
        log.hint()
    );
    // launchd has no start limit; a start that fails every time is paced by
    // ThrottleInterval instead of launchd's 10-second default.
    assert!(
        kept.contains(&format!(
            "\t<key>ThrottleInterval</key>\n\t<integer>{}</integer>\n",
            ah_core::resident::autostart::LAUNCHD_THROTTLE_INTERVAL_SECS
        )),
        "a job kept alive after failures carries a ThrottleInterval; {}",
        log.hint()
    );
    assert!(
        !default.contains("ThrottleInterval"),
        "a job that is not kept alive needs none; {}",
        log.hint()
    );
}

/// The `systemd --user` unit bounds its restarts: with `RestartSec=5s`,
/// systemd's default start limit (5 in 10 s) is never reached, so without an
/// explicit `StartLimitIntervalSec=`/`StartLimitBurst=` in `[Unit]` a start that
/// fails every time would be retried forever.
#[test]
fn test_systemd_unit_bounds_its_restarts_with_a_start_limit() {
    use ah_core::resident::autostart::{
        STARTUP_SERVICE_START_LIMIT_BURST, STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS,
        render_linux_systemd_unit,
    };
    let mut log = TestLog::create("test_systemd_unit_bounds_its_restarts_with_a_start_limit");
    let fixture = Fixture::new();
    let unit = render_linux_systemd_unit(&fixture.spec()).expect("render unit");
    log.record(format!("--- unit ---\n{unit}"));
    let unit_section = unit
        .split("[Unit]\n")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("the unit has a [Unit] section");
    for line in [
        format!("StartLimitIntervalSec={STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS}"),
        format!("StartLimitBurst={STARTUP_SERVICE_START_LIMIT_BURST}"),
    ] {
        assert!(
            unit_section.lines().any(|candidate| candidate == line),
            "[Unit] must carry {line}; {}",
            log.hint()
        );
    }
    // With RestartSec=5s the burst must fit inside the interval, or the limit
    // never triggers; checked when the test compiles.
    const { assert!(STARTUP_SERVICE_START_LIMIT_BURST * 5 < STARTUP_SERVICE_START_LIMIT_INTERVAL_SECS) };
}

/// `ConditionFileIsExecutable=` (specs/Agent-Harbor-GUI.md § "Background
/// Process Login Start From an AppImage", rules 1 and 4): a registration of
/// an AppImage is skipped at login, not retried, once the image is moved,
/// deleted or replaced by a file without the execute bit.
///
/// The condition is part of the registration: it is written into `[Unit]`
/// with `%` escaped, read back, and a unit whose condition differs from the
/// desired one is stale, so the next `enable` rewrites it; so is a unit
/// written with the first implementation's `ConditionPathExists=`. launchd
/// and the Run key cannot express it, and their renderers refuse a spec that
/// has one rather than drop it.
#[test]
fn test_systemd_unit_carries_the_executable_condition() {
    use ah_core::resident::autostart::{
        parse_linux_unit_condition_file_is_executable, render_linux_systemd_unit,
        render_macos_launchd_plist, render_windows_run_value,
    };
    let mut log = TestLog::create("test_systemd_unit_carries_the_executable_condition");
    let fixture = Fixture::new();
    let image = fixture.root.join("Agent Harbor 100%.AppImage");
    fs::write(&image, b"image").expect("write image");
    let spec = AutostartSpec::new(BACKGROUND_APP, &image)
        .with_args(["--background-process"])
        .with_condition_file_is_executable(&image);

    let unit = render_linux_systemd_unit(&spec).expect("render unit");
    log.record(format!("--- unit ---\n{unit}"));
    let unit_section = unit
        .split("[Unit]\n")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("the unit has a [Unit] section");
    let expected = format!(
        "ConditionFileIsExecutable={}",
        image.display().to_string().replace('%', "%%")
    );
    assert!(
        unit_section.lines().any(|line| line == expected),
        "[Unit] must carry {expected}; {}",
        log.hint()
    );
    assert!(!unit.contains("ConditionPathExists"), "{}", log.hint());
    assert_eq!(
        parse_linux_unit_condition_file_is_executable(&unit),
        Some(image.clone()),
        "the condition round-trips; {}",
        log.hint()
    );
    assert!(
        !render_linux_systemd_unit(&fixture.spec())
            .expect("plain unit")
            .contains("Condition"),
        "a spec without a condition writes none; {}",
        log.hint()
    );
    let newline = AutostartSpec::new(BACKGROUND_APP, &image)
        .with_condition_file_is_executable(fixture.root.join("a\nb"));
    assert!(
        render_linux_systemd_unit(&newline).is_err(),
        "{}",
        log.hint()
    );
    let relative =
        AutostartSpec::new(BACKGROUND_APP, &image).with_condition_file_is_executable("a/b");
    assert!(
        render_linux_systemd_unit(&relative).is_err(),
        "{}",
        log.hint()
    );
    // systemd strips trailing whitespace, joins a line ending in `\` with the
    // next, and ignores a condition path with `..`; none can be written.
    for unwritable in [
        "Agent Harbor.AppImage ",
        "Agent Harbor.AppImage\\",
        "../x.AppImage",
    ] {
        let spec = AutostartSpec::new(BACKGROUND_APP, &image)
            .with_condition_file_is_executable(fixture.root.join(unwritable));
        assert!(
            render_linux_systemd_unit(&spec).is_err(),
            "{unwritable:?} must be refused; {}",
            log.hint()
        );
    }
    assert!(render_macos_launchd_plist(&spec).is_err(), "{}", log.hint());
    assert!(render_windows_run_value(&spec).is_err(), "{}", log.hint());

    // Stale when the written condition is not the desired one.
    let runner = FakeSupervisor::default().with_linger(false);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        BACKGROUND_APP,
        &runner,
    );
    engine.enable(&spec).expect("enable");
    assert!(!engine.status(&spec).stale, "{}", log.hint());
    let without = AutostartSpec::new(BACKGROUND_APP, &image).with_args(["--background-process"]);
    let status = engine.status(&without);
    log.record(format!("status without the condition: {status:?}"));
    assert!(
        status.stale,
        "a differing condition is stale; {}",
        log.hint()
    );

    // The first implementation wrote ConditionPathExists=; such a unit is
    // stale, so the next launch rewrites it with the new condition.
    let unit_path = fixture.paths.linux_unit_path(&BACKGROUND_APP);
    let old = fs::read_to_string(&unit_path)
        .expect("read unit")
        .replace("ConditionFileIsExecutable=", "ConditionPathExists=");
    fs::write(&unit_path, &old).expect("write the old unit");
    log.record(format!("--- old unit ---\n{old}"));
    let status = engine.status(&spec);
    log.record(format!("status of the old unit: {status:?}"));
    assert!(
        status.stale,
        "a ConditionPathExists= unit is stale; {}",
        log.hint()
    );
}

/// The daemon's unit delegates its cgroup subtree (`Delegate=yes` in
/// `[Service]`), so the daemon can host runners that create session cgroups
/// (Agent Session Supervision §5, §9.2); the background process's unit does
/// not. A daemon unit written without it is stale, so the next `enable` (and
/// the daemon's self-heal) rewrites it.
#[test]
fn test_session_supervision_daemon_unit_delegates_its_cgroup() {
    use ah_core::resident::autostart::render_linux_systemd_unit;
    let mut log = TestLog::create("test_session_supervision_daemon_unit_delegates_its_cgroup");
    let fixture = Fixture::new();
    let spec = fixture.spec();
    let unit = render_linux_systemd_unit(&spec).expect("render unit");
    log.record(format!("--- daemon unit ---\n{unit}"));
    let service = unit
        .split("[Service]\n")
        .nth(1)
        .and_then(|rest| rest.split("\n[").next())
        .expect("the unit has a [Service] section");
    assert!(
        service.lines().any(|line| line == "Delegate=yes"),
        "[Service] must carry Delegate=yes; {}",
        log.hint()
    );
    let background = AutostartSpec::new(BACKGROUND_APP, &fixture.program);
    let background_unit = render_linux_systemd_unit(&background).expect("render unit");
    log.record(format!("--- background unit ---\n{background_unit}"));
    assert!(
        !background_unit.contains("Delegate="),
        "the background process's unit delegates nothing; {}",
        log.hint()
    );

    let runner = FakeSupervisor::default().with_linger(false);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    engine.enable(&spec).expect("enable");
    assert!(!engine.status(&spec).stale, "{}", log.hint());
    let unit_path = fixture.paths.linux_unit_path(&DAEMON_APP);
    let old = fs::read_to_string(&unit_path).expect("read unit").replace("Delegate=yes\n", "");
    fs::write(&unit_path, &old).expect("write the old unit");
    log.record(format!("--- old unit ---\n{old}"));
    let status = engine.status(&spec);
    log.record(format!("status of the old unit: {status:?}"));
    assert!(
        status.stale,
        "a daemon unit without Delegate=yes is stale; {}",
        log.hint()
    );
}

/// `Environment=` takes `$` literally: systemd.exec(5) says "Variable
/// expansion is not performed inside the strings and the `$` character has
/// no special meaning", while `%` specifiers are expanded, so only `%` is
/// doubled
/// (<https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html#Environment=>).
/// A value with `$` (a path such as `/home/u/cost$5`, or the AppImage
/// registration's extraction directory under a home that contains one) must
/// reach the program unchanged. A unit written by the earlier escaping, which
/// doubled `$`, is stale, so the next `enable` rewrites it.
#[test]
fn test_systemd_environment_keeps_dollar_and_doubles_percent() {
    use ah_core::resident::autostart::{parse_linux_unit_environment, render_linux_systemd_unit};
    let mut log = TestLog::create("test_systemd_environment_keeps_dollar_and_doubles_percent");
    let fixture = Fixture::new();
    let value = "/home/u/cost$5 100%/$HOME \"q\" back\\slash";
    let spec =
        AutostartSpec::new(DAEMON_APP, &fixture.program).with_environment([("AH_HOME", value)]);

    let unit = render_linux_systemd_unit(&spec).expect("render unit");
    log.record(format!("--- unit ---\n{unit}"));
    let expected = "Environment=\"AH_HOME=/home/u/cost$5 100%%/$HOME \\\"q\\\" back\\\\slash\"";
    assert!(
        unit.lines().any(|line| line == expected),
        "the unit must carry {expected}; {}",
        log.hint()
    );
    assert_eq!(
        parse_linux_unit_environment(&unit),
        vec![("AH_HOME".to_owned(), value.to_owned())],
        "the environment round-trips; {}",
        log.hint()
    );

    // A unit the earlier escaping wrote: `$` doubled, which systemd would
    // have passed on as `$$`.
    let runner = FakeSupervisor::default().with_linger(false);
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    engine.enable(&spec).expect("enable");
    assert!(!engine.status(&spec).stale, "{}", log.hint());
    let unit_path = fixture.paths.linux_unit_path(&DAEMON_APP);
    let doubled = fs::read_to_string(&unit_path)
        .expect("read unit")
        .replace("cost$5", "cost$$5")
        .replace("/$HOME", "/$$HOME");
    fs::write(&unit_path, &doubled).expect("write the old unit");
    log.record(format!("--- old unit ---\n{doubled}"));
    let status = engine.status(&spec);
    log.record(format!("status of the old unit: {status:?}"));
    assert!(
        status.stale,
        "a unit whose `$` was doubled is stale; {}",
        log.hint()
    );
}

/// Rule 4 of specs/Agent-Harbor-GUI.md § "Background Process Login Start From
/// an AppImage" (amendment of 2026-11-13): the Background Process unit is
/// bound to the graphical session when the user's session has one, and keeps
/// `default.target` when it does not.
///
/// systemd.special(7): `graphical-session.target` "is active whenever any
/// graphical session is running", a desktop's session target starts it with
/// `BindsTo=`, and services that only make sense in a graphical session use
/// `PartOf=graphical-session.target` so they stop with it
/// (https://www.freedesktop.org/software/systemd/man/latest/systemd.special.html#graphical-session.target).
/// Real files and the real engine; only systemctl's answers are recorded (the
/// `FakeSupervisor` header says why). Covers: the rendered unit; the engine
/// choosing the target from `systemctl --user is-active graphical-session.target`;
/// migration of the unit an earlier build wrote (`WantedBy=default.target`, no
/// `PartOf=`), which must read stale and be rewritten with its old
/// `default.target.wants` link removed; the fallback for a session without the
/// target or without a user bus; the daemon's unit, which must not change and
/// must not probe; and `disable` removing either link.
///
/// Unix-only: the migration and stray-link cases plant their links with
/// `std::os::unix::fs::symlink` (on Windows a symlink needs a privilege a
/// test host may lack).
#[cfg(unix)]
#[test]
fn test_graphical_session_registration_binds_to_the_session_or_falls_back() {
    use ah_core::resident::autostart::{
        AutostartAction, LinuxStartTarget, render_linux_systemd_unit, render_linux_systemd_unit_for,
    };
    let mut log =
        TestLog::create("test_graphical_session_registration_binds_to_the_session_or_falls_back");
    let fixture = Fixture::new();
    let tier1 = fixture.root.join("v1").join("bin").join("ah-background");
    fs::write(&tier1, b"#!/bin/sh\nexit 0\n").expect("write tier 1");
    let spec = AutostartSpec::new(BACKGROUND_APP, &tier1).with_graphical_session();
    let unit_dir = fixture.paths.linux_user_unit_dir();
    let unit_path = unit_dir.join(BACKGROUND_APP.systemd_unit_name);
    let graphical_link = unit_dir
        .join("graphical-session.target.wants")
        .join(BACKGROUND_APP.systemd_unit_name);
    let default_link = unit_dir.join("default.target.wants").join(BACKGROUND_APP.systemd_unit_name);
    let section = |unit: &str, name: &str| -> Vec<String> {
        unit.split(&format!("[{name}]\n"))
            .nth(1)
            .map(|rest| rest.split("\n[").next().unwrap_or("").lines().map(str::to_owned).collect())
            .unwrap_or_default()
    };

    // The unit as rendered for the session.
    let unit = render_linux_systemd_unit(&spec).expect("render unit");
    log.record(format!("--- graphical unit ---\n{unit}"));
    let unit_lines = section(&unit, "Unit");
    for wanted in [
        "After=graphical-session.target",
        "PartOf=graphical-session.target",
    ] {
        assert!(
            unit_lines.iter().any(|line| line == wanted),
            "[Unit] must carry {wanted}; {}",
            log.hint()
        );
    }
    assert_eq!(
        section(&unit, "Install"),
        vec!["WantedBy=graphical-session.target".to_owned()],
        "{}",
        log.hint()
    );
    let fallback =
        render_linux_systemd_unit_for(&spec, LinuxStartTarget::Default).expect("render fallback");
    log.record(format!("--- fallback unit ---\n{fallback}"));
    assert!(
        section(&fallback, "Unit")
            .iter()
            .any(|line| line == "PartOf=graphical-session.target"),
        "{}",
        log.hint()
    );
    assert_eq!(
        section(&fallback, "Install"),
        vec!["WantedBy=default.target".to_owned()],
        "{}",
        log.hint()
    );

    // Migration: the unit and link an earlier build wrote.
    let old =
        render_linux_systemd_unit(&AutostartSpec::new(BACKGROUND_APP, &tier1)).expect("old unit");
    assert!(!old.contains("PartOf="), "{}", log.hint());
    fs::create_dir_all(default_link.parent().expect("parent")).expect("wants dir");
    fs::write(&unit_path, &old).expect("write old unit");
    std::os::unix::fs::symlink(&unit_path, &default_link).expect("old link");
    let runner = FakeSupervisor::default()
        .with_linger(false)
        .with_graphical_session(Some("active"));
    let engine = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        BACKGROUND_APP,
        &runner,
    );
    let before = engine.status(&spec);
    log.record(format!(
        "status of the old unit in a graphical session: {before:?}"
    ));
    assert!(
        before.stale,
        "a unit installed into default.target is stale in a graphical session; {}",
        log.hint()
    );
    let enabled = engine.enable(&spec).expect("enable");
    log.record(format!(
        "after enable: {:?}\n{}",
        enabled.status,
        fs::read_to_string(&unit_path).unwrap_or_default()
    ));
    assert_eq!(
        fs::read_to_string(&unit_path).expect("unit"),
        unit,
        "the unit is rewritten for the session; {}",
        log.hint()
    );
    assert_eq!(
        fs::read_link(&graphical_link).ok(),
        Some(unit_path.clone()),
        "{}",
        log.hint()
    );
    assert!(
        default_link.symlink_metadata().is_err(),
        "the old default.target.wants link is removed; {}",
        log.hint()
    );
    assert!(
        runner.ran_any("systemctl --user start agent-harbor-background.service"),
        "{}",
        log.hint()
    );
    let after = engine.status(&spec);
    assert!(
        !after.stale && after.state == AutostartState::Enabled,
        "{after:?}; {}",
        log.hint()
    );
    assert_eq!(
        engine.enable(&spec).expect("again").action,
        AutostartAction::Unchanged,
        "{}",
        log.hint()
    );

    // A target that is starting (or reloading) is the session's: rule 4's
    // "active (or starting)". `is-active` exits non-zero for `activating`, so
    // only the word decides (systemctl(1), `is-active`).
    for answer in ["activating", "reloading"] {
        let runner = FakeSupervisor::default()
            .with_linger(false)
            .with_graphical_session(Some(answer));
        let engine = AutostartEngine::new(
            AutostartPlatform::Linux,
            fixture.paths.clone(),
            BACKGROUND_APP,
            &runner,
        );
        assert_eq!(
            engine.linux_start_target(&spec),
            LinuxStartTarget::GraphicalSession,
            "{answer}: {}",
            log.hint()
        );
        assert!(
            !engine.status(&spec).stale,
            "{answer}: the unit in graphical-session.target is current; {}",
            log.hint()
        );
    }

    // Without systemd's answer, status reports the link under the unit's own
    // target, and says which one it read.
    let silent = FakeSupervisor::default()
        .with_linger(false)
        .with_graphical_session(Some("active"));
    let silent_status = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        BACKGROUND_APP,
        &silent,
    )
    .status(&spec);
    log.record(format!("status without is-enabled: {silent_status:?}"));
    assert_eq!(
        silent_status.state,
        AutostartState::Enabled,
        "{}",
        log.hint()
    );
    assert!(
        silent_status
            .notes
            .iter()
            .any(|note| note.contains("graphical-session.target.wants symlink")),
        "{:?}; {}",
        silent_status.notes,
        log.hint()
    );

    // A session without the target, and a host without a user bus, fall back.
    for answer in [Some("inactive"), None] {
        let runner = FakeSupervisor::default().with_linger(false).with_graphical_session(answer);
        let engine = AutostartEngine::new(
            AutostartPlatform::Linux,
            fixture.paths.clone(),
            BACKGROUND_APP,
            &runner,
        );
        assert!(
            engine.status(&spec).stale,
            "{answer:?}: a unit bound to a session that is not there is stale; {}",
            log.hint()
        );
        engine.enable(&spec).expect("enable fallback");
        assert_eq!(
            fs::read_to_string(&unit_path).expect("unit"),
            fallback,
            "{answer:?}; {}",
            log.hint()
        );
        assert_eq!(
            fs::read_link(&default_link).ok(),
            Some(unit_path.clone()),
            "{answer:?}; {}",
            log.hint()
        );
        assert!(
            graphical_link.symlink_metadata().is_err(),
            "{answer:?}; {}",
            log.hint()
        );
        assert_eq!(
            engine.status(&spec).state,
            AutostartState::Enabled,
            "{answer:?}; {}",
            log.hint()
        );
        // Back into a graphical session: the link moves again.
        let graphical = FakeSupervisor::default()
            .with_linger(false)
            .with_graphical_session(Some("active"));
        AutostartEngine::new(
            AutostartPlatform::Linux,
            fixture.paths.clone(),
            BACKGROUND_APP,
            &graphical,
        )
        .enable(&spec)
        .expect("enable graphical");
        assert!(
            graphical_link.symlink_metadata().is_ok() && default_link.symlink_metadata().is_err(),
            "{}",
            log.hint()
        );
    }

    // `disable` removes either link.
    std::os::unix::fs::symlink(&unit_path, &default_link).expect("stray link");
    engine.disable(&spec).expect("disable");
    assert!(
        graphical_link.symlink_metadata().is_err()
            && default_link.symlink_metadata().is_err()
            && !unit_path.exists(),
        "{}",
        log.hint()
    );

    // The daemon's unit is not a graphical-session service: unchanged, no probe.
    let daemon_runner = FakeSupervisor::default()
        .with_linger(false)
        .with_graphical_session(Some("active"));
    let daemon = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &daemon_runner,
    );
    daemon.enable(&fixture.spec()).expect("enable daemon");
    let daemon_unit =
        fs::read_to_string(unit_dir.join(DAEMON_APP.systemd_unit_name)).expect("daemon unit");
    assert!(!daemon_unit.contains("PartOf="), "{}", log.hint());
    assert_eq!(
        section(&daemon_unit, "Install"),
        vec!["WantedBy=default.target".to_owned()],
        "{}",
        log.hint()
    );
    assert!(
        !daemon_runner.ran_any("graphical-session.target"),
        "the daemon must not probe the session; {}",
        log.hint()
    );
}

// =============================================================================
// a_test_process_cannot_change_the_real_hosts_login_registration
// =============================================================================

/// Every file under `root`, relative to it, sorted: what a refused mutation
/// must leave exactly as it found it.
fn files_under(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            out.push(path.strip_prefix(root).unwrap_or(&path).to_path_buf());
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                walk(&path, root, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// The engine for the real host refuses, from a test process whose home is
/// not redirected by `_AH_TEST_HOME`, to register or remove the login
/// registration — and refuses before it writes a file or runs a supervisor
/// command, naming the remedy.
///
/// Regression: a REST test drove the real onboarding backend's
/// `autostart disable`, which reached `AutostartEngine::for_current_host` and
/// wrote an enabled `agent-harbor-daemon.service` into the developer's own
/// `~/.config/systemd/user`, its `ExecStart` naming the test executable in a
/// cargo target directory. The guard is driven here over a per-test path root
/// (the injectable seam `with_real_host_guard`), so a broken guard writes into
/// the temporary directory this test inspects, never into a real home.
#[test]
fn a_test_process_cannot_change_the_real_hosts_login_registration() {
    let mut log = TestLog::create("a_test_process_cannot_change_the_real_hosts_login_registration");
    let unredirected_test = RealHostGuard {
        under_test: true,
        home_redirected: false,
    };
    for platform in BACKENDS {
        let fixture = Fixture::new();
        let before = files_under(&fixture.root);
        let runner = FakeSupervisor::default().with_linger(false);
        let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
            .with_uid(501)
            .with_real_host_guard(unredirected_test);

        for (operation, result) in [
            ("register", engine.enable(&fixture.spec())),
            ("remove", engine.disable(&fixture.spec())),
        ] {
            log.record(format!("{platform:?} {operation}: {result:?}"));
            let err = result.expect_err("a test's change to the real host must be refused");
            assert!(
                matches!(err, AutostartError::RealHostUnderTest { .. }),
                "{platform:?} {operation}: refused as a test isolation error, got {err:?}; {}",
                log.hint()
            );
            let message = err.to_string();
            for remedy in ["_AH_TEST_HOME", "AutostartPaths::for_test", operation] {
                assert!(
                    message.contains(remedy),
                    "{platform:?}: the refusal names {remedy:?}: {message}; {}",
                    log.hint()
                );
            }
        }

        // NOTHING happened: no file, no directory, no supervisor command, no
        // Run-key value.
        let after = files_under(&fixture.root);
        log.record(format!(
            "{platform:?}: files before {before:?} after {after:?} commands {:?}",
            runner.recorded()
        ));
        assert_eq!(
            before,
            after,
            "{platform:?}: a refused mutation writes nothing; {}",
            log.hint()
        );
        assert!(
            runner.recorded().is_empty(),
            "{platform:?}: a refused mutation runs no supervisor command; {}",
            log.hint()
        );
        assert_eq!(runner.run_key_len(), 0, "{platform:?}; {}", log.hint());
    }

    // The guard refuses only that case: a redirected test, and any process
    // that is not a test (the real `ah`), register as before.
    for allowed in [
        RealHostGuard {
            under_test: true,
            home_redirected: true,
        },
        RealHostGuard {
            under_test: false,
            home_redirected: false,
        },
    ] {
        for platform in BACKENDS {
            let fixture = Fixture::new();
            let runner = FakeSupervisor::default().with_linger(false);
            let engine = AutostartEngine::new(platform, fixture.paths.clone(), DAEMON_APP, &runner)
                .with_uid(501)
                .with_real_host_guard(allowed);
            let outcome = engine.enable(&fixture.spec());
            log.record(format!("{allowed:?} {platform:?}: {outcome:?}"));
            let outcome = outcome.unwrap_or_else(|err| {
                panic!(
                    "{allowed:?} {platform:?} must register: {err}; {}",
                    log.hint()
                )
            });
            assert!(
                outcome.status.registration.is_some(),
                "{allowed:?} {platform:?}: registered; {}",
                log.hint()
            );
            engine.disable(&fixture.spec()).unwrap_or_else(|err| {
                panic!(
                    "{allowed:?} {platform:?} must remove: {err}; {}",
                    log.hint()
                )
            });
        }
    }
}

/// The engine for the real host carries the guard, built from this process:
/// under the test runner it knows it is a test, and it is redirected exactly
/// when `_AH_TEST_HOME` is set. Only inspected, never mutated: calling
/// `enable` on it here is what the guard exists to prevent.
#[test]
fn the_real_hosts_engine_is_guarded_from_the_process_it_runs_in() {
    let mut log = TestLog::create("the_real_hosts_engine_is_guarded_from_the_process_it_runs_in");
    let engine = AutostartEngine::for_current_host(DAEMON_APP).expect("the real host's engine");
    let guard = engine.real_host_guard();
    log.record(format!("guard {guard:?}"));
    let redirected = std::env::var_os(ah_core::user_home::AH_TEST_HOME_ENV)
        .is_some_and(|value| !value.is_empty());
    assert_eq!(
        guard,
        Some(RealHostGuard {
            under_test: true,
            home_redirected: redirected,
        }),
        "this test executable is a test process; {}",
        log.hint()
    );
}

// =============================================================================
// DMI-AREQ1 decision D6: the launchd start of the daemon
// =============================================================================

/// `launchctl print` names the job's pid only while the job runs; the pid is
/// launchd's answer, read from the job's own `pid =` line.
#[test]
fn launchd_job_pid_is_read_from_print() {
    let mut log = TestLog::create("launchd_job_pid_is_read_from_print");
    let fixture = Fixture::new();
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    assert_eq!(engine.macos_job_pid(), None, "not loaded: no pid");
    *runner.launchd_print.lock().expect("print") =
        Some("gui/501/com.agent-harbor.daemon = {\n\tstate = not running\n}\n".to_owned());
    assert_eq!(engine.macos_job_pid(), None, "loaded, not running: no pid");
    *runner.launchd_print.lock().expect("print") = Some(
        "gui/501/com.agent-harbor.daemon = {\n\tstate = running\n\tpid = 4242\n\tendpoints = {\n\t\tpid = 7\n\t}\n}\n"
            .to_owned(),
    );
    assert_eq!(engine.macos_job_pid(), Some(4242), "{}", log.hint());
    log.record(format!("commands: {:?}", runner.recorded()));
    let linux = AutostartEngine::new(
        AutostartPlatform::Linux,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    assert_eq!(linux.macos_job_pid(), None, "macOS only");
}

/// With no registration, the start registers the LaunchAgent (the plist of
/// `spec`), loads it into the per-user domain and kickstarts it, in that order,
/// and never touches the system domain.
#[test]
fn launchd_start_registers_loads_and_kickstarts() {
    let mut log = TestLog::create("launchd_start_registers_loads_and_kickstarts");
    let fixture = Fixture::new();
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    engine.macos_start_now(&fixture.spec()).expect("start");
    let commands = runner.recorded();
    log.record(format!("commands: {commands:?}"));
    let plist_path = fixture.paths.macos_plist_path(&DAEMON_APP);
    let plist = fs::read_to_string(&plist_path).expect("the plist was registered");
    assert_eq!(
        parse_macos_plist_argv(&plist),
        Some(fixture.spec().argv().expect("argv")),
        "{}",
        log.hint()
    );
    let bootstrap = format!("launchctl bootstrap gui/501 {}", plist_path.display());
    let kickstart = "launchctl kickstart gui/501/com.agent-harbor.daemon".to_owned();
    let at = |wanted: &str| commands.iter().position(|command| command == wanted);
    assert!(
        matches!((at(&bootstrap), at(&kickstart)), (Some(b), Some(k)) if b < k),
        "{commands:?}; {}",
        log.hint()
    );
    assert!(
        !runner.ran_any(" system"),
        "never the system domain: {commands:?}"
    );
}

/// A job launchd already holds is not loaded again; it is only kickstarted.
#[test]
fn launchd_start_of_a_loaded_job_only_kickstarts_it() {
    let mut log = TestLog::create("launchd_start_of_a_loaded_job_only_kickstarts_it");
    let fixture = Fixture::new();
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    engine.enable(&fixture.spec().with_start_now(false)).expect("register");
    *runner.launchd_print.lock().expect("print") =
        Some("gui/501/com.agent-harbor.daemon = {\n\tstate = not running\n}\n".to_owned());
    runner.commands.lock().expect("commands").clear();
    engine.macos_start_now(&fixture.spec()).expect("start");
    let commands = runner.recorded();
    log.record(format!("commands: {commands:?}"));
    assert!(
        !runner.ran_any("launchctl bootstrap"),
        "{commands:?}; {}",
        log.hint()
    );
    assert!(
        runner.ran_any("launchctl kickstart"),
        "{commands:?}; {}",
        log.hint()
    );
}

/// A stale registration of another daemon profile is not rewritten and not
/// started: it would start a daemon the caller does not wait for. The error
/// names the plist; nothing is loaded or started.
#[test]
fn launchd_start_refuses_a_registration_of_another_profile() {
    let mut log = TestLog::create("launchd_start_refuses_a_registration_of_another_profile");
    let fixture = Fixture::new();
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    let other = AutostartSpec::new(DAEMON_APP, &fixture.program)
        .with_args(["server", "start", "--no-access-point-loop"])
        .with_environment([(
            "AH_HOME",
            fixture.root.join("other-home").display().to_string(),
        )]);
    engine.enable(&other.with_start_now(false)).expect("register the other profile");
    let before = fs::read_to_string(fixture.paths.macos_plist_path(&DAEMON_APP)).expect("plist");
    runner.commands.lock().expect("commands").clear();
    let error = engine.macos_start_now(&fixture.spec()).expect_err("another profile");
    log.record(format!("error: {error}"));
    assert!(
        error.to_string().contains("another profile"),
        "{error}; {}",
        log.hint()
    );
    assert_eq!(
        fs::read_to_string(fixture.paths.macos_plist_path(&DAEMON_APP)).expect("plist"),
        before,
        "the other profile's registration is left as it was"
    );
    assert!(
        !runner.ran_any("bootstrap") && !runner.ran_any("kickstart"),
        "{:?}",
        runner.recorded()
    );
}

/// launchd refusing the load is an error naming launchd's answer, and the job
/// is not started any other way.
#[test]
fn launchd_start_reports_a_refused_bootstrap() {
    struct Refusing(FakeSupervisor);
    impl CommandRunner for Refusing {
        fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
            if command.args.first().is_some_and(|arg| arg == "bootstrap") {
                self.0.commands.lock().expect("commands").push(command.clone());
                return Ok(CommandOutput {
                    code: Some(5),
                    stdout: String::new(),
                    stderr: "Bootstrap failed: 5: Input/output error".to_owned(),
                });
            }
            self.0.capture(command)
        }
    }
    let mut log = TestLog::create("launchd_start_reports_a_refused_bootstrap");
    let fixture = Fixture::new();
    let runner = Refusing(FakeSupervisor::default());
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    );
    let error = engine.macos_start_now(&fixture.spec()).expect_err("refused");
    let text = format!("{:#}", anyhow::Error::from(error));
    log.record(format!("error: {text}"));
    assert!(text.contains("did not load"), "{text}; {}", log.hint());
    assert!(text.contains("Bootstrap failed"), "{text}; {}", log.hint());
    assert!(!runner.0.ran_any("kickstart"), "{:?}", runner.0.recorded());
}

// =============================================================================
// Never displace the bundle (operator decision of 2026-11-21)
// =============================================================================

/// An installed app bundle's daemon binary under `apps`.
fn install_app_bundle(apps: &Path) -> PathBuf {
    let daemon = apps
        .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_NAME)
        .join(ah_core::resident::autostart::MACOS_APP_BUNDLE_DAEMON);
    fs::create_dir_all(daemon.parent().expect("parent")).expect("bundle dir");
    fs::write(&daemon, b"#!/bin/sh\nexit 0\n").expect("bundle daemon");
    daemon
}

fn registered_program(fixture: &Fixture) -> PathBuf {
    let plist = fs::read_to_string(fixture.paths.macos_plist_path(&DAEMON_APP)).expect("plist");
    PathBuf::from(parse_macos_plist_argv(&plist).expect("argv")[0].clone())
}

/// With the Agent Harbor app bundle installed, the LaunchAgent is never
/// written or rewritten to name another build (here the fixture's program,
/// standing in for a Nix-store or activation-store `ah`): `enable` and the
/// launchd start both register the bundle's daemon binary, and a registration
/// that already names the bundle keeps it although the bundle is found in no
/// search directory.
#[test]
fn with_the_app_bundle_installed_a_registration_never_names_another_build() {
    let mut log =
        TestLog::create("with_the_app_bundle_installed_a_registration_never_names_another_build");
    let mut fixture = Fixture::new();
    let apps = fixture.root.join("Applications");
    let bundle = install_app_bundle(&apps);
    fixture.paths = fixture.paths.clone().with_macos_app_bundle_dirs(vec![apps.clone()]);
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    let outcome = engine.enable(&fixture.spec().with_start_now(false)).expect("enable");
    log.record(format!("enable: {outcome:?}"));
    assert_eq!(registered_program(&fixture), bundle, "{}", log.hint());
    assert!(
        outcome.status.notes.iter().any(|n| n.contains("never displaces the bundle")),
        "{:?}; {}",
        outcome.status.notes,
        log.hint()
    );
    // The launchd start with another build's spec leaves the bundle in place.
    engine.macos_start_now(&fixture.spec()).expect("start");
    assert_eq!(registered_program(&fixture), bundle, "{}", log.hint());
    // Found in no search directory any more, the registered bundle still
    // holds: a registration naming the bundle is never rewritten away from it.
    fixture.paths = fixture.paths.clone().with_macos_app_bundle_dirs(Vec::new());
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    engine.macos_start_now(&fixture.spec()).expect("start");
    engine.enable(&fixture.spec().with_start_now(false)).expect("enable");
    assert_eq!(registered_program(&fixture), bundle, "{}", log.hint());
}

fn registered_ah_bin(fixture: &Fixture) -> Option<String> {
    let plist = fs::read_to_string(fixture.paths.macos_plist_path(&DAEMON_APP)).expect("plist");
    ah_core::resident::autostart::parse_macos_plist_environment(&plist)
        .into_iter()
        .find(|(key, _)| key == "AH_BIN")
        .map(|(_, value)| value)
}

/// The registration a process launched through another `ah` writes while the
/// app bundle is installed: the process identifies by that launcher (its
/// `AH_BIN`, `specs/Live-Upgrades.md` § Daemon identity), so the spec's
/// program and its captured `AH_BIN` both name the launcher, here a shell
/// wrapper standing in for a Homebrew `ah` script that execs other builds.
fn launcher_spec(fixture: &Fixture, launcher: &Path) -> AutostartSpec {
    AutostartSpec::new(DAEMON_APP, launcher)
        .with_args(["server", "start", "--no-access-point-loop"])
        .with_environment([
            (
                "AH_HOME",
                fixture.root.join("ah-home").display().to_string(),
            ),
            ("AH_BIN", launcher.display().to_string()),
        ])
}

/// With the app bundle installed, a registration that names the bundle's
/// daemon binary carries no `AH_BIN` that names another program. The
/// launchd-started daemon identifies itself by `AH_BIN` when it is set
/// (`specs/Live-Upgrades.md` § Daemon identity (LU-M1)) and launches its
/// sessions with it, so a registration whose program is the bundle but whose
/// `AH_BIN` names the launcher of the process that wrote it would start a
/// bundle daemon that publishes the launcher as its identity. Clients then
/// do not recognise the bundle's daemon and replace it (observed on m4,
/// 2026-12-11, issue
/// `2026-12-11-a-bundle-daemon-registered-from-a-wrapped-ah-publishes-the-wrapper-as-its-identity-so-clients-replace-it`).
/// Covers `enable` (the CLI and the daemon's self-heal), the launchd start
/// of a client, and the rewrite of a registration that already carries the
/// foreign `AH_BIN`.
#[test]
fn a_bundle_registration_never_carries_an_ah_bin_naming_another_program() {
    let mut log =
        TestLog::create("a_bundle_registration_never_carries_an_ah_bin_naming_another_program");
    let mut fixture = Fixture::new();
    let apps = fixture.root.join("Applications");
    let bundle = install_app_bundle(&apps);
    fixture.paths = fixture.paths.clone().with_macos_app_bundle_dirs(vec![apps]);
    let launcher = fixture.root.join("homebrew").join("bin").join("ah");
    fs::create_dir_all(launcher.parent().expect("parent")).expect("launcher dir");
    fs::write(&launcher, b"#!/bin/sh\nexec \"$AH_DOGFOOD_BUILD\" \"$@\"\n").expect("launcher");
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    let bundle_text = bundle.display().to_string();

    // `enable` from the wrapped process.
    let outcome = engine
        .enable(&launcher_spec(&fixture, &launcher).with_start_now(false))
        .expect("enable");
    log.record(format!("enable: {outcome:?}"));
    assert_eq!(registered_program(&fixture), bundle, "{}", log.hint());
    assert_eq!(
        registered_ah_bin(&fixture).as_deref(),
        Some(bundle_text.as_str()),
        "the registration's AH_BIN must name the program it starts; {}",
        log.hint()
    );

    // A registration written earlier with the launcher's AH_BIN beside the
    // bundle program is stale, and a launchd start rewrites it.
    let plist_path = fixture.paths.macos_plist_path(&DAEMON_APP);
    let plist = fs::read_to_string(&plist_path).expect("plist");
    let entry = |value: &str| format!("<key>AH_BIN</key>\n\t\t<string>{value}</string>");
    assert!(
        plist.contains(&entry(&bundle_text)),
        "{plist}; {}",
        log.hint()
    );
    fs::write(
        &plist_path,
        plist.replace(
            &entry(&bundle_text),
            &entry(&launcher.display().to_string()),
        ),
    )
    .expect("write foreign plist");
    log.record(format!(
        "planted: {}",
        fs::read_to_string(&plist_path).expect("plist")
    ));
    assert_eq!(
        registered_ah_bin(&fixture),
        Some(launcher.display().to_string()),
        "the planted registration names the launcher; {}",
        log.hint()
    );
    engine.macos_start_now(&launcher_spec(&fixture, &launcher)).expect("start");
    log.record(format!(
        "after start: {}",
        fs::read_to_string(&plist_path).expect("plist")
    ));
    assert_eq!(registered_program(&fixture), bundle, "{}", log.hint());
    assert_eq!(
        registered_ah_bin(&fixture).as_deref(),
        Some(bundle_text.as_str()),
        "{}",
        log.hint()
    );

    // A spec that sets no AH_BIN registers none: the daemon then identifies
    // by the executable launchd runs, the bundle's.
    engine.enable(&fixture.spec().with_start_now(false)).expect("enable");
    assert_eq!(registered_program(&fixture), bundle, "{}", log.hint());
    assert_eq!(registered_ah_bin(&fixture), None, "{}", log.hint());

    // A spec whose program already is the bundle's daemon binary (a process
    // of the bundle that inherited the launcher's AH_BIN) is kept with an
    // AH_BIN naming that binary too.
    let (kept, note) = engine.keep_app_bundle(
        &AutostartSpec::new(DAEMON_APP, &bundle)
            .with_environment([("AH_BIN", launcher.display().to_string())]),
    );
    assert_eq!(note, None, "{}", log.hint());
    assert_eq!(kept.program, bundle, "{}", log.hint());
    assert_eq!(
        kept.environment,
        vec![("AH_BIN".to_owned(), bundle_text.clone())],
        "{}",
        log.hint()
    );
}

/// With no app bundle installed there is nothing to displace: the
/// registration names the build that asks (a Nix-store or activation-store
/// `ah`), so the daemon is still started through launchd.
#[test]
fn without_the_app_bundle_the_registration_names_the_build_that_asks() {
    let mut log =
        TestLog::create("without_the_app_bundle_the_registration_names_the_build_that_asks");
    let mut fixture = Fixture::new();
    let apps = fixture.root.join("Applications");
    fs::create_dir_all(&apps).expect("apps");
    fixture.paths = fixture.paths.clone().with_macos_app_bundle_dirs(vec![apps]);
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501);
    engine.macos_start_now(&fixture.spec()).expect("start");
    log.record(format!("commands: {:?}", runner.recorded()));
    assert_eq!(
        registered_program(&fixture),
        fixture.program,
        "{}",
        log.hint()
    );
    assert!(runner.ran_any("launchctl kickstart"), "{}", log.hint());
}

/// The launchd start of the daemon (DMI-AREQ1 decision D6,
/// `AutostartEngine::macos_start_now`) is a mutation of the real host like
/// `enable` and `disable`: from a test process whose home is not redirected it
/// is refused before it writes the plist or runs `launchctl`, and a redirected
/// test starts the job as before.
#[test]
fn a_test_process_cannot_start_a_job_in_the_real_hosts_launchd_domain() {
    let mut log =
        TestLog::create("a_test_process_cannot_start_a_job_in_the_real_hosts_launchd_domain");
    let fixture = Fixture::new();
    let before = files_under(&fixture.root);
    let runner = FakeSupervisor::default();
    let engine = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501)
    .with_real_host_guard(RealHostGuard {
        under_test: true,
        home_redirected: false,
    });
    let error = engine.macos_start_now(&fixture.spec()).expect_err("refused");
    log.record(format!("error: {error}; commands {:?}", runner.recorded()));
    assert!(
        matches!(
            error,
            AutostartError::RealHostUnderTest {
                operation: "start",
                ..
            }
        ),
        "refused as a test isolation error naming the start, got {error:?}; {}",
        log.hint()
    );
    assert_eq!(
        before,
        files_under(&fixture.root),
        "nothing written; {}",
        log.hint()
    );
    assert!(
        runner.recorded().is_empty(),
        "no launchctl ran; {}",
        log.hint()
    );

    let redirected = AutostartEngine::new(
        AutostartPlatform::Macos,
        fixture.paths.clone(),
        DAEMON_APP,
        &runner,
    )
    .with_uid(501)
    .with_real_host_guard(RealHostGuard {
        under_test: true,
        home_redirected: true,
    });
    redirected
        .macos_start_now(&fixture.spec())
        .expect("a redirected test starts the job");
    assert!(
        runner.ran_any("launchctl kickstart"),
        "{:?}; {}",
        runner.recorded(),
        log.hint()
    );
}
