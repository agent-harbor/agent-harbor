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
//! real executable file, so `ConditionFileIsExecutable=` names something that
//! qualifies. The extraction pruning of rule 6 runs on real directories, and
//! the processes that keep one in use are real child processes.
//!
//! The one substitute is the command runner: it records `systemctl --user
//! daemon-reload` and `systemctl --user start` and answers them as a host
//! without a reachable user bus would (`NoUserBus`), or, for the `running:`
//! report of rule 3, as a user manager whose unit is active would
//! (`ActiveUnit`, which answers `systemctl --user show` with
//! `ActiveState=active`). The real `systemctl` talks to the developer's own
//! user manager, and `start agent-harbor-background.service` there would
//! start the developer's real login item (blast-radius containment). The
//! engine's on-disk result, which is what systemd reads at the next login, is
//! the same either way.

#![cfg(unix)]

use std::{
    fs,
    io::Write,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Child, Command},
    sync::Mutex,
};

use ah_background::{
    AutostartAction, AutostartPaths, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec,
    LinuxStartTarget, Tier1Config, Tier1Mode, appimage_background_spec, appimage_extraction_dir,
    background_spec, install_linux, install_report_line, prune_appimage_extractions,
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

/// Answers `systemctl --user show` as a user manager whose unit is active,
/// and every other `systemctl` call with success (see the module comment).
#[derive(Default)]
struct ActiveUnit {
    commands: Mutex<Vec<String>>,
}

impl CommandRunner for ActiveUnit {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands").push(command.rendered());
        let stdout = if command.args.iter().any(|arg| arg == "show") {
            "LoadState=loaded\nActiveState=active\nResult=success\nExecMainStatus=0\n"
        } else {
            ""
        };
        Ok(CommandOutput {
            code: Some(0),
            stdout: stdout.to_owned(),
            stderr: String::new(),
        })
    }
}

fn image(root: &Path, name: &str) -> PathBuf {
    let image = root.join("Applications").join(name);
    fs::create_dir_all(image.parent().expect("image parent")).expect("create image directory");
    fs::write(&image, b"\x7fELF AppImage stand-in").expect("write image");
    // ConditionFileIsExecutable= (rule 4): an image the user can start.
    fs::set_permissions(&image, fs::Permissions::from_mode(0o755)).expect("chmod image");
    image
}

