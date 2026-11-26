// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the tests of the in-place hand-over share
//! (`specs/Daemon-Hot-Upgrades.md` § "In-place hand-over (macOS)", operator
//! decision 2026-11-20): an app bundle's daemon binary that a test updates in
//! place, the public macOS activation that hands the daemon over to it, and the
//! identity the daemon publishes after the exec.
//!
//! The daemon of such a test runs from
//! `<root>/Agent Harbor.app/Contents/Resources/cli/ah`, a copy of this build's
//! `ah`. An app update replaces that file (a new file renamed over the path),
//! which is what [`update_bundle_in_place`] does; the activation then names
//! the bundle's binary, and the daemon execs it in place under its own pid.
//! Nothing here runs `launchctl`.

#![allow(dead_code)]

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;

/// The daemon binary of an app bundle installed under `root`.
pub fn bundle_daemon_bin(root: &Path) -> PathBuf {
    root.join("Agent Harbor.app/Contents/Resources/cli/ah")
}

/// Install this build's `ah` as the bundle's daemon binary at `bundle_bin`: a
/// new file renamed over the path, as an app update replaces it (so the file
/// identity changes, which is what makes it a new build to the activation).
pub fn update_bundle_in_place(bundle_bin: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let ah = assert_cmd::cargo::cargo_bin!("ah");
    std::fs::create_dir_all(bundle_bin.parent().expect("parent")).expect("bundle");
    let staging = bundle_bin.with_file_name("ah.staging");
    std::fs::copy(ah, &staging).expect("copy ah into the bundle");
    std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::fs::rename(&staging, bundle_bin).expect("install into the bundle");
}

/// The arguments of the public macOS activation of the bundle's binary
/// (`ah server activate-installed-version`), which starts no process and asks
/// the daemon of `pid_file` to exec `daemon_bin` in place.
pub fn activation_args(
    daemon_bin: &Path,
    installed_dir: &Path,
    activation_store: &Path,
    pid_file: &Path,
) -> Vec<OsString> {
    let mut args: Vec<OsString> = [
        "server",
        "activate-installed-version",
        "--storage-mode",
        "external-immutable",
        "--runtime-channel",
        "test",
    ]
    .into_iter()
    .map(OsString::from)
    .collect();
    for (flag, value) in [
        ("--installed-version-dir", installed_dir),
        ("--daemon-bin", daemon_bin),
        ("--activation-store", activation_store),
        ("--pid-file", pid_file),
    ] {
        args.push(flag.into());
        args.push(value.as_os_str().to_os_string());
    }
    args
}

/// [`activation_args`] for the bundle's own daemon binary, the activation of
/// an app update (the installed version is the bundle's `cli` directory).
pub fn bundle_activation_args(
    bundle_bin: &Path,
    activation_store: &Path,
    pid_file: &Path,
) -> Vec<OsString> {
    activation_args(
        bundle_bin,
        bundle_bin.parent().expect("the bundle's cli directory"),
        activation_store,
        pid_file,
    )
}

/// Run a freshly copied `ah` once (`--version`), waiting as long as it takes
/// (up to 5 minutes): a loaded macOS host can take more than a minute to
/// start a new binary the first time (its first-launch assessment), longer
/// than the 15 s the activation gives the target's `--version`.
pub fn warm(path: &Path) {
    let mut child = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap_or_else(|error| panic!("start {}: {error}", path.display()));
    let deadline = Instant::now() + Duration::from_secs(300);
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                assert!(status.success(), "{} --version: {status}", path.display());
                return;
            }
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(100)),
            _ => {
                let _ = child.kill();
                panic!(
                    "{} --version did not finish within 5 minutes",
                    path.display()
                );
            }
        }
    }
}

/// The executable a daemon's PID file identifies it by (`AH_BIN`, else its
/// running executable): the program the sessions it starts run. The identity
/// holds the canonical path (`/tmp` is `/private/tmp` on macOS).
pub fn identity_executable(pf: &DaemonPidFile) -> PathBuf {
    ah_server::current_build::payload_identity_executable(&pf.version)
        .unwrap_or_else(|| panic!("no executable in the identity {:?}", pf.version))
}

/// `path`, canonical (as identities record it), or as given when it is gone.
pub fn canonical(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// Whether `pf` is the PID file the image exec'd in place from the bundle
/// republished: the same pid as `before`, a new start time, and the bundle's
/// binary as its identity.
pub fn republished_by_the_bundle_image(
    pf: &DaemonPidFile,
    before: &DaemonPidFile,
    bundle_bin: &Path,
) -> bool {
    pf.pid == before.pid
        && pf.started_at != before.started_at
        && ah_server::current_build::payload_identity_executable(&pf.version)
            .is_some_and(|exe| canonical(&exe) == canonical(bundle_bin))
}
