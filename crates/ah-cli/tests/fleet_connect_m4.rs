// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet Connect M4's two whole-product guards:
//!
//! * `test_resident_mode_toggles_never_elevate` — neither mode, in either
//!   direction, on any platform, asks for administrator privileges.
//! * `test_package_postinstall_activates_no_resident_mode` — packaging installs
//!   software and activates nothing; uninstall removes what activation wrote.
//!
//! Both are negative assertions, so both are written to be falsifiable: the
//! elevation test runs the **real `ah` binary** against PATH shims that would
//! record an escalation if one happened, and the packaging test **executes** the
//! maintainer scripts against an isolated profile rather than grepping them.

use ah_process_output::ReliableOutput;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use ah_core::resident::autostart::{
    AutostartEngine, AutostartPaths, AutostartPlatform, AutostartSpec, BACKGROUND_APP,
    CommandOutput, CommandRunner, CommandSpec, DAEMON_APP, elevation_reason,
};

// =============================================================================
// Test log
// =============================================================================

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn create(name: &str) -> Self {
        let dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-cli")
            .join("fleet-connect-m4");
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

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("repo root")
        .to_path_buf()
}

fn read_repo(relative: &str) -> String {
    let path = repo_root().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
}

// =============================================================================
// test_resident_mode_toggles_never_elevate
// =============================================================================

/// Records every command and answers the probes, so the whole enable/disable
/// path can be replayed for all three backends on any host.
#[derive(Default)]
struct RecordingSupervisor {
    commands: Mutex<Vec<CommandSpec>>,
    run_key: Mutex<BTreeMap<String, String>>,
}

impl RecordingSupervisor {
    fn recorded(&self) -> Vec<String> {
        self.commands
            .lock()
            .expect("commands")
            .iter()
            .map(CommandSpec::rendered)
            .collect()
    }
}

impl CommandRunner for RecordingSupervisor {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands").push(command.clone());
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        let ok = |stdout: String| {
            Ok(CommandOutput {
                code: Some(0),
                stdout,
                stderr: String::new(),
            })
        };
        match (command.program.as_str(), args.as_slice()) {
            ("loginctl", ["show-user", _, "--property=Linger"]) => ok("Linger=no\n".to_owned()),
            // A desktop session that starts graphical-session.target (GNOME,
            // Plasma), so the Background Process unit is installed there
            // (specs/Agent-Harbor-GUI.md § "Background Process Login Start From
            // an AppImage", rule 4).
            ("systemctl", ["--user", "is-active", "graphical-session.target"]) => {
                ok("active\n".to_owned())
            }
            ("reg", ["add", _, "/v", name, "/t", _, "/d", data, "/f"]) => {
                self.run_key
                    .lock()
                    .expect("run key")
                    .insert((*name).to_owned(), (*data).to_owned());
                ok(String::new())
            }
            ("reg", ["delete", _, "/v", name, "/f"]) => {
                self.run_key.lock().expect("run key").remove(*name);
                ok(String::new())
            }
            ("reg", ["query", key, "/v", name]) => {
                match self.run_key.lock().expect("run key").get(*name).cloned() {
                    Some(data) => ok(format!("{key}\n    {name}    REG_SZ    {data}\n")),
                    None => Ok(CommandOutput {
                        code: Some(1),
                        stdout: String::new(),
                        stderr: String::new(),
                    }),
                }
            }
            _ => ok(String::new()),
        }
    }
}

