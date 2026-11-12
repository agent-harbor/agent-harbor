// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah-background install --appimage <path>`: what a packaged AppImage
//! registers to start the Background Process at login
//! (specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
//! AppImage", Option 1, rules 1 and 4).
//!
//! The command line goes through the real parser, the registration through
//! the real `systemd --user` engine, and the unit is a real file in a
//! temporary configuration directory that the test reads back. The image is a
//! real file, so `ConditionPathExists=` names something that exists.
//!
//! The one substitute is the command runner: it records `systemctl --user
//! daemon-reload` and `systemctl --user start` and answers them as a host
//! without a reachable user bus would. The real `systemctl` talks to the
//! developer's own user manager, and `start agent-harbor-background.service`
//! there would start the developer's real login item (blast-radius
//! containment). The engine's on-disk result, which is what systemd reads at
//! the next login, is the same either way.

#![cfg(unix)]

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use ah_background::{
    AutostartAction, AutostartPaths, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec,
    Tier1Config, Tier1Mode, appimage_background_spec, install_linux,
};

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-background");
        fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{}-{}.log", name, std::process::id()));
        let file = fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
        self.file.flush().expect("flush test log");
    }

    fn hint(&self) -> String {
        let size = fs::metadata(&self.path).map(|meta| meta.len()).unwrap_or(0);
        format!("log={} size={}B", self.path.display(), size)
    }
}

/// See the module comment for why `systemctl` is recorded and not run.
#[derive(Default)]
struct NoUserBus {
    commands: Mutex<Vec<String>>,
}

impl CommandRunner for NoUserBus {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands").push(command.rendered());
        Ok(CommandOutput {
            code: Some(1),
            stdout: String::new(),
            stderr: "Failed to connect to bus".to_owned(),
        })
    }
}

fn image(root: &Path, name: &str) -> PathBuf {
    let image = root.join("Applications").join(name);
    fs::create_dir_all(image.parent().expect("image parent")).expect("create image directory");
    fs::write(&image, b"\x7fELF AppImage stand-in").expect("write image");
    image
}

/// Parse `install …` the way the GUI's `execFile` call reaches the binary.
fn parse(args: &[&str]) -> anyhow::Result<Tier1Mode> {
    let mut argv = vec!["ah-background", "install"];
    argv.extend_from_slice(args);
    Ok(Tier1Config::from_args_and_env(argv)?.mode)
}

#[test]
fn install_appimage_is_parsed_and_conflicts_with_binary() {
    let mut log = TestLog::new("install_appimage_is_parsed_and_conflicts_with_binary");
    let path = "/home/user/Applications/Agent Harbor-0.6.17.AppImage";
    for args in [
        vec!["--appimage", path],
        vec![&format!("--appimage={path}")],
    ] {
        let args: Vec<&str> = args.iter().map(|arg| arg.as_ref()).collect();
        let mode = parse(&args).expect("parse install --appimage");
        log.record(format!("{args:?} -> {mode:?}"));
        assert_eq!(
            mode,
            Tier1Mode::Install {
                binary_path: None,
                appimage: Some(PathBuf::from(path)),
            },
            "{}",
            log.hint()
        );
    }
    for (args, expected) in [
        (
            vec!["--appimage", path, "--binary", "/opt/ah-background"],
            "not both",
        ),
        (
            vec!["--appimage", path, "--appimage", path],
            "only be provided once",
        ),
        (vec!["--appimage"], "requires a value"),
        (
            vec!["--appimage", "relative/Agent Harbor.AppImage"],
            "absolute path",
        ),
    ] {
        let error = format!("{:#}", parse(&args).expect_err("rejected"));
        log.record(format!("{args:?} -> {error}"));
        assert!(
            error.contains(expected),
            "{args:?}: expected {expected:?} in {error:?}; {}",
            log.hint()
        );
    }
}

