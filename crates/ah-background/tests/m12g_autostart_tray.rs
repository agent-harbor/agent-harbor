// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::{fs, io::Write, path::PathBuf, sync::Mutex};

use ah_background::{
    AutostartAction, AutostartPaths, BACKGROUND_APP, CommandOutput, CommandRunner, CommandSpec,
    RgbaColor, TRAY_ICON_SIZE, TRAY_MENU_QUIT_ID, Tier1Config, Tier1Mode, TrayAction,
    TrayAudioState, TrayInput, TrayMouseButton, TrayMouseButtonState, action_for_tray_input,
    background_spec, install_macos, install_windows, render_constellation_icon,
    render_macos_launchd_plist, render_tray_icon, render_windows_run_value, uninstall_macos,
    uninstall_windows, windows_install_command,
};
// The linux install/uninstall helpers plus `AutostartPlatform` are only used
// from the `#[cfg(unix)]` `linux_install_writes_unit_and_enable_symlink_then_uninstalls`
// test below, so gate the import to match — otherwise Windows clippy sees them
// as dead.
#[cfg(unix)]
use ah_background::{AutostartPlatform, install_linux, uninstall_linux};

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

#[test]
fn cli_parses_install_and_uninstall_commands() {
    let mut log = TestLog::new("cli_parses_install_and_uninstall_commands");
    let binary = "/tmp/Agent Harbor/ah-background";

    let install = Tier1Config::from_args_and_env(["ah-background", "install", "--binary", binary])
        .expect("parse install command");
    log.record(format!("install={install:?}"));
    assert_eq!(
        install.mode,
        Tier1Mode::Install {
            binary_path: Some(PathBuf::from(binary)),
            appimage: None,
            extract_base: None,
        },
        "{}",
        log.hint()
    );

    let uninstall = Tier1Config::from_args_and_env(["ah-background", "uninstall"])
        .expect("parse uninstall command");
    log.record(format!("uninstall={uninstall:?}"));
    assert_eq!(uninstall.mode, Tier1Mode::Uninstall, "{}", log.hint());

    let err = Tier1Config::from_args_and_env(["ah-background", "install", "--unknown"])
        .expect_err("unknown install flag is rejected");
    log.record(format!("error={err:#}"));
    assert!(
        err.to_string().contains("unsupported install argument"),
        "{}",
        log.hint()
    );
}

#[cfg(unix)]
#[test]
fn linux_install_writes_unit_and_enable_symlink_then_uninstalls() {
    let mut log = TestLog::new("linux_install_writes_unit_and_enable_symlink_then_uninstalls");
    let temp = tempfile::tempdir().expect("tempdir");
    let binary = temp.path().join("Agent Harbor").join("ah-background");
    fs::create_dir_all(binary.parent().expect("binary parent")).expect("create binary parent");
    fs::write(&binary, b"#!/bin/sh\n").expect("write fake binary");
    let paths = AutostartPaths::for_test(
        temp.path().join("home"),
        Some(temp.path().join("xdg-config")),
    );

    let spec = background_spec(&binary);
    let runner = RecordingRunner::default();

    let report = install_linux(&spec, &paths, &runner).expect("install linux");
    log.record(format!("install_report={report:?}"));
    assert_eq!(
        report.status.platform,
        AutostartPlatform::Linux,
        "{}",
        log.hint()
    );
    assert_eq!(report.action, AutostartAction::Installed, "{}", log.hint());

    let unit = fs::read_to_string(paths.linux_unit_path(&BACKGROUND_APP)).expect("read unit");
    log.record(unit.clone());
    assert!(unit.contains("[Service]"), "{}", log.hint());
    assert!(
        unit.contains(&format!("ExecStart=\"{}\"", binary.display())),
        "{}",
        log.hint()
    );
    assert!(unit.contains("WantedBy=default.target"), "{}", log.hint());
    assert_eq!(
        fs::read_link(paths.linux_wants_symlink_path(&BACKGROUND_APP)).expect("read wants symlink"),
        paths.linux_unit_path(&BACKGROUND_APP),
        "{}",
        log.hint()
    );

    let uninstall = uninstall_linux(&spec, &paths, &runner).expect("uninstall linux");
    log.record(format!("uninstall_report={uninstall:?}"));
    assert!(
        !paths.linux_unit_path(&BACKGROUND_APP).exists(),
        "{}",
        log.hint()
    );
    assert!(
        !paths.linux_wants_symlink_path(&BACKGROUND_APP).exists(),
        "{}",
        log.hint()
    );
}