/// Neither `autostart` nor `remote-tasks`, in either direction, invokes `sudo`,
/// `osascript`-with-administrator-privileges, or an elevated SCM call — on any
/// platform.
///
/// Three layers, because no one of them is sufficient:
///
/// 1. **Every backend, both directions, in process.** The Linux, macOS and
///    Windows registration paths are driven through an injected runner that
///    records what they would execute, and every recorded command is classified
///    by the production [`elevation_reason`]. This is the only layer that can
///    cover a platform the test is not running on.
/// 2. **The classifier is itself falsifiable.** A table of known-elevating
///    commands must all be rejected, so a classifier that quietly returned
///    `None` for everything — which would make layer 1 vacuous — fails here.
/// 3. **The real binary, both commands, both directions.** `ah daemon
///    autostart` and `ah server remote-tasks` run as real subprocesses with
///    `sudo`, `doas`, `pkexec`, `osascript`, `runas` and `sc` shimmed onto
///    `PATH`. Any of them firing leaves a file behind. This is the layer that
///    covers the code the other two do not reach — including the config write
///    and the daemon poke.
#[test]
fn test_resident_mode_toggles_never_elevate() {
    let mut log = TestLog::create("test_resident_mode_toggles_never_elevate");

    // ---- Layer 1: every backend, both directions -----------------------
    for platform in [
        AutostartPlatform::Linux,
        AutostartPlatform::Macos,
        AutostartPlatform::Windows,
    ] {
        let temp = tempfile::tempdir().expect("tempdir");
        let program = temp.path().join("bin").join("ah");
        fs::create_dir_all(program.parent().expect("parent")).expect("create bin");
        fs::write(&program, b"#!/bin/sh\nexit 0\n").expect("write program");
        let paths =
            AutostartPaths::for_test(temp.path().join("home"), Some(temp.path().join("config")));
        let runner = RecordingSupervisor::default();

        for app in [DAEMON_APP, BACKGROUND_APP] {
            let engine = AutostartEngine::new(platform, paths.clone(), app, &runner).with_uid(501);
            let spec = AutostartSpec::new(app, &program)
                .with_args(["server", "start"])
                .with_environment([("AH_HOME", temp.path().display().to_string())]);
            engine.enable(&spec).expect("enable must succeed");
            engine.disable(&spec).expect("disable must succeed");
        }

        let recorded = runner.recorded();
        log.record(format!("{platform:?} commands={recorded:?}"));
        assert!(
            !recorded.is_empty(),
            "{platform:?}: the backend must actually have run something, or this assertion \
             proves nothing; {}",
            log.hint()
        );
        for command in runner.commands.lock().expect("commands").iter() {
            assert_eq!(
                elevation_reason(command),
                None,
                "{platform:?}: `{}` would ask for administrator privileges; {}",
                command.rendered(),
                log.hint()
            );
        }
    }

    // ---- Layer 2: the classifier is not vacuous ------------------------
    let elevating = [
        CommandSpec::new("sudo", ["systemctl", "enable", "ah"]),
        CommandSpec::new("/usr/bin/pkexec", ["true"]),
        CommandSpec::new("doas", ["true"]),
        CommandSpec::new(
            "osascript",
            ["-e", "do shell script \"x\" with administrator privileges"],
        ),
        CommandSpec::new("sc.exe", ["create", "AgentHarbor", "binPath=", "ah.exe"]),
        CommandSpec::new(
            "powershell",
            ["-Command", "Start-Process ah.exe -Verb RunAs"],
        ),
        CommandSpec::new("launchctl", ["bootstrap", "system", "/Library/x.plist"]),
        CommandSpec::new("systemctl", ["enable", "--now", "agent-harbor.service"]),
        // `--global` looks like the per-user verb and is not: systemctl(1)
        // operates on `/etc/systemd/user`, which is root-owned and decides for
        // every account on the machine. It is the substitution a backend would
        // reach for after being told "--user only", so it is pinned here.
        CommandSpec::new(
            "systemctl",
            ["--global", "enable", "agent-harbor-daemon.service"],
        ),
        CommandSpec::new(
            "reg",
            ["add", r"HKLM\Software\Microsoft\Windows\CurrentVersion\Run"],
        ),
        CommandSpec::new("schtasks", ["/create", "/ru", "SYSTEM", "/tn", "ah"]),
    ];
    for command in &elevating {
        assert!(
            elevation_reason(command).is_some(),
            "`{}` must be classified as elevating, or the assertions above are vacuous; {}",
            command.rendered(),
            log.hint()
        );
    }
    // …and the per-user mechanisms must NOT be classified as elevating, or the
    // guard would block the very thing it exists to permit.
    for command in [
        CommandSpec::new(
            "systemctl",
            ["--user", "start", "agent-harbor-daemon.service"],
        ),
        CommandSpec::new("launchctl", ["bootstrap", "gui/501", "/Users/a/x.plist"]),
        CommandSpec::new(
            "reg",
            ["add", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run"],
        ),
        CommandSpec::new("loginctl", ["show-user", "1000", "--property=Linger"]),
    ] {
        assert_eq!(
            elevation_reason(&command),
            None,
            "`{}` is the per-user mechanism and must be allowed; {}",
            command.rendered(),
            log.hint()
        );
    }

    // ---- Layer 3: the real binary, both commands, both directions ------
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonicalize temp root");
    let shim_dir = root.join("elevation-shims");
    let tripwire = root.join("elevation.log");
    fs::create_dir_all(&shim_dir).expect("create shim dir");
    let shims = [
        "sudo",
        "doas",
        "pkexec",
        "su",
        "osascript",
        "runas",
        "sc",
        "gsudo",
        "schtasks",
    ];
    for shim in shims {
        let path = shim_dir.join(shim);
        let script = format!(
            "#!/bin/sh\nprintf '{shim} %s\\n' \"$*\" >> \"{}\"\nexit 1\n",
            tripwire.display()
        );
        #[cfg(unix)]
        ah_test_process_tree::write_executable(&path, script).expect("write shim");
        #[cfg(not(unix))]
        fs::write(&path, script).expect("write shim");
    }

    let home = root.join("home");
    let ah_home = root.join("ah-home");
    let state = root.join("state");
    let runtime = root.join("run");
    for dir in [&home, &ah_home, &state, &runtime] {
        fs::create_dir_all(dir).expect("create isolated dir");
    }
    let base_path = std::env::var("PATH").unwrap_or_default();

    let run = |args: &[&str]| -> std::process::Output {
        Command::new(ah_bin())
            .args(args)
            .env("PATH", format!("{}:{base_path}", shim_dir.display()))
            .env("HOME", &home)
            // `AutostartPaths::from_env` deliberately defeats `$HOME`, so the
            // registration would otherwise land in the developer's real
            // ~/Library/LaunchAgents. `_AH_TEST_HOME` is the sanctioned hook.
            .env("_AH_TEST_HOME", &home)
            .env("AH_HOME", &ah_home)
            .env("XDG_STATE_HOME", &state)
            .env("XDG_CONFIG_HOME", root.join("config"))
            .env("XDG_RUNTIME_DIR", &runtime)
            .env("AH_DAEMON_PID_FILE", root.join("daemon.pid"))
            .env("AH_DAEMON_CONTROL_SOCK", root.join("d.sock"))
            .env("AH_DAEMON_DB_PATH", root.join("client.sqlite"))
            .env("AH_REST_PORT", "0")
            .env("AH_PREWARM_ENABLED", "false")
            .env_remove("AH_REMOTE_SERVER")
            .env_remove("AH_REST_BASE_URL")
            .stdin(std::process::Stdio::null())
            .reliable_output()
            .expect("run ah")
    };

    let invocations: Vec<Vec<&str>> = vec![
        vec!["server", "autostart", "status", "--json"],
        vec!["server", "autostart", "enable", "--json"],
        vec!["server", "autostart", "disable", "--json"],
        vec!["server", "remote-tasks", "status", "--json"],
        // `remote-tasks disable` first: enabling with no platform session must
        // still not escalate, and running disable last leaves the isolated
        // profile in the state the rest of the suite expects.
        vec!["server", "remote-tasks", "enable", "--json"],
        vec!["server", "remote-tasks", "disable", "--json"],
    ];
    for args in &invocations {
        let output = run(args);
        log.record(format!(
            "$ ah {}\nstatus={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            args.join(" "),
            output.status.code(),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ));
        assert!(
            output.status.success(),
            "ah {} must succeed on a supported platform; {}",
            args.join(" "),
            log.hint()
        );
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        for forbidden in ["sudo ", "administrator privileges", "Run as administrator"] {
            assert!(
                !combined.contains(forbidden),
                "ah {} must not even suggest elevation ({forbidden:?}); {}",
                args.join(" "),
                log.hint()
            );
        }
    }

    assert!(
        !tripwire.exists(),
        "a resident-mode toggle ran an elevation helper: {:?}; {}",
        fs::read_to_string(&tripwire).unwrap_or_default(),
        log.hint()
    );

    // The registration really was written and removed under the isolated
    // profile, so the tripwire assertion covers a path that did the work.
    let registration_dir = if cfg!(target_os = "macos") {
        home.join("Library").join("LaunchAgents")
    } else {
        // Under `_AH_TEST_HOME` the unit follows the test home; the
        // `XDG_CONFIG_HOME` exported above is the kind of inherited value the
        // engine must ignore there.
        home.join(".config").join("systemd").join("user")
    };
    log.record(format!(
        "registration dir after enable+disable: {:?}",
        fs::read_dir(&registration_dir)
            .map(|entries| entries.filter_map(Result::ok).map(|e| e.path()).collect::<Vec<_>>())
            .unwrap_or_default()
    ));
    assert!(
        registration_dir.exists(),
        "the enable must have created the per-user registration directory at {}, or the \
         subprocess leg never exercised the backend; {}",
        registration_dir.display(),
        log.hint()
    );
}

// =============================================================================
// test_package_postinstall_activates_no_resident_mode
// =============================================================================

/// The set of files that can run at install or uninstall time.
///
/// Enumerated rather than globbed so that adding a new package format is a
/// deliberate edit here: a format nobody listed would otherwise be silently
/// unguarded.
///
/// **Scope, stated rather than implied: distributable packages only.** VM base
/// images are a different row of Packaging.md's table ("Image-only; see
/// Cloud-VM-Base-Images.md") and are not listed here —
/// `packaging/sc27-base-images/ubuntu/Dockerfile` does
/// `systemctl enable ah-server-enrollment-agent.service`, deliberately, because
/// an SC27 executor image exists in order to come up enrolled. What this guard
/// forbids is a package deciding that for a human who ran `apt install`.
const INSTALL_TIME_SCRIPTS: &[&str] = &[
    "packaging/nfpm/scripts/postinstall.sh",
    "packaging/nfpm/scripts/preremove.sh",
    "packaging/linux/postinstall.sh",
    "packaging/homebrew/agent-harbor.rb",
    "packaging/homebrew/agent-harbor.rb.cask",
    "electron-app/build-resources/installer.nsh",
    "electron-app/build-resources/msiWinFsp.cjs",
];

/// The nfpm manifests, which are what decide whether a script runs at all.
const NFPM_MANIFESTS: &[&str] = &[
    "packaging/nfpm/agent-harbor.yaml",
    "packaging/nfpm/agent-harbor-cli.yaml",
    "packaging/nfpm/agent-harbor-fs.yaml",
    "packaging/nfpm/agent-harbor-ai-tools.yaml",
];

/// Installing every package format leaves no per-user login registration, no
/// login item, and no enrollment row; uninstall removes the uninstalling user's
/// registration.
///
/// The postinstall half is **executed**, not grepped: the real
/// `packaging/nfpm/scripts/postinstall.sh` runs against an isolated profile with
/// `systemctl`, `launchctl` and `reg` shimmed, and the assertion is that the
/// profile is untouched afterwards. Grep alone would pass for a script that
/// activated a mode through a variable.
///
/// Both scripts' `if systemd is running` branches are entered rather than
/// skipped: the runtime marker directory and the unit file the scripts probe for
/// are staged, and each branch's own harmless call (`daemon-reload` on install,
/// `stop`/`disable` of the system unit on removal) is asserted as a tripwire. An
/// earlier version aimed the marker at a directory that did not exist, so the
/// whole branch was dead in the executed half and everything inside it was
/// covered by the static grep alone — which this docstring did not say.
///
/// The uninstall half is executed too, against a profile that really does hold a
/// registration written by the production engine — so a `preremove` that removed
/// the wrong path fails here.
#[test]
fn test_package_postinstall_activates_no_resident_mode() {
    let mut log = TestLog::create("test_package_postinstall_activates_no_resident_mode");
    let temp = tempfile::tempdir().expect("tempdir");
    let root = temp.path().canonicalize().expect("canonicalize");

    // ---- Executed: the nfpm postinstall activates nothing ---------------
    let home = root.join("user-home");
    let state = root.join("user-state");
    let config = root.join("user-config");
    let bin_shims = root.join("bin");
    let supervisor_log = root.join("supervisor.log");
    for dir in [&home, &state, &config, &bin_shims] {
        fs::create_dir_all(dir).expect("create dir");
    }
    for shim in ["systemctl", "launchctl", "reg", "ldconfig", "loginctl"] {
        let path = bin_shims.join(shim);
        let script = format!(
            "#!/bin/sh\nprintf '{shim} %s\\n' \"$*\" >> \"{}\"\nexit 0\n",
            supervisor_log.display()
        );
        #[cfg(unix)]
        ah_test_process_tree::write_executable(&path, script).expect("write shim");
        #[cfg(not(unix))]
        fs::write(&path, script).expect("write shim");
    }
    // `rm` must be real, not record-only: preremove.sh removes the
    // uninstalling user's login registrations with `rm -f ... 2>/dev/null
    // || true`, and the restricted PATH below carries no FHS coreutils on
    // Nix hosts. Without a real rm every removal silently no-ops and the
    // uninstall assertions fail only on non-FHS machines.
    #[cfg(unix)]
    {
        let real_rm = String::from_utf8(
            Command::new("sh")
                .args(["-c", "command -v rm"])
                .reliable_output()
                .expect("locate rm")
                .stdout,
        )
        .expect("rm path is UTF-8");
        let real_rm = real_rm.trim();
        assert!(
            !real_rm.is_empty(),
            "ambient PATH must provide rm to link into the fixture"
        );
        std::os::unix::fs::symlink(real_rm, bin_shims.join("rm")).expect("link real rm into shims");
    }

    // The systemd branch has to actually run. `postinstall.sh` takes it only
    // when the runtime marker directory exists AND the unit file is on disk, so
    // both are staged here rather than pointed at paths that are not there.
    // Aiming the marker at a nonexistent directory — which this test used to do
    // — skipped the entire branch, leaving everything inside it covered by the
    // static grep alone while the docstring claimed the script had been run.
    let systemd_runtime = root.join("systemd-runtime");
    let systemd_unit = root.join("ah-fs-snapshots-daemon.service");
    fs::create_dir_all(&systemd_runtime).expect("stage the systemd runtime marker");
    fs::write(
        &systemd_unit,
        b"[Unit]\nDescription=Agent Harbor snapshots daemon\n",
    )
    .expect("stage the systemd unit file");

    let postinstall = repo_root().join("packaging/nfpm/scripts/postinstall.sh");
    let output = Command::new("sh")
        .arg(&postinstall)
        .env("PATH", format!("{}:/usr/bin:/bin", bin_shims.display()))
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", &config)
        .env("XDG_STATE_HOME", &state)
        // The script probes this marker to decide whether systemd is running.
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", &systemd_runtime)
        .env("AH_NFPM_SYSTEMD_SERVICE_FILE", &systemd_unit)
        .env_remove("SUDO_USER")
        .reliable_output()
        .expect("run postinstall.sh");
    log.record(format!(
        "postinstall status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));

    let supervisor_calls = fs::read_to_string(&supervisor_log).unwrap_or_default();
    log.record(format!("supervisor calls:\n{supervisor_calls}"));
    // The tripwire for the branch above. `systemctl daemon-reload` is the one
    // thing postinstall is allowed to do when systemd is running, so seeing it
    // is how this test knows the `if systemd is running` body executed at all —
    // and therefore that the forbidden-call assertions below cover what is
    // inside it, rather than passing because nothing ran.
    assert!(
        supervisor_calls.contains("systemctl daemon-reload"),
        "the executed guard must really enter postinstall's systemd branch, or every \
         assertion about what that branch does is vacuous; calls:\n{supervisor_calls}\n{}",
        log.hint()
    );
    for forbidden in [
        "--user",
        "--global",
        "bootstrap gui/",
        "load -w",
        r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
        "enable-linger",
    ] {
        assert!(
            !supervisor_calls.contains(forbidden),
            "postinstall must not activate a per-user resident mode ({forbidden:?}); calls:\n\
             {supervisor_calls}\n{}",
            log.hint()
        );
    }
    for forbidden in [
        "enable ah-enrollment-daemon",
        "enable ah-server-enrollment-agent",
    ] {
        assert!(
            !supervisor_calls.contains(forbidden),
            "the enrollment daemon ships dormant: postinstall must not enable it ({forbidden:?}); \
             calls:\n{supervisor_calls}\n{}",
            log.hint()
        );
    }

    for registration_dir in [
        home.join("Library").join("LaunchAgents"),
        config.join("systemd").join("user"),
        home.join(".config").join("systemd").join("user"),
        home.join(".config").join("autostart"),
    ] {
        let entries: Vec<PathBuf> = fs::read_dir(&registration_dir)
            .map(|dir| dir.filter_map(Result::ok).map(|entry| entry.path()).collect())
            .unwrap_or_default();
        assert!(
            entries.is_empty(),
            "postinstall left a login registration at {}: {entries:?}; {}",
            registration_dir.display(),
            log.hint()
        );
    }
    let registry = state.join("agent-harbor").join("enrollment-daemon").join("enrollments.toml");
    assert!(
        !registry.exists(),
        "postinstall must not enroll the machine, but wrote {}; {}",
        registry.display(),
        log.hint()
    );

    // ---- Executed: uninstall removes the uninstalling user's registration
    let uninstall_home = root.join("uninstalling-user");
    let uninstall_config = uninstall_home.join(".config");
    fs::create_dir_all(&uninstall_config).expect("create uninstall config");
    let program = root.join("opt").join("ah");
    fs::create_dir_all(program.parent().expect("parent")).expect("create opt");
    fs::write(&program, b"#!/bin/sh\nexit 0\n").expect("write program");

    let mut staged: Vec<PathBuf> = Vec::new();
    // The Linux Background Process unit is staged as the product registers it:
    // bound to the graphical session, so its enable link is in
    // graphical-session.target.wants, not default.target.wants (rule 4).
    for (platform, app, graphical_session) in [
        (AutostartPlatform::Linux, DAEMON_APP, false),
        (AutostartPlatform::Linux, BACKGROUND_APP, true),
        (AutostartPlatform::Macos, DAEMON_APP, false),
        (AutostartPlatform::Macos, BACKGROUND_APP, false),
    ] {
        let paths = AutostartPaths::for_test(uninstall_home.clone(), None);
        let runner = RecordingSupervisor::default();
        let engine = AutostartEngine::new(platform, paths, app, &runner).with_uid(501);
        let spec = AutostartSpec::new(app, &program);
        let spec = if graphical_session {
            spec.with_graphical_session()
        } else {
            spec
        };
        let outcome = engine.enable(&spec).expect("stage a real registration");
        staged.push(PathBuf::from(
            outcome.status.registration.expect("a registration path"),
        ));
    }
    log.record(format!("staged registrations: {staged:?}"));
    let staged_graphical_link = uninstall_home
        .join(".config/systemd/user/graphical-session.target.wants")
        .join(BACKGROUND_APP.systemd_unit_name)
        .symlink_metadata()
        .is_ok();
    assert!(
        staged.iter().all(|path| path.exists()),
        "the fixture must really have written registrations, or the removal assertion is \
         vacuous: {staged:?}; {}",
        log.hint()
    );

    let preremove = repo_root().join("packaging/nfpm/scripts/preremove.sh");
    let output = Command::new("sh")
        .arg(&preremove)
        .arg("remove")
        .env("PATH", format!("{}:/usr/bin:/bin", bin_shims.display()))
        .env("AH_UNINSTALL_HOME", &uninstall_home)
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", &systemd_runtime)
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("SUDO_USER")
        .reliable_output()
        .expect("run preremove.sh");
    log.record(format!(
        "preremove status={:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
        output.status.code(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    ));
    assert!(
        output.status.success(),
        "preremove must succeed; {}",
        log.hint()
    );

    // The uninstall half's own systemd branch, executed for the same reason: it
    // is gated on the runtime marker, which is staged above. `stop` and
    // `disable` of the *system* unit the package installed are what it is for,
    // and seeing them is the tripwire that the branch ran; a `--user` verb or an
    // enrollment-daemon enable appearing anywhere in it would be this script
    // activating a mode on the way out.
    let uninstall_calls = fs::read_to_string(&supervisor_log).unwrap_or_default();
    let uninstall_calls = uninstall_calls
        .strip_prefix(supervisor_calls.as_str())
        .unwrap_or(&uninstall_calls)
        .to_owned();
    log.record(format!("preremove supervisor calls:\n{uninstall_calls}"));
    for expected in [
        "systemctl stop ah-fs-snapshots-daemon",
        "systemctl disable ah-fs-snapshots-daemon",
    ] {
        assert!(
            uninstall_calls.contains(expected),
            "the executed guard must really enter preremove's systemd branch ({expected:?}); \
             calls:\n{uninstall_calls}\n{}",
            log.hint()
        );
    }
    for forbidden in [
        "--user",
        "--global",
        "bootstrap gui/",
        "load -w",
        "enable-linger",
        "enable ah-enrollment-daemon",
        "enable ah-server-enrollment-agent",
    ] {
        assert!(
            !uninstall_calls.contains(forbidden),
            "uninstall must not activate anything ({forbidden:?}); calls:\n\
             {uninstall_calls}\n{}",
            log.hint()
        );
    }

    for path in &staged {
        assert!(
            !path.exists(),
            "uninstall must remove the uninstalling user's login registration, but {} \
             survived; {}",
            path.display(),
            log.hint()
        );
    }
    // The enable symlinks go too, or systemd is left with a dangling wants
    // entry that logs an error on every login. The Background Process unit's
    // is under graphical-session.target.wants; the fixture must really have
    // put one there, or this half is vacuous for it.
    let unit_dir = uninstall_home.join(".config").join("systemd").join("user");
    let graphical_link = unit_dir
        .join("graphical-session.target.wants")
        .join(BACKGROUND_APP.systemd_unit_name);
    assert!(
        staged_graphical_link,
        "the fixture must have enabled the Background Process unit through \
         graphical-session.target.wants; {}",
        log.hint()
    );
    let leftovers: Vec<PathBuf> = ["default.target.wants", "graphical-session.target.wants"]
        .iter()
        .flat_map(|wants| {
            fs::read_dir(unit_dir.join(wants))
                .map(|dir| dir.filter_map(Result::ok).map(|entry| entry.path()).collect())
                .unwrap_or_else(|_| Vec::new())
        })
        .collect();
    assert!(
        graphical_link.symlink_metadata().is_err(),
        "uninstall left {}; {}",
        graphical_link.display(),
        log.hint()
    );
    assert!(
        leftovers.is_empty(),
        "uninstall left dangling enable symlinks: {leftovers:?}; {}",
        log.hint()
    );

    // An *upgrade* must not remove the registration — the user did not ask to
    // stop starting at startup because a package was refreshed.
    let paths = AutostartPaths::for_test(uninstall_home.clone(), None);
    let runner = RecordingSupervisor::default();
    let engine = AutostartEngine::new(AutostartPlatform::Linux, paths, DAEMON_APP, &runner);
    let spec = AutostartSpec::new(DAEMON_APP, &program);
    let outcome = engine.enable(&spec).expect("re-stage for the upgrade case");
    let registration = PathBuf::from(outcome.status.registration.expect("registration"));
    let upgrade = Command::new("sh")
        .arg(&preremove)
        .arg("upgrade")
        .env("PATH", format!("{}:/usr/bin:/bin", bin_shims.display()))
        .env("AH_UNINSTALL_HOME", &uninstall_home)
        .env("AH_NFPM_SYSTEMD_RUNTIME_DIR", &systemd_runtime)
        .env_remove("SUDO_USER")
        .reliable_output()
        .expect("run preremove.sh upgrade");
    assert!(
        upgrade.status.success(),
        "preremove upgrade must succeed; {}",
        log.hint()
    );
    assert!(
        registration.exists(),
        "a package upgrade must leave the login registration alone, but {} was removed; {}",
        registration.display(),
        log.hint()
    );

    // ---- Audited: every other format ------------------------------------
    // Activation verbs that would make a package decide a resident mode for the
    // user. Searched over the install-time scripts as a whole; comments in those
    // files deliberately avoid these spellings so the search stays honest.
    let activation_markers = [
        "systemctl --user enable",
        "systemctl --user --global enable",
        "launchctl bootstrap gui/",
        "launchctl load -w",
        "LaunchAgents",
        r"CurrentVersion\Run",
        "CurrentVersion\\\\Run",
        ".config/autostart",
        // Every enrollment form (signing in, the unattended operator form),
        // and the retired command that made operator enrollments.
        "ah login",
        "ah enroll install",
        // Both spellings: `ah server autostart` is the documented surface and
        // `ah daemon autostart` the legacy alias, and a package activating a
        // mode behind the user's back is equally forbidden through either.
        "ah server autostart enable",
        "ah daemon autostart enable",
        "ah-background install",
        "ah server install",
    ];
    for relative in INSTALL_TIME_SCRIPTS {
        let content = read_repo(relative);
        for marker in activation_markers {
            let offending: Vec<&str> = content
                .lines()
                .filter(|line| line.contains(marker))
                .filter(|line| !is_removal_or_prose(line, relative))
                .collect();
            assert!(
                offending.is_empty(),
                "{relative} must not activate a resident mode ({marker:?}): {offending:?}; {}",
                log.hint()
            );
        }
    }

    // The cask's `zap` is the macOS half of "uninstall removes the
    // registration", and nothing else covers it.
    let cask = read_repo("packaging/homebrew/agent-harbor.rb.cask");
    for label in [
        "com.agent-harbor.daemon",
        "com.agent-harbor.background",
        "com.agent-harbor.tier1",
        "com.agent-harbor.server",
    ] {
        assert!(
            cask.contains(&format!("~/Library/LaunchAgents/{label}.plist")),
            "the cask's zap must remove the {label} LaunchAgent; {}",
            log.hint()
        );
    }
    let formula = read_repo("packaging/homebrew/agent-harbor.rb");
    assert!(
        !formula.contains("service do") && !formula.contains("plist_options"),
        "the Homebrew formula must not declare a service; {}",
        log.hint()
    );

    // No nfpm package ships an enrollment-daemon unit at all, so there is
    // nothing for a postinstall to enable.
    for relative in NFPM_MANIFESTS {
        let manifest = read_repo(relative);
        for forbidden in ["ah-enrollment-daemon", "ah-server-enrollment-agent"] {
            assert!(
                !manifest.contains(forbidden),
                "{relative} must not ship {forbidden}: its activation is a policy choice; {}",
                log.hint()
            );
        }
        assert!(
            !manifest.contains("systemd/user"),
            "{relative} must not ship a per-user unit; {}",
            log.hint()
        );
    }

    // The NixOS module ships the enrollment daemon dormant: `wantedBy` must stay
    // conditional on the operator's own `enable`.
    let module = read_repo("nix/nixos-modules/ah-enrollment-daemon.nix");
    assert!(
        module.contains("wantedBy = lib.optional cfg.enable"),
        "the enrollment-daemon module must stay dormant unless explicitly enabled; {}",
        log.hint()
    );

    // Electron's Linux and Windows installers must not grow an install hook.
    let electron = read_repo("electron-app/electron-builder.yml");
    for forbidden in ["afterInstall:", "afterRemove:", "customInstall"] {
        assert!(
            !electron.contains(forbidden),
            "electron-builder must not gain an install hook ({forbidden:?}) without this guard \
             being revisited; {}",
            log.hint()
        );
    }
}

/// Whether a matching line is a removal, a comment, or printed prose rather than
/// an activation.
///
/// Uninstall paths *must* name the registration paths — that is the requirement
/// — and the scripts explain themselves in comments and `echo`/`ohai` lines. The
/// filter is deliberately narrow: it keeps any line that would execute an
/// activation.
fn is_removal_or_prose(line: &str, relative: &str) -> bool {
    let trimmed = line.trim_start();
    if trimmed.starts_with('#') || trimmed.starts_with("//") {
        return true;
    }
    if trimmed.starts_with("echo ") || trimmed.starts_with("ohai ") || trimmed.starts_with("printf")
    {
        return true;
    }
    // `rm -f`, the cask's `zap trash:` list, and the `launchctl:` bootout list
    // are removals.
    if trimmed.starts_with("rm ") || trimmed.starts_with("\"~/Library/LaunchAgents/") {
        return true;
    }
    // preremove.sh's loop bodies reference the paths it deletes.
    if relative.ends_with("preremove.sh") {
        return true;
    }
    false
}
