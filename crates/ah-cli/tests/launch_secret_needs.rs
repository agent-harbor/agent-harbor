// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah agent start --print-launch-secret-needs` through the real binary: what a
//! server asks before it hands a launch anything (`ah_proc_contain::launch_secrets`).
//! Uses no mock: a real `AH_HOME` and Extensions installed by `ah extensions install`.

#[path = "common/user_profile.rs"]
mod user_profile;

use ah_process_output::ReliableOutput as _;
use std::path::Path;
use std::process::Command;

fn ah(home: &Path) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ah"));
    command
        .env("AH_HOME", home)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        // Its log and the rest of its per-user state: without these, `ah`
        // logged to the developer's `%APPDATA%\agent-harbor` on Windows.
        .envs(user_profile::user_profile_env(&home.join("profile")))
        .env("AH_DISABLE_KEYCHAIN_FALLBACK", "1")
        .env_remove("AH_PLATFORM_ORG")
        .env_remove("AH_PLATFORM_TOKEN")
        .env_remove("AH_VAULT_PASSPHRASE")
        .env_remove("AH_SECRET_SHIELD_MODE");
    command
}

fn install(home: &Path, name: &str, manifest_tail: &str) {
    let source = home.join(format!("source-{name}"));
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(
        source.join("extension.toml"),
        format!("name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"t\"\n\n{manifest_tail}"),
    )
    .unwrap();
    let output = ah(home)
        .args(["extensions", "install", name, "--from"])
        .arg(&source)
        .arg("--yes")
        .reliable_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

fn needs(home: &Path) -> serde_json::Value {
    needs_with(home, &[])
}

fn needs_with(home: &Path, env: &[(&str, &str)]) -> serde_json::Value {
    let output = ah(home)
        .envs(env.iter().copied())
        .args([
            "agent",
            "start",
            "--print-launch-secret-needs",
            "--agent",
            "claude",
            "--cwd",
        ])
        .arg(home)
        .reliable_output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap()
}

const CREDENTIAL: &str =
    "[[credentials]]\nname = \"c\"\nkind = \"bearer_token\"\ninject_as = { env = \"T_PAT\" }\n";

#[test]
fn a_launch_needs_only_what_its_effective_set_declares() {
    let home = tempfile::tempdir().unwrap();
    let none = needs(home.path());
    assert_eq!(none["vault_passphrase"], false, "{none}");
    assert_eq!(none["platform_token"], false, "{none}");

    install(home.path(), "with-credential", CREDENTIAL);
    let credential = needs(home.path());
    assert_eq!(credential["vault_passphrase"], true, "{credential}");
    assert_eq!(credential["platform_token"], false, "{credential}");
}

/// A launch that shields secrets needs the shield's values handed over: the
/// server holds them, and no child of the server inherits them.
#[test]
fn a_launch_that_shields_secrets_needs_the_shield_values() {
    let home = tempfile::tempdir().unwrap();
    assert_eq!(needs(home.path())["shield"], false);
    for mode in ["on", "strict"] {
        let shielding = needs_with(home.path(), &[("AH_SECRET_SHIELD_MODE", mode)]);
        assert_eq!(shielding["shield"], true, "{mode}: {shielding}");
        assert_eq!(shielding["vault_passphrase"], false, "{shielding}");
    }
    let off = needs_with(home.path(), &[("AH_SECRET_SHIELD_MODE", "off")]);
    assert_eq!(off["shield"], false, "{off}");
}

#[test]
fn a_paid_extension_needs_the_token_and_no_passphrase() {
    let home = tempfile::tempdir().unwrap();
    // A paid Extension reaches the launch set only if it affects sessions.
    install(
        home.path(),
        "paid",
        "affects_sessions = true\n\n[pricing]\nsku = \"s\"\n",
    );
    let paid = needs(home.path());
    assert_eq!(paid["vault_passphrase"], false, "{paid}");
    assert_eq!(paid["platform_token"], true, "{paid}");
}

/// The real `ah` reads a handed descriptor and closes it before it starts anything:
/// the recorder's child, which reports the descriptors of itself and of every
/// process between it and this test, finds no copy of the pipe, and no variable
/// naming it.
#[cfg(target_os = "linux")]
#[test]
fn a_handed_descriptor_is_closed_before_anything_starts() {
    use std::io::Write;
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;

    let home = tempfile::tempdir().unwrap();
    let mut fds = [0; 2];
    // SAFETY: room for the two descriptors `pipe2` writes.
    assert_eq!(unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) }, 0);
    // SAFETY: just created, owned here.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    std::fs::File::from(write).write_all(br#"{"platform_token":"t"}"#).unwrap();
    let pipe = std::fs::read_link(format!("/proc/self/fd/{}", read.as_raw_fd())).unwrap();
    let report = home.path().join("fds.txt");
    let number = read.as_raw_fd();
    let mut command = ah(home.path());
    command
        .env("AH_LAUNCH_SECRETS_FD", number.to_string())
        .args([
            "agent",
            "record",
            "--session-id",
            "fd-test",
            "--headless",
            "--out-file",
        ])
        .arg(home.path().join("r.ahr"))
        .args(["--", "sh", "-c"])
        .arg(format!(
            // Every `ah` between this test and the child: a launch may relaunch itself.
            "{{ ls -l /proc/self/fd; p=$PPID; while [ \"$p\" -gt 1 ] && [ \"$p\" != {test} ]; do \
             echo ANCESTOR $p; ls -l /proc/$p/fd; p=$(cut -d' ' -f4 /proc/$p/stat); done; env; }} > {report} 2>&1",
            test = std::process::id(),
            report = report.display()
        ));
    // SAFETY: async-signal-safe; clears close-on-exec in the child only.
    unsafe {
        command.pre_exec(move || {
            libc::fcntl(number, libc::F_SETFD, 0);
            Ok(())
        });
    }
    let output = command.reliable_output().unwrap();
    drop(read);
    let seen = std::fs::read_to_string(&report)
        .unwrap_or_else(|_| panic!("no report: {}", String::from_utf8_lossy(&output.stderr)));
    assert!(
        seen.contains("ANCESTOR ") && seen.contains("fds.txt"),
        "vacuity guard: {seen}"
    );
    assert!(
        !seen.contains(pipe.to_str().unwrap()),
        "the pipe is still open: {seen}"
    );
    assert!(!seen.contains("AH_LAUNCH_SECRETS_FD"), "{seen}");
}
