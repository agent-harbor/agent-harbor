// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! STL-M4 (operator, 2026-11-18, Q5): the one "Start at startup" toggle covers
//! the daemon and the Background Process. Off removes both login
//! registrations; on writes both.
//!
//! Mocks: one. `Supervisor` stands in for the platform supervisors
//! (`systemctl`, `launchctl`, `reg`, `loginctl`) behind the engine's
//! `CommandRunner` seam, because a test must not touch the developer's real
//! login items and cannot run launchd on Linux or the registry on macOS. It
//! keeps the Windows Run key in a map (so the Windows backend's "is it
//! registered" answer follows what was written) and answers everything else
//! with success. Everything else is real: the engine, the renderers, and the
//! files they write under a temporary home, so Linux and macOS registrations
//! are asserted as files and the three backends all run on every host. It
//! also logs every command it is asked to run (`CommandSpec::rendered`), so a
//! test can assert what the toggle did and did not ask the supervisor to do.

use std::{collections::BTreeMap, fs, path::PathBuf, sync::Mutex};

use ah_core::resident::{
    AutostartEngine, AutostartPaths, AutostartPlatform, AutostartSpec, BACKGROUND_APP,
    CommandOutput, CommandRunner, CommandSpec, DAEMON_APP,
    autostart::{LEGACY_TIER1_APP, LinuxStartTarget},
    start_at_startup::{LoginTargets, background_spec, set_start_at_startup},
};

#[derive(Default)]
struct Supervisor {
    run_key: Mutex<BTreeMap<String, String>>,
    /// Every command run through the seam, in order, as `program arg arg`.
    calls: Mutex<Vec<String>>,
}

impl Supervisor {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

fn out(code: i32, stdout: String) -> anyhow::Result<CommandOutput> {
    Ok(CommandOutput {
        code: Some(code),
        stdout,
        stderr: String::new(),
    })
}

impl CommandRunner for Supervisor {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.calls.lock().unwrap().push(command.rendered());
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        match (command.program.as_str(), args.as_slice()) {
            ("systemctl", ["--user", "is-active", "graphical-session.target"]) => {
                out(0, "active\n".to_owned())
            }
            ("reg", ["add", _, "/v", name, "/t", _, "/d", data, "/f"]) => {
                self.run_key.lock().unwrap().insert((*name).to_owned(), (*data).to_owned());
                out(0, String::new())
            }
            ("reg", ["delete", _, "/v", name, "/f"]) => {
                self.run_key.lock().unwrap().remove(*name);
                out(0, String::new())
            }
            ("reg", ["query", key, "/v", name]) => match self.run_key.lock().unwrap().get(*name) {
                Some(data) => out(0, format!("{key}\n    {name}    REG_SZ    {data}\n")),
                None => out(1, String::new()),
            },
            ("launchctl", ["print-disabled", _]) => out(0, "disabled services = {\n}\n".to_owned()),
            _ => out(0, String::new()),
        }
    }
}

/// Whether the platform holds a registration for `app`.
fn registered(
    platform: AutostartPlatform,
    paths: &AutostartPaths,
    runner: &Supervisor,
    app: &ah_core::resident::AutostartApp,
) -> bool {
    match platform {
        AutostartPlatform::Linux => paths.linux_unit_path(app).exists(),
        AutostartPlatform::Macos => paths.macos_plist_path(app).exists(),
        AutostartPlatform::Windows => runner.run_key.lock().unwrap().contains_key(app.display_name),
        AutostartPlatform::Unsupported => unreachable!(),
    }
}

const BACKENDS: [AutostartPlatform; 3] = [
    AutostartPlatform::Linux,
    AutostartPlatform::Macos,
    AutostartPlatform::Windows,
];

fn program(root: &std::path::Path, name: &str) -> PathBuf {
    let path = root.join("bin").join(name);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, b"#!/bin/sh\nexit 0\n").unwrap();
    path
}