#[test]
fn macos_plist_render_and_file_install_are_deterministic() {
    let mut log = TestLog::new("macos_plist_render_and_file_install_are_deterministic");
    let temp = tempfile::tempdir().expect("tempdir");
    let binary = temp.path().join("Agent & Harbor").join("ah-background");
    fs::create_dir_all(binary.parent().expect("binary parent")).expect("create binary parent");
    fs::write(&binary, b"#!/bin/sh\n").expect("write fake binary");
    let spec = background_spec(&binary);

    let rendered = render_macos_launchd_plist(&spec).expect("render plist");
    log.record(rendered.clone());
    assert!(rendered.contains("<key>Label</key>"), "{}", log.hint());
    assert!(
        rendered.contains("com.agent-harbor.background"),
        "{}",
        log.hint()
    );
    assert!(rendered.contains("Agent &amp; Harbor"), "{}", log.hint());
    assert!(rendered.contains("<key>RunAtLoad</key>"), "{}", log.hint());

    let paths = AutostartPaths::for_test(temp.path().join("home"), None);
    let runner = RecordingRunner::default();
    let report = install_macos(&spec, &paths, &runner).expect("install macos");
    log.record(format!("install_report={report:?}"));
    assert!(
        paths.macos_plist_path(&BACKGROUND_APP).exists(),
        "{}",
        log.hint()
    );
    uninstall_macos(&spec, &paths, &runner).expect("uninstall macos");
    assert!(
        !paths.macos_plist_path(&BACKGROUND_APP).exists(),
        "{}",
        log.hint()
    );
}

#[test]
fn windows_run_key_install_and_uninstall_use_injected_runner() {
    let mut log = TestLog::new("windows_run_key_install_and_uninstall_use_injected_runner");
    let temp = tempfile::tempdir().expect("tempdir");
    let binary = temp.path().join("Agent Harbor").join("ah-background.exe");
    fs::create_dir_all(binary.parent().expect("binary parent")).expect("create binary parent");
    fs::write(&binary, b"fake").expect("write fake binary");
    let spec = background_spec(&binary);
    let paths = AutostartPaths::for_test(temp.path().join("home"), None);
    let runner = RecordingRunner::default();

    assert_eq!(
        render_windows_run_value(&spec).expect("render run value"),
        format!("\"{}\"", binary.display()),
        "{}",
        log.hint()
    );
    let install_command = windows_install_command(&spec, &paths).expect("install command");
    log.record(format!("install_command={install_command:?}"));
    assert_eq!(install_command.program, "reg", "{}", log.hint());
    assert!(
        install_command.args.contains(&"add".to_owned()),
        "{}",
        log.hint()
    );

    let install_report = install_windows(&spec, &paths, &runner).expect("install windows");
    let uninstall_report = uninstall_windows(&spec, &paths, &runner).expect("uninstall windows");
    log.record(format!("install_report={install_report:?}"));
    log.record(format!("uninstall_report={uninstall_report:?}"));
    assert_eq!(
        install_report.action,
        AutostartAction::Installed,
        "{}",
        log.hint()
    );
    assert_eq!(
        uninstall_report.action,
        AutostartAction::Uninstalled,
        "{}",
        log.hint()
    );

    // The status probe reads the key back through the same runner, so filter to
    // the two mutations rather than pinning a total that now includes queries.
    let commands = runner.commands.lock().expect("commands mutex");
    let mutations: Vec<&CommandSpec> = commands
        .iter()
        .filter(|command| {
            matches!(
                command.args.first().map(String::as_str),
                Some("add" | "delete")
            )
        })
        .collect();
    assert_eq!(mutations.len(), 2, "{}", log.hint());
    assert_eq!(mutations[0].args[0], "add", "{}", log.hint());
    assert_eq!(mutations[1].args[0], "delete", "{}", log.hint());
}

