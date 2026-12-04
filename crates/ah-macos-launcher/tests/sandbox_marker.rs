// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS launcher marks every workload it starts as running in an
//! agent's sandbox (`AH_AGENT_SANDBOX=1`;
//! `specs/Encrypted-Chat-History-Database.md` § "The sandbox marker"), after
//! the caller's environment and after a cleared one, on both of its launch
//! paths: `launch_in_sandbox` (the `exec` in place, through the
//! `ah-macos-launcher` binary) and `stand_in_command` (`sandbox-exec` as a
//! child of the launcher).
//!
//! Each cell runs `/bin/sh` under the real Seatbelt profile and reads the
//! variable from inside it. Nothing is mocked.

#![cfg(target_os = "macos")]

use std::process::Command;

use ah_domain_types::agent_harbor_state::{AGENT_SANDBOX_ENV, AGENT_SANDBOX_ENV_VALUE};
use ah_macos_launcher::{LauncherConfig, MmapExecPolicy};
use ah_process_output::ReliableOutput;

/// The script that reports the marker as the sandboxed shell sees it.
fn report_marker() -> String {
    format!("printf 'marker=%s' \"${{{AGENT_SANDBOX_ENV}-unset}}\"")
}

/// A profile that lets `/bin/sh` start and nothing more than read the system.
fn shell_config() -> LauncherConfig {
    LauncherConfig::new(vec!["/bin/sh".into(), "-c".into(), report_marker()])
        .allow_read("/")
        .allow_exec("/bin")
        .allow_exec("/usr")
        .allow_exec("/System")
        .allow_file_map()
        .mmap_exec_policy(MmapExecPolicy::Allow)
}

fn expected() -> String {
    format!("marker={AGENT_SANDBOX_ENV_VALUE}")
}

/// `stand_in_command`: the sandboxed child sees the marker, and a value the
/// launcher's own environment would hand down (`0`) does not survive.
#[test]
fn the_stand_in_command_marks_the_workload() {
    let mut command = ah_macos_launcher::stand_in_command(shell_config()).expect("stand-in");
    assert!(
        command.get_envs().any(|(name, value)| name == AGENT_SANDBOX_ENV
            && value.is_some_and(|value| value == AGENT_SANDBOX_ENV_VALUE)),
        "the stand-in command sets the marker itself"
    );
    let output = command.reliable_output().expect("run the sandboxed shell");
    assert!(
        output.status.success(),
        "the sandboxed shell failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected());
}

/// `launch_in_sandbox`, through the launcher binary that `exec`s in place:
/// the marker is set over an inherited `0` and over a cleared environment.
#[test]
fn the_in_place_launch_marks_the_workload_over_an_inherited_value_and_a_cleared_environment() {
    let launcher = env!("CARGO_BIN_EXE_ah-macos-launcher");
    let launch = |prepare: &dyn Fn(&mut Command)| {
        let mut command = Command::new(launcher);
        command.args([
            "--allow-read",
            "/",
            "--allow-exec",
            "/bin",
            "--allow-exec",
            "/usr",
            "--allow-exec",
            "/System",
            "--",
            "/bin/sh",
            "-c",
            &report_marker(),
        ]);
        prepare(&mut command);
        let output = command.reliable_output().expect("run the launcher");
        assert!(
            output.status.success(),
            "the launcher failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    };
    assert_eq!(
        launch(&|command| {
            command.env(AGENT_SANDBOX_ENV, "0");
        }),
        expected(),
        "an inherited value does not survive"
    );
    assert_eq!(
        launch(&|command| {
            command.env_clear();
        }),
        expected(),
        "a cleared environment still gets the marker"
    );
}