#[test]
fn test_start_at_startup_off_removes_both_login_registrations() {
    for platform in BACKENDS {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let paths = AutostartPaths::for_test(root.join("home"), Some(root.join("config")));
        let runner = Supervisor::default();
        let engine =
            |app| AutostartEngine::new(platform, paths.clone(), app, &runner).with_uid(501);
        let (daemon, background, legacy) = (
            engine(DAEMON_APP),
            engine(BACKGROUND_APP),
            engine(LEGACY_TIER1_APP),
        );
        let ah = program(root, "ah");
        let tier1 = program(root, "ah-background");
        let daemon_spec = AutostartSpec::new(DAEMON_APP, &ah).with_args(["server", "start"]);
        let targets = LoginTargets {
            daemon: &daemon,
            daemon_spec: &daemon_spec,
            background: &background,
            legacy: &legacy,
            background_program: Some(&tier1),
        };
        let is = |app| registered(platform, &paths, &runner, app);

        // An upgraded login also still has the old Tier-1 name.
        legacy
            .enable(&AutostartSpec::new(LEGACY_TIER1_APP, &tier1))
            .expect("stage the legacy registration");
        assert!(is(&LEGACY_TIER1_APP), "{platform:?}: legacy staged");

        // On writes both.
        set_start_at_startup(true, &targets).expect("on");
        assert!(
            is(&DAEMON_APP),
            "{platform:?}: on writes the daemon's registration"
        );
        assert!(
            is(&BACKGROUND_APP),
            "{platform:?}: on writes the Background Process's"
        );

        // Off removes both, and the legacy name with them.
        set_start_at_startup(false, &targets).expect("off");
        assert!(
            !is(&DAEMON_APP),
            "{platform:?}: off removes the daemon's registration"
        );
        assert!(
            !is(&BACKGROUND_APP),
            "{platform:?}: off removes the Background Process's"
        );
        assert!(
            !is(&LEGACY_TIER1_APP),
            "{platform:?}: off removes the legacy name too"
        );

        // Off again is not an error: removing nothing succeeds.
        set_start_at_startup(false, &targets).expect("off twice");
    }
}

/// specs/Auto-Daemonization.md § Toggling afterwards: turning the toggle off
/// "removes the login registrations ... It does not stop a running daemon,
/// which idles out as any on-demand daemon does, or a running tray." On Linux
/// that means the unit files and `.wants` links go and `systemd --user`
/// reloads, but no `systemctl --user stop` reaches a unit: systemd keeps an
/// active unit loaded after its file is removed, so the running process
/// carries on until it exits by itself.
///
/// Regression test for the issue recorded 2026-12-08, "`ah server autostart
/// disable` stops the running daemon's unit on Linux" (its record was deleted
/// with the fix).
#[test]
fn test_start_at_startup_off_on_linux_stops_no_running_unit() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let paths = AutostartPaths::for_test(root.join("home"), Some(root.join("config")));
    let runner = Supervisor::default();
    let platform = AutostartPlatform::Linux;
    let engine = |app| AutostartEngine::new(platform, paths.clone(), app, &runner).with_uid(501);
    let (daemon, background, legacy) = (
        engine(DAEMON_APP),
        engine(BACKGROUND_APP),
        engine(LEGACY_TIER1_APP),
    );
    let ah = program(root, "ah");
    let tier1 = program(root, "ah-background");
    let daemon_spec = AutostartSpec::new(DAEMON_APP, &ah).with_args(["server", "start"]);
    let targets = LoginTargets {
        daemon: &daemon,
        daemon_spec: &daemon_spec,
        background: &background,
        legacy: &legacy,
        background_program: Some(&tier1),
    };
    let apps = [DAEMON_APP, BACKGROUND_APP, LEGACY_TIER1_APP];

    // An upgraded login also still has the old Tier-1 name.
    legacy
        .enable(&AutostartSpec::new(LEGACY_TIER1_APP, &tier1))
        .expect("stage the legacy registration");
    set_start_at_startup(true, &targets).expect("on");
    for app in [&DAEMON_APP, &BACKGROUND_APP] {
        assert!(
            paths.linux_unit_path(app).exists(),
            "on writes {}",
            app.systemd_unit_name
        );
        assert!(
            [
                LinuxStartTarget::Default,
                LinuxStartTarget::GraphicalSession
            ]
            .iter()
            .any(|target| paths
                .linux_wants_symlink_path_for(app, *target)
                .symlink_metadata()
                .is_ok()),
            "on links {} into a target",
            app.systemd_unit_name
        );
    }

    let before_off = runner.calls().len();
    set_start_at_startup(false, &targets).expect("off");
    let off_calls = runner.calls()[before_off..].to_vec();

    let stops: Vec<&String> = off_calls
        .iter()
        .filter(|call| call.starts_with("systemctl --user stop"))
        .collect();
    assert!(
        stops.is_empty(),
        "off stops nothing that is running; it ran {stops:?}; calls:\n{}",
        off_calls.join("\n")
    );
    assert!(
        off_calls.iter().any(|call| call == "systemctl --user daemon-reload"),
        "off reloads systemd --user after removing the units; calls:\n{}",
        off_calls.join("\n")
    );
    for app in &apps {
        assert!(
            !paths.linux_unit_path(app).exists(),
            "off removes {}",
            app.systemd_unit_name
        );
        for target in [
            LinuxStartTarget::Default,
            LinuxStartTarget::GraphicalSession,
        ] {
            let link = paths.linux_wants_symlink_path_for(app, target);
            assert!(
                link.symlink_metadata().is_err(),
                "off removes {}",
                link.display()
            );
        }
    }
}

