// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Every test in this file wires up unix-only APIs (std::os::unix,
// PermissionsExt, UnixStream, tokio::net::UnixStream); nothing here
// runs on Windows in practice, so gate the whole test target on unix
// to keep the Windows workspace build green.
#![cfg(unix)]

//! M3 verification: either sudo launch flag arms the broker and results in the
//! `AH_SUDO_SOCKET` env var (and the PATH shim) being set for the agent.
//!
//! This exercises the real flag → arming → env wiring through
//! `ArmedBroker::arm` (the function the agent-launch path uses), with the real
//! `ah-sudo-broker` binary and a fake `sudo` injected via `AH_SUDO_REAL_SUDO`
//! so no privilege is required.

use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use ah_cli::agent::network::DomainSettings;
use ah_cli::agent::sudo::{ArmedBroker, SudoFlags, SudoSettings};

/// Serializes tests mutating the process-global `AH_SUDO_*` env vars.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Locate the built `ah-sudo-broker` binary next to this test binary.
fn broker_bin() -> PathBuf {
    // Integration tests live under target/<profile>/deps/; the broker binary is
    // built at target/<profile>/ah-sudo-broker.
    let test_exe = std::env::current_exe().expect("current_exe");
    let deps_dir = test_exe.parent().expect("deps dir");
    let profile_dir = deps_dir.parent().expect("profile dir");
    let candidate = profile_dir.join("ah-sudo-broker");
    assert!(
        candidate.exists(),
        "ah-sudo-broker binary not found at {candidate:?}; build it first"
    );
    candidate
}

/// Write a fake `sudo` that strips front-end flags and execs its target. Lets
/// `sudo -v` (arming) and the keepalive succeed trivially with no privilege.
fn write_fake_sudo(dir: &Path) -> PathBuf {
    let path = dir.join("fake-sudo");
    let script = r#"#!/usr/bin/env bash
args=()
while [[ $# -gt 0 ]]; do
  case "$1" in
    -n|-k|-v) shift ;;
    -u) shift 2 ;;
    --) shift; break ;;
    -*) shift ;;
    *) break ;;
  esac
done
[[ $# -eq 0 ]] && exit 0
exec "$@"
"#;
    {
        let mut f = std::fs::File::create(&path).unwrap();
        f.write_all(script.as_bytes()).unwrap();
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn clear_sudo_env() {
    for k in [
        "AH_SUDO_ALLOW_DYNAMIC",
        "AH_SUDO_ALLOWED_COMMANDS",
        "AH_SUDO_RUN_AS",
        "AH_SUDO_USE_DAEMON",
        "AH_SUDO_KEEPALIVE_SECS",
        "AH_SUDO_CONFIG_JSON",
        "AH_SUDO_SOCKET",
    ] {
        std::env::remove_var(k);
    }
}

#[test]
fn test_flags_arm_broker_and_set_env() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_sudo_env();

    let dir = tempfile::tempdir().unwrap();
    let fake_sudo = write_fake_sudo(dir.path());
    // Point the broker at the built binary + fake sudo.
    std::env::set_var("AH_SUDO_BROKER_BIN", broker_bin());
    std::env::set_var("AH_SUDO_REAL_SUDO", &fake_sudo);

    // (a) `--allow-dynamic-sudo` arms the broker.
    let settings_dyn = SudoSettings::resolve(
        None,
        &SudoFlags {
            allow_dynamic: true,
            ..Default::default()
        },
    );
    assert!(settings_dyn.is_armed(), "dynamic flag must arm the broker");
    {
        let armed = ArmedBroker::arm(settings_dyn, DomainSettings::default())
            .expect("arming should succeed with fake sudo")
            .expect("dynamic flag arms → Some(ArmedBroker)");

        let env = armed.env_vars();
        let socket = env
            .iter()
            .find(|(k, _)| k == "AH_SUDO_SOCKET")
            .map(|(_, v)| v.clone())
            .expect("AH_SUDO_SOCKET must be exported to the agent");
        assert!(!socket.is_empty(), "AH_SUDO_SOCKET must be a real path");

        // The PATH shim dir exists and prepends ahead of the inherited PATH.
        let prefix = armed.path_prefix();
        assert!(prefix.exists(), "shim bin dir must exist: {prefix:?}");
        let merged = armed.prepend_path("/usr/bin");
        assert!(
            merged.starts_with(&*prefix.to_string_lossy()),
            "shim dir must be prepended to PATH: {merged}"
        );
        assert!(prefix.join("sudo").exists(), "a `sudo` stand-in must exist");

        // The session marker is exported too.
        assert!(
            env.iter().any(|(k, _)| k == "AH_SUDO_SESSION_ACTIVE"),
            "AH_SUDO_SESSION_ACTIVE must be exported"
        );
    } // armed dropped here → disarm + cleanup.

    // (b) `--allowed-sudo-commands` (an allowlist) also arms the broker.
    let settings_list = SudoSettings::resolve(
        None,
        &SudoFlags {
            allowed_commands: Some("apt-get *".to_string()),
            ..Default::default()
        },
    );
    assert!(settings_list.is_armed(), "allowlist must arm the broker");
    {
        let armed = ArmedBroker::arm(settings_list, DomainSettings::default())
            .expect("arming should succeed")
            .expect("allowlist arms → Some(ArmedBroker)");
        assert!(
            armed.env_vars().iter().any(|(k, _)| k == "AH_SUDO_SOCKET"),
            "AH_SUDO_SOCKET must be set when armed via allowlist"
        );
        // The allowlist is exported so a re-launched broker / request-sudo sees it.
        assert!(
            armed
                .env_vars()
                .iter()
                .any(|(k, v)| k == "AH_SUDO_ALLOWED_COMMANDS" && v == "apt-get *"),
            "AH_SUDO_ALLOWED_COMMANDS must carry the allowlist"
        );
    }

    // (c) No flags / no config → NOT armed, no broker, no env.
    let disarmed = SudoSettings::resolve(None, &SudoFlags::default());
    assert!(!disarmed.is_armed(), "default must be disarmed");
    let none =
        ArmedBroker::arm(disarmed, DomainSettings::default()).expect("disarmed arm is a no-op");
    assert!(none.is_none(), "disarmed → no broker, no env changes");

    clear_sudo_env();
    std::env::remove_var("AH_SUDO_BROKER_BIN");
    std::env::remove_var("AH_SUDO_REAL_SUDO");
}