#[test]
fn install_appimage_registers_the_image_with_its_condition_and_is_idempotent() {
    let mut log =
        TestLog::new("install_appimage_registers_the_image_with_its_condition_and_is_idempotent");
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = AutostartPaths::for_test(
        temp.path().join("home"),
        Some(temp.path().join("xdg-config")),
    );
    let runner = NoUserBus::default();
    // `%` is a systemd specifier and a space is the AppImage's own file name.
    let first = image(temp.path(), "Agent Harbor-0.6.17 100%.AppImage");
    let unit_path = paths.linux_unit_path(&BACKGROUND_APP);

    let installed =
        install_linux(&appimage_background_spec(&first, false), &paths, &runner).expect("install");
    let unit = fs::read_to_string(&unit_path).expect("read unit");
    log.record(format!("{installed:?}\n{unit}"));
    assert_eq!(
        installed.action,
        AutostartAction::Installed,
        "{}",
        log.hint()
    );
    let escaped = first.display().to_string().replace('%', "%%");
    assert!(
        unit.contains(&format!(
            "ExecStart=\"{escaped}\" \"--background-process\"\n"
        )),
        "{}",
        log.hint()
    );
    assert!(
        unit.contains("Environment=\"APPIMAGELAUNCHER_DISABLE=1\"\n"),
        "{}",
        log.hint()
    );
    assert!(!unit.contains("APPIMAGE_EXTRACT_AND_RUN"), "{}", log.hint());
    // systemd.unit(5): a condition belongs to [Unit], and a false one skips
    // the start without a failure.
    let unit_section = unit.split("[Service]").next().expect("unit section");
    assert!(
        unit_section.contains(&format!("ConditionPathExists={escaped}\n")),
        "{}",
        log.hint()
    );
    assert_eq!(
        fs::read_link(paths.linux_wants_symlink_path(&BACKGROUND_APP)).expect("wants symlink"),
        unit_path,
        "{}",
        log.hint()
    );

    let again =
        install_linux(&appimage_background_spec(&first, false), &paths, &runner).expect("again");
    log.record(format!("{again:?}"));
    assert_eq!(again.action, AutostartAction::Unchanged, "{}", log.hint());
    assert!(!again.status.stale, "{}", log.hint());

    // A new download is a new file (fact A9): the same unit is rewritten.
    let second = image(temp.path(), "Agent Harbor-0.6.18.AppImage");
    let moved =
        install_linux(&appimage_background_spec(&second, false), &paths, &runner).expect("moved");
    let rewritten = fs::read_to_string(&unit_path).expect("read rewritten unit");
    log.record(format!("{moved:?}\n{rewritten}"));
    assert_eq!(moved.action, AutostartAction::Rewritten, "{}", log.hint());
    assert!(
        rewritten.contains(&format!("ConditionPathExists={}\n", second.display())),
        "{}",
        log.hint()
    );
    assert!(!rewritten.contains("0.6.17"), "{}", log.hint());
    let units: Vec<_> = fs::read_dir(unit_path.parent().expect("unit dir"))
        .expect("list unit dir")
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.file_name())
        .collect();
    assert_eq!(
        units.len(),
        1,
        "one unit, rewritten in place: {units:?}; {}",
        log.hint()
    );
    log.record(format!(
        "commands: {:?}",
        runner.commands.lock().expect("commands")
    ));
}

#[test]
fn install_appimage_for_an_extracting_runtime_carries_the_variable() {
    let mut log = TestLog::new("install_appimage_for_an_extracting_runtime_carries_the_variable");
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = AutostartPaths::for_test(
        temp.path().join("home"),
        Some(temp.path().join("xdg-config")),
    );
    let path = image(temp.path(), "Agent Harbor-0.6.17.AppImage");
    let runner = NoUserBus::default();

    install_linux(&appimage_background_spec(&path, true), &paths, &runner).expect("install");
    let unit = fs::read_to_string(paths.linux_unit_path(&BACKGROUND_APP)).expect("read unit");
    log.record(&unit);
    assert!(
        unit.contains("Environment=\"APPIMAGELAUNCHER_DISABLE=1\"\n"),
        "{}",
        log.hint()
    );
    assert!(
        unit.contains("Environment=\"APPIMAGE_EXTRACT_AND_RUN=1\"\n"),
        "{}",
        log.hint()
    );

    // Dropping the variable is a different registration, not "unchanged".
    let plain =
        install_linux(&appimage_background_spec(&path, false), &paths, &runner).expect("plain");
    assert_eq!(plain.action, AutostartAction::Rewritten, "{}", log.hint());
}