#[test]
fn start_at_startup_on_without_a_background_process_registers_the_daemon_only() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let paths = AutostartPaths::for_test(root.join("home"), Some(root.join("config")));
    let runner = Supervisor::default();
    let platform = AutostartPlatform::Linux;
    let engine = |app| AutostartEngine::new(platform, paths.clone(), app, &runner).with_uid(501);
    let (daemon, background, legacy) = (
        engine(DAEMON_APP),
        engine(BACKGROUND_APP),
        engine(LEGACY_TIER1_APP),
    );
    let daemon_spec = AutostartSpec::new(DAEMON_APP, program(root, "ah"));
    let outcome = set_start_at_startup(
        true,
        &LoginTargets {
            daemon: &daemon,
            daemon_spec: &daemon_spec,
            background: &background,
            legacy: &legacy,
            background_program: None,
        },
    )
    .expect("on");
    assert!(registered(platform, &paths, &runner, &DAEMON_APP));
    assert!(!registered(platform, &paths, &runner, &BACKGROUND_APP));
    assert!(outcome.background.note.expect("explained").contains("only the daemon"));
}

/// The GUI registers a packaged AppImage's own image; the toggle going on must
/// not rewrite it from another binary (BPP-M2i, appimage_login_registration).
#[test]
fn start_at_startup_on_keeps_an_existing_registration_for_another_program() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let paths = AutostartPaths::for_test(root.join("home"), Some(root.join("config")));
    let runner = Supervisor::default();
    let platform = AutostartPlatform::Linux;
    let engine = |app| AutostartEngine::new(platform, paths.clone(), app, &runner).with_uid(501);
    let (daemon, background, legacy) = (
        engine(DAEMON_APP),
        engine(BACKGROUND_APP),
        engine(LEGACY_TIER1_APP),
    );
    let image = program(root, "Agent Harbor.AppImage");
    background
        .enable(
            &AutostartSpec::new(BACKGROUND_APP, &image)
                .with_args(["--background-process"])
                .with_graphical_session(),
        )
        .expect("stage the AppImage registration");
    let unit_before = fs::read_to_string(paths.linux_unit_path(&BACKGROUND_APP)).unwrap();

    let daemon_spec = AutostartSpec::new(DAEMON_APP, program(root, "ah"));
    let tier1 = program(root, "ah-background");
    let outcome = set_start_at_startup(
        true,
        &LoginTargets {
            daemon: &daemon,
            daemon_spec: &daemon_spec,
            background: &background,
            legacy: &legacy,
            background_program: Some(&tier1),
        },
    )
    .expect("on");
    assert_eq!(
        fs::read_to_string(paths.linux_unit_path(&BACKGROUND_APP)).unwrap(),
        unit_before
    );
    assert!(outcome.background.note.expect("explained").contains("left as it is"));
    let _ = background_spec(&tier1);
}