/// Records every command and emulates the one piece of state the Windows
/// backend reads back: the `HKCU\…\Run` value it just wrote.
///
/// Emulating rather than stubbing matters — `enable` classifies its own action
/// by first asking the registry what is there, so a runner that answered
/// "nothing" to every query would make a rewrite indistinguishable from a fresh
/// install.
#[derive(Default)]
struct RecordingRunner {
    commands: Mutex<Vec<CommandSpec>>,
    run_value: Mutex<Option<(String, String)>>,
}

impl CommandRunner for RecordingRunner {
    fn capture(&self, command: &CommandSpec) -> anyhow::Result<CommandOutput> {
        self.commands.lock().expect("commands mutex").push(command.clone());
        let args: Vec<&str> = command.args.iter().map(String::as_str).collect();
        if command.program != "reg" {
            // systemctl / launchctl / loginctl in this harness: report "not
            // available" so the engine falls back to the on-disk truth, which
            // is what these tests are pinning.
            return Ok(CommandOutput {
                code: Some(1),
                stdout: String::new(),
                stderr: String::new(),
            });
        }
        match args.first().copied() {
            Some("add") => {
                let name = args.get(3).copied().unwrap_or_default().to_owned();
                let data = args.get(7).copied().unwrap_or_default().to_owned();
                *self.run_value.lock().expect("run value mutex") = Some((name, data));
                Ok(CommandOutput {
                    code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
            Some("delete") => {
                *self.run_value.lock().expect("run value mutex") = None;
                Ok(CommandOutput {
                    code: Some(0),
                    stdout: String::new(),
                    stderr: String::new(),
                })
            }
            Some("query") => match self.run_value.lock().expect("run value mutex").clone() {
                Some((name, data)) => Ok(CommandOutput {
                    code: Some(0),
                    stdout: format!(
                        "{}\n    {name}    REG_SZ    {data}\n",
                        ah_background::WINDOWS_RUN_KEY_PATH
                    ),
                    stderr: String::new(),
                }),
                None => Ok(CommandOutput {
                    code: Some(1),
                    stdout: String::new(),
                    stderr:
                        "ERROR: The system was unable to find the specified registry key or value."
                            .to_owned(),
                }),
            },
            _ => Ok(CommandOutput {
                code: Some(0),
                stdout: String::new(),
                stderr: String::new(),
            }),
        }
    }
}

#[test]
fn tray_action_mapping_covers_icon_and_menu_inputs() {
    let mut log = TestLog::new("tray_action_mapping_covers_icon_and_menu_inputs");
    let left_click = TrayInput::IconClick {
        button: TrayMouseButton::Left,
        state: TrayMouseButtonState::Up,
    };
    let right_click = TrayInput::IconClick {
        button: TrayMouseButton::Right,
        state: TrayMouseButtonState::Up,
    };
    let left_press = TrayInput::IconClick {
        button: TrayMouseButton::Left,
        state: TrayMouseButtonState::Down,
    };
    log.record(format!(
        "left_click={left_click:?} right_click={right_click:?} left_press={left_press:?}"
    ));

    assert_eq!(
        action_for_tray_input(&left_click),
        // STL-M13: the primary click opens the Fleet popup.
        Some(TrayAction::TogglePopup(ah_background::TrayAnchor::default())),
        "{}",
        log.hint()
    );
    assert_eq!(action_for_tray_input(&left_press), None, "{}", log.hint());
    assert_eq!(action_for_tray_input(&right_click), None, "{}", log.hint());
    // The retired Show Window item maps to nothing: the Tier 1 menu has no
    // such entry (specs/Agent-Harbor-GUI.md "Tooltip + context menu").
    assert_eq!(
        action_for_tray_input(&TrayInput::MenuItem {
            id: "ah-background-show-window".to_owned()
        }),
        None,
        "{}",
        log.hint()
    );
    assert_eq!(
        action_for_tray_input(&TrayInput::MenuItem {
            id: TRAY_MENU_QUIT_ID.to_owned()
        }),
        Some(TrayAction::Quit),
        "{}",
        log.hint()
    );
}

#[test]
fn constellation_icon_renders_non_blank_ah_mark() {
    let mut log = TestLog::new("constellation_icon_renders_non_blank_ah_mark");
    let image = render_constellation_icon(TRAY_ICON_SIZE, RgbaColor::IDLE_CALM_GRAY);
    let opaque_pixels = image.rgba.chunks_exact(4).filter(|pixel| pixel[3] > 0).count();
    log.record(format!(
        "size={}x{} opaque_pixels={opaque_pixels}",
        image.width, image.height
    ));

    assert_eq!(image.width, TRAY_ICON_SIZE, "{}", log.hint());
    assert_eq!(image.height, TRAY_ICON_SIZE, "{}", log.hint());
    assert_eq!(
        image.rgba.len(),
        (TRAY_ICON_SIZE * TRAY_ICON_SIZE * 4) as usize,
        "{}",
        log.hint()
    );
    assert!((80..=220).contains(&opaque_pixels), "{}", log.hint());
    assert_eq!(
        alpha_at(&image.rgba, TRAY_ICON_SIZE, 0, 0),
        0,
        "{}",
        log.hint()
    );
    assert!(
        alpha_at(&image.rgba, TRAY_ICON_SIZE, 11, 11) > 0,
        "{}",
        log.hint()
    );
}

#[test]
fn audio_tray_overlay_is_additive_and_state_distinct() {
    let mut log = TestLog::new("audio_tray_overlay_is_additive_and_state_distinct");
    let idle = render_tray_icon(
        TRAY_ICON_SIZE,
        RgbaColor::IDLE_CALM_GRAY,
        TrayAudioState::Idle,
    );
    let capturing = render_tray_icon(
        TRAY_ICON_SIZE,
        RgbaColor::IDLE_CALM_GRAY,
        TrayAudioState::Capturing,
    );
    let processing = render_tray_icon(
        TRAY_ICON_SIZE,
        RgbaColor::IDLE_CALM_GRAY,
        TrayAudioState::Processing,
    );
    let failed = render_tray_icon(
        TRAY_ICON_SIZE,
        RgbaColor::IDLE_CALM_GRAY,
        TrayAudioState::Failed,
    );

    let idle_opaque = opaque_pixel_count(&idle);
    let capturing_opaque = opaque_pixel_count(&capturing);
    log.record(format!(
        "idle_opaque={idle_opaque} capturing_opaque={capturing_opaque}"
    ));

    assert!(capturing_opaque > idle_opaque, "{}", log.hint());
    assert_ne!(idle.rgba, capturing.rgba, "{}", log.hint());
    assert_ne!(capturing.rgba, processing.rgba, "{}", log.hint());
    assert_ne!(processing.rgba, failed.rgba, "{}", log.hint());
    assert_eq!(
        alpha_at(&capturing.rgba, TRAY_ICON_SIZE, 11, 11),
        alpha_at(&idle.rgba, TRAY_ICON_SIZE, 11, 11),
        "{}",
        log.hint()
    );
}

fn alpha_at(rgba: &[u8], width: u32, x: u32, y: u32) -> u8 {
    rgba[((y * width + x) * 4 + 3) as usize]
}

fn opaque_pixel_count(image: &ah_background::TrayIconImage) -> usize {
    image.rgba.chunks_exact(4).filter(|pixel| pixel[3] > 0).count()
}

#[test]
fn tray_menu_items_map_to_entry_modes_and_the_full_app() {
    use ah_background::{TRAY_MENU_NEW_CHAT_ID, TRAY_MENU_NEW_TASK_ID, TRAY_MENU_OPEN_APP_ID};
    let action = |id: &str| action_for_tray_input(&TrayInput::MenuItem { id: id.to_owned() });
    assert_eq!(action(TRAY_MENU_NEW_TASK_ID), Some(TrayAction::NewTask));
    assert_eq!(action(TRAY_MENU_NEW_CHAT_ID), Some(TrayAction::NewChat));
    assert_eq!(action(TRAY_MENU_OPEN_APP_ID), Some(TrayAction::OpenApp));
}