/// The unit's `Environment=` lines, in order.
fn environment_lines(unit: &str) -> Vec<&str> {
    unit.lines().filter(|line| line.starts_with("Environment=")).collect()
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
                extract_base: None,
            },
            "{}",
            log.hint()
        );
    }
    // Rule 6: the GUI names the extraction base explicitly, because a runtime
    // started with --appimage-extract-and-run leaves no variable behind.
    let base = "/home/user/.cache/agent-harbor/appimage-extract";
    for args in [
        vec!["--appimage", path, "--extract-base", base],
        vec!["--extract-base", base, "--appimage", path],
        vec![
            &format!("--appimage={path}"),
            &format!("--extract-base={base}"),
        ],
    ] {
        let args: Vec<&str> = args.iter().map(|arg| arg.as_ref()).collect();
        let mode = parse(&args).expect("parse install --appimage --extract-base");
        log.record(format!("{args:?} -> {mode:?}"));
        assert_eq!(
            mode,
            Tier1Mode::Install {
                binary_path: None,
                appimage: Some(PathBuf::from(path)),
                extract_base: Some(PathBuf::from(base)),
            },
            "{}",
            log.hint()
        );
    }
    for (args, expected) in [
        (vec!["--extract-base", base], "requires --appimage"),
        (
            vec!["--binary", "/opt/ah-background", "--extract-base", base],
            "requires --appimage",
        ),
        (
            vec!["--appimage", path, "--extract-base", "relative/base"],
            "absolute path",
        ),
        (
            vec!["--appimage", path, "--extract-base", "/home/u/a\nb"],
            "control character",
        ),
        (
            vec![
                "--appimage",
                path,
                "--extract-base",
                base,
                "--extract-base",
                base,
            ],
            "only be provided once",
        ),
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
        install_linux(&appimage_background_spec(&first, None), &paths, &runner).expect("install");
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
    // A13 and A15: no AppImageLauncher dialog and no licence dialog at
    // login; nothing of rule 6 for an image the runtime mounts.
    assert_eq!(
        environment_lines(&unit),
        vec![
            "Environment=\"APPIMAGELAUNCHER_DISABLE=1\"",
            "Environment=\"APPIMAGE_SILENT_INSTALL=1\"",
        ],
        "{}",
        log.hint()
    );
    // systemd.unit(5): a condition belongs to [Unit], and a false one skips
    // the start without a failure.
    let unit_section = unit.split("[Service]").next().expect("unit section");
    assert!(
        unit_section.contains(&format!("ConditionFileIsExecutable={escaped}\n")),
        "{}",
        log.hint()
    );
    assert!(!unit.contains("ConditionPathExists"), "{}", log.hint());
    assert_eq!(
        fs::read_link(paths.linux_wants_symlink_path(&BACKGROUND_APP)).expect("wants symlink"),
        unit_path,
        "{}",
        log.hint()
    );

    let again =
        install_linux(&appimage_background_spec(&first, None), &paths, &runner).expect("again");
    log.record(format!("{again:?}"));
    assert_eq!(again.action, AutostartAction::Unchanged, "{}", log.hint());
    assert!(!again.status.stale, "{}", log.hint());

    // A new download is a new file (fact A9): the same unit is rewritten.
    let second = image(temp.path(), "Agent Harbor-0.6.18.AppImage");
    let moved =
        install_linux(&appimage_background_spec(&second, None), &paths, &runner).expect("moved");
    let rewritten = fs::read_to_string(&unit_path).expect("read rewritten unit");
    log.record(format!("{moved:?}\n{rewritten}"));
    assert_eq!(moved.action, AutostartAction::Rewritten, "{}", log.hint());
    assert!(
        rewritten.contains(&format!("ConditionFileIsExecutable={}\n", second.display())),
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
fn install_appimage_for_an_extracting_runtime_carries_the_rule_6_variables() {
    let mut log =
        TestLog::new("install_appimage_for_an_extracting_runtime_carries_the_rule_6_variables");
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = AutostartPaths::for_test(
        temp.path().join("home"),
        Some(temp.path().join("xdg-config")),
    );
    let path = image(temp.path(), "Agent Harbor-0.6.17.AppImage");
    // `%` must be doubled for systemd and `$` kept as it is (systemd.exec(5)).
    let base = temp.path().join("cache $HOME 100%").join("agent-harbor/appimage-extract");
    let runner = NoUserBus::default();

    install_linux(
        &appimage_background_spec(&path, Some(&base)),
        &paths,
        &runner,
    )
    .expect("install");
    let unit = fs::read_to_string(paths.linux_unit_path(&BACKGROUND_APP)).expect("read unit");
    log.record(&unit);
    let tmpdir = format!(
        "Environment=\"TMPDIR={}\"",
        base.display().to_string().replace('%', "%%")
    );
    assert_eq!(
        environment_lines(&unit),
        vec![
            "Environment=\"APPIMAGELAUNCHER_DISABLE=1\"",
            "Environment=\"APPIMAGE_SILENT_INSTALL=1\"",
            // R1: the login start must extract too; the host has no FUSE.
            "Environment=\"APPIMAGE_EXTRACT_AND_RUN=1\"",
            // A16: no runtime removes a directory another one runs from.
            "Environment=\"NO_CLEANUP=1\"",
            // A private extraction base, restored by the dispatcher.
            tmpdir.as_str(),
            "Environment=\"AH_BACKGROUND_OUTER_TMPDIR=\"",
        ],
        "{}",
        log.hint()
    );

    // Dropping the extraction is a different registration, not "unchanged".
    let plain =
        install_linux(&appimage_background_spec(&path, None), &paths, &runner).expect("plain");
    assert_eq!(plain.action, AutostartAction::Rewritten, "{}", log.hint());
}

/// Rule 3: `install` reports on stdout whether the supervisor runs the unit
/// afterwards, which decides whether the GUI starts Tier 1 itself.
#[test]
fn install_reports_whether_the_supervisor_runs_the_unit() {
    let mut log = TestLog::new("install_reports_whether_the_supervisor_runs_the_unit");
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = AutostartPaths::for_test(
        temp.path().join("home"),
        Some(temp.path().join("xdg-config")),
    );
    let path = image(temp.path(), "Agent Harbor-0.6.17.AppImage");
    let spec = appimage_background_spec(&path, None);

    let active = ActiveUnit::default();
    let outcome = install_linux(&spec, &paths, &active).expect("install with an active unit");
    log.record(format!(
        "{outcome:?}\n{:?}",
        active.commands.lock().expect("commands")
    ));
    assert!(
        active
            .commands
            .lock()
            .expect("commands")
            .iter()
            .any(|command| command
                .contains("systemctl --user start agent-harbor-background.service")),
        "install starts the unit; {}",
        log.hint()
    );
    assert_eq!(
        install_report_line(&outcome.status),
        "running: yes",
        "{}",
        log.hint()
    );

    let no_bus = NoUserBus::default();
    let outcome = install_linux(&spec, &paths, &no_bus).expect("install without a user bus");
    log.record(format!("{outcome:?}"));
    assert_eq!(
        install_report_line(&outcome.status),
        "running: no",
        "{}",
        log.hint()
    );
}

/// Answers `systemctl --user is-active graphical-session.target` as a user
/// manager whose desktop session started that target (GNOME, Plasma), and
/// `show` as an active unit (see the module comment).
#[derive(Default)]
struct GraphicalSession {
    commands: Mutex<Vec<String>>,
}

impl CommandRunner for GraphicalSession {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands").push(command.rendered());
        let stdout = if command.args.iter().any(|arg| arg == "is-active") {
            "active\n"
        } else if command.args.iter().any(|arg| arg == "show") {
            "LoadState=loaded\nActiveState=active\nResult=success\nExecMainStatus=0\n"
        } else {
            ""
        };
        Ok(CommandOutput {
            code: Some(0),
            stdout: stdout.to_owned(),
            stderr: String::new(),
        })
    }
}

/// Rule 4 (amendment of 2026-11-13): the Background Process unit, of an
/// AppImage and of a `--binary` registration alike, is
/// `PartOf=graphical-session.target` and is installed into
/// `graphical-session.target` when the session has it, else into
/// `default.target`; a re-registration from the other kind of session moves
/// the link (systemd.special(7), `graphical-session.target`).
#[test]
fn install_binds_the_unit_to_the_graphical_session_when_the_session_has_one() {
    let mut log =
        TestLog::new("install_binds_the_unit_to_the_graphical_session_when_the_session_has_one");
    let temp = tempfile::tempdir().expect("tempdir");
    let paths = AutostartPaths::for_test(
        temp.path().join("home"),
        Some(temp.path().join("xdg-config")),
    );
    let path = image(temp.path(), "Agent Harbor-0.6.17.AppImage");
    let unit_path = paths.linux_unit_path(&BACKGROUND_APP);
    let graphical_link =
        paths.linux_wants_symlink_path_for(&BACKGROUND_APP, LinuxStartTarget::GraphicalSession);
    let default_link =
        paths.linux_wants_symlink_path_for(&BACKGROUND_APP, LinuxStartTarget::Default);
    for spec in [
        appimage_background_spec(&path, None),
        background_spec(&path),
    ] {
        let session = GraphicalSession::default();
        install_linux(&spec, &paths, &session).expect("install in a graphical session");
        let unit = fs::read_to_string(&unit_path).expect("unit");
        log.record(format!("graphical session:\n{unit}"));
        let unit_section = unit.split("[Service]").next().expect("unit section");
        assert!(
            unit_section.contains("After=graphical-session.target\n"),
            "{}",
            log.hint()
        );
        assert!(
            unit_section.contains("PartOf=graphical-session.target\n"),
            "{}",
            log.hint()
        );
        assert!(
            unit.ends_with("[Install]\nWantedBy=graphical-session.target\n"),
            "{}",
            log.hint()
        );
        assert_eq!(
            fs::read_link(&graphical_link).ok(),
            Some(unit_path.clone()),
            "{}",
            log.hint()
        );
        assert!(default_link.symlink_metadata().is_err(), "{}", log.hint());

        let no_bus = NoUserBus::default();
        let fallback =
            install_linux(&spec, &paths, &no_bus).expect("install without a session target");
        let unit = fs::read_to_string(&unit_path).expect("unit");
        log.record(format!("no session target: {:?}\n{unit}", fallback.action));
        assert_eq!(
            fallback.action,
            AutostartAction::Rewritten,
            "{}",
            log.hint()
        );
        assert!(
            unit.contains("PartOf=graphical-session.target\n"),
            "{}",
            log.hint()
        );
        assert!(
            unit.ends_with("[Install]\nWantedBy=default.target\n"),
            "{}",
            log.hint()
        );
        assert_eq!(
            fs::read_link(&default_link).ok(),
            Some(unit_path.clone()),
            "{}",
            log.hint()
        );
        assert!(graphical_link.symlink_metadata().is_err(), "{}", log.hint());
    }
}

/// The directory name the AppImage runtime extracts to: `appimage_extracted_`
/// and the MD5 of the image file (runtime.c, A16).
#[test]
fn the_extraction_directory_is_named_by_the_images_md5() {
    let mut log = TestLog::new("the_extraction_directory_is_named_by_the_images_md5");
    let temp = tempfile::tempdir().expect("tempdir");
    let image = temp.path().join("abc.AppImage");
    fs::write(&image, b"abc").expect("write image");
    let base = temp.path().join("base");
    let dir = appimage_extraction_dir(&base, &image).expect("hash the image");
    log.record(dir.display().to_string());
    // RFC 1321, appendix A.5: MD5("abc").
    assert_eq!(
        dir,
        base.join("appimage_extracted_900150983cd24fb0d6963f7d28e17f72"),
        "{}",
        log.hint()
    );
    assert!(
        appimage_extraction_dir(&base, &temp.path().join("missing")).is_err(),
        "{}",
        log.hint()
    );
}

/// A child process that keeps one extraction in use until dropped.
struct UsingProcess(Child);

impl Drop for UsingProcess {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Wait until /proc shows the child's working directory or executable.
fn wait_until_visible(child: &Child, dir: &Path) {
    let canonical = dir.canonicalize().expect("canonical dir");
    for _ in 0..200 {
        let pid = child.id();
        let cwd = fs::read_link(format!("/proc/{pid}/cwd")).ok();
        let exe = fs::read_link(format!("/proc/{pid}/exe")).ok();
        if [cwd, exe].iter().flatten().any(|path| path.starts_with(&canonical)) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!(
        "process {} never showed {} in /proc",
        child.id(),
        dir.display()
    );
}

/// Rule 6: `install` removes stale extractions from the private base, and
/// only those: never the registered image's, never one a process uses (its
/// executable, working directory, an open file or a mapping), nothing that is
/// not an extraction directory, and nothing behind a symbolic link.
#[test]
fn pruning_removes_only_unused_extractions_of_other_images() {
    let mut log = TestLog::new("pruning_removes_only_unused_extractions_of_other_images");
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().join("appimage-extract");
    fs::create_dir_all(&base).expect("create base");
    let extraction = |hex: &str| {
        let dir = base.join(format!("appimage_extracted_{hex}"));
        fs::create_dir_all(dir.join("resources/cli")).expect("create extraction");
        fs::write(dir.join("AppRun"), b"#!/bin/sh\n").expect("write AppRun");
        dir
    };
    let keep = extraction(&"a".repeat(32));
    let stale = extraction(&"b".repeat(32));
    let used_as_cwd = extraction(&"c".repeat(32));
    let used_as_exe = extraction(&"d".repeat(32));
    let open_file = extraction(&"e".repeat(32));
    // Not the runtime's name: too short, upper case, a file.
    let short = extraction("0123");
    let upper = extraction(&"F".repeat(32));
    let file = base.join(format!("appimage_extracted_{}", "1".repeat(32)));
    fs::write(&file, b"not a directory").expect("write file");
    // A symbolic link with the runtime's name, pointing outside the base.
    let outside = temp.path().join("outside");
    fs::create_dir_all(&outside).expect("create outside");
    fs::write(outside.join("precious"), b"keep me").expect("write precious");
    let link = base.join(format!("appimage_extracted_{}", "2".repeat(32)));
    std::os::unix::fs::symlink(&outside, &link).expect("symlink");
    let other = base.join("unrelated");
    fs::create_dir_all(&other).expect("create unrelated");

    let sleeper = Command::new("sleep")
        .arg("60")
        .current_dir(&used_as_cwd)
        .spawn()
        .expect("spawn sleep in the extraction");
    let cwd_user = UsingProcess(sleeper);
    wait_until_visible(&cwd_user.0, &used_as_cwd);
    // A copy of a real executable inside the extraction, as Tier 1's ELF is.
    let sleep_path = which("sleep");
    let copied = used_as_exe.join("resources/cli/sleep");
    fs::copy(&sleep_path, &copied).expect("copy sleep");
    fs::set_permissions(&copied, fs::Permissions::from_mode(0o755)).expect("chmod copy");
    let exe_user = UsingProcess(
        Command::new(&copied)
            .arg("60")
            .current_dir(temp.path())
            .spawn()
            .expect("spawn the copied sleep"),
    );
    wait_until_visible(&exe_user.0, &used_as_exe);
    // A shell reading a script from the extraction holds it open, as the
    // dispatcher's shell does before it execs.
    let script = open_file.join("AppRun");
    fs::write(&script, b"sleep 60\n").expect("write script");
    let fd_user = UsingProcess(
        Command::new("sh")
            .arg("-c")
            .arg(format!("exec 9<'{}'; exec sleep 60", script.display()))
            .current_dir(temp.path())
            .spawn()
            .expect("spawn the reader"),
    );
    let fd_visible = || {
        fs::read_dir(format!("/proc/{}/fd", fd_user.0.id()))
            .map(|entries| {
                entries.filter_map(Result::ok).any(|entry| {
                    fs::read_link(entry.path()).is_ok_and(|target| target.starts_with(&open_file))
                })
            })
            .unwrap_or(false)
    };
    for _ in 0..200 {
        if fd_visible() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        fd_visible(),
        "the reader never opened the script; {}",
        log.hint()
    );

    let report = prune_appimage_extractions(&base, &keep);
    log.record(format!("{report:#?}"));

    assert_eq!(report.removed, vec![stale.clone()], "{}", log.hint());
    assert!(!stale.exists(), "{}", log.hint());
    for kept in [
        &keep,
        &used_as_cwd,
        &used_as_exe,
        &open_file,
        &short,
        &upper,
        &other,
    ] {
        assert!(
            kept.join("AppRun").exists() || kept == &other,
            "{} was removed; {}",
            kept.display(),
            log.hint()
        );
    }
    assert!(file.is_file(), "{}", log.hint());
    assert!(link.symlink_metadata().is_ok(), "{}", log.hint());
    assert!(outside.join("precious").is_file(), "{}", log.hint());
    let mut in_use = report.in_use.clone();
    in_use.sort();
    assert_eq!(
        in_use,
        vec![used_as_cwd.clone(), used_as_exe.clone(), open_file.clone()],
        "{}",
        log.hint()
    );
    assert!(report.failed.is_empty(), "{}", log.hint());

    // Once nothing uses them, the next prune removes them.
    drop((cwd_user, exe_user, fd_user));
    let report = prune_appimage_extractions(&base, &keep);
    log.record(format!("{report:#?}"));
    let mut removed = report.removed.clone();
    removed.sort();
    assert_eq!(
        removed,
        vec![used_as_cwd, used_as_exe, open_file],
        "{}",
        log.hint()
    );
    assert!(keep.join("AppRun").exists(), "{}", log.hint());

    // A base that does not exist yet is nothing to prune.
    let report = prune_appimage_extractions(&temp.path().join("absent"), &keep);
    assert!(
        report.removed.is_empty() && report.failed.is_empty(),
        "{}",
        log.hint()
    );
}

/// Rule 6's pruning also counts a file that a process only maps, with no
/// descriptor, executable or working directory under the extraction: a
/// shared library of `resources/lib/ah-background/` that the loader mapped
/// and closed (proc(5) `maps`). The mapping is the test process's own, made
/// with mmap(2) and its descriptor closed before the prune.
#[cfg(target_os = "linux")]
#[test]
fn pruning_keeps_an_extraction_that_is_only_mapped() {
    use std::os::fd::AsRawFd as _;

    let mut log = TestLog::new("pruning_keeps_an_extraction_that_is_only_mapped");
    let temp = tempfile::tempdir().expect("tempdir");
    let base = temp.path().join("appimage-extract");
    let keep = base.join(format!("appimage_extracted_{}", "a".repeat(32)));
    let mapped_dir = base.join(format!("appimage_extracted_{}", "9".repeat(32)));
    fs::create_dir_all(mapped_dir.join("resources/lib")).expect("create extraction");
    let library = mapped_dir.join("resources/lib/libfixture.so");
    fs::write(&library, vec![0x7f_u8; 4096]).expect("write library");

    let file = fs::File::open(&library).expect("open library");
    // SAFETY: a private, read-only mapping of a 4096-byte file this test owns;
    // it is unmapped below and never read through.
    let address = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ,
            libc::MAP_PRIVATE,
            file.as_raw_fd(),
            0,
        )
    };
    assert_ne!(address, libc::MAP_FAILED, "mmap failed; {}", log.hint());
    drop(file);
    let maps = fs::read_to_string("/proc/self/maps").expect("read own maps");
    let canonical = library.canonicalize().expect("canonical library");
    assert!(
        maps.contains(canonical.to_str().expect("utf-8 path")),
        "the mapping is not in /proc/self/maps; {}",
        log.hint()
    );

    let report = prune_appimage_extractions(&base, &keep);
    log.record(format!("{report:#?}"));
    assert_eq!(report.in_use, vec![mapped_dir.clone()], "{}", log.hint());
    assert!(library.is_file(), "{}", log.hint());

    // SAFETY: the mapping made above, of that length, not used afterwards.
    assert_eq!(unsafe { libc::munmap(address, 4096) }, 0, "{}", log.hint());
    let report = prune_appimage_extractions(&base, &keep);
    log.record(format!("{report:#?}"));
    assert_eq!(report.removed, vec![mapped_dir.clone()], "{}", log.hint());
    assert!(!mapped_dir.exists(), "{}", log.hint());
}

fn which(program: &str) -> PathBuf {
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("{program} is not on PATH"))
        .canonicalize()
        .expect("canonical program")
}
