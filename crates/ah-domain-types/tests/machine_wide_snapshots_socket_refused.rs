// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The machine-wide snapshots daemon socket is refused on every platform.
//!
//! `ah_domain_types::test_harness::isolated_snapshots_socket` is the single
//! place a test asks "which snapshots daemon may I talk to?", and its one
//! refusal is the machine-wide daemon — the one whose allowlist holds the
//! host's real datasets, `/home` among them
//! (milestone HSL1, `milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org`).
//!
//! The refusal used to be reachable only on Linux, because the directory it
//! compares against was `#[cfg(target_os = "linux")]` (2307a385f): off Linux
//! the crate did not compile at all, and the tempting repairs — answer `false`
//! elsewhere, or `#[cfg]` the check out — would have replaced a build failure
//! with a silently disabled safeguard. This test pins the behaviour rather than
//! the platform, so it runs on macOS and Windows too and fails if the refusal
//! is ever narrowed to one target.
//!
//! Nothing here touches a real daemon, a real dataset or the filesystem: the
//! socket paths are only names, examined by a pure predicate. The only file
//! written is this test's own log.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use ah_domain_types::test_harness::isolated_snapshots_socket;

/// The env var `isolated_snapshots_socket` reads before falling back to the
/// platform default.
const SOCKET_ENV: &str = "AH_FS_SNAPSHOTS_DAEMON_SOCKET";

/// A unique log file for this test (AGENTS.md § Test writing guidelines): the
/// assertions below stay quiet on success and the log carries the detail.
fn log() -> (PathBuf, std::fs::File) {
    let dir =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/test-logs/ah-domain-types");
    std::fs::create_dir_all(&dir).expect("log dir");
    let path = dir.join(format!(
        "machine_wide_snapshots_socket_refused-{}.log",
        std::process::id()
    ));
    let file = std::fs::File::create(&path).expect("log file");
    (path, file)
}

/// Both halves of the contract, in one test because they share one process
/// environment variable: the machine-wide socket is refused, and a socket that
/// is not machine-wide is handed back unchanged.
#[test]
fn the_machine_wide_socket_is_refused_and_a_pinned_one_is_not() {
    let (log_path, mut log_file) = log();

    // Linux's machine-wide socket, and the macOS LaunchDaemon's under both of
    // its spellings (`/var` is a symlink to `/private/var` on macOS).
    for machine_wide in [
        "/run/agentharborfsd/ah-fs-snapshots-daemon",
        "/var/run/agent-harbor/ah-fs-snapshots-daemon",
        "/private/var/run/agent-harbor/ah-fs-snapshots-daemon",
    ] {
        let machine_wide = Path::new(machine_wide);
        // SAFETY-adjacent note: this only mutates this test process's own
        // environment. cargo-nextest runs each test in its own process, and
        // this binary holds a single test, so no other test observes the
        // change.
        std::env::set_var(SOCKET_ENV, machine_wide);
        let refusal = isolated_snapshots_socket();
        let _ = writeln!(log_file, "{} => {refusal:?}", machine_wide.display());
        let error = match refusal {
            Err(error) => error,
            Ok(socket) => panic!(
                "the machine-wide snapshots daemon socket {} must be refused on every platform, \
                 got it back as {}\nlog: {}",
                machine_wide.display(),
                socket.display(),
                log_path.display()
            ),
        };
        assert!(
            error.contains("machine-wide"),
            "the refusal must say what it refused and why: {error}\nlog: {}",
            log_path.display()
        );
        assert!(
            error.contains(SOCKET_ENV),
            "the refusal must name the remedy ({SOCKET_ENV}): {error}\nlog: {}",
            log_path.display()
        );
    }

    // A socket a test pinned itself (a per-user runtime dir, or this
    // checkout's own) is returned as-is: the guard refuses one socket, it does
    // not second-guess the rest.
    let pinned = Path::new("/run/user/1000/agentharborfsd/wt/ah-fs-snapshots-daemon");
    std::env::set_var(SOCKET_ENV, pinned);
    let allowed = isolated_snapshots_socket();
    let _ = writeln!(log_file, "{} => {allowed:?}", pinned.display());
    match &allowed {
        Ok(socket) => assert_eq!(
            socket.as_path(),
            pinned,
            "a pinned socket must be returned unchanged\nlog: {}",
            log_path.display()
        ),
        Err(error) => panic!(
            "a pinned, non-machine-wide socket must be accepted, got: {error}\nlog: {}",
            log_path.display()
        ),
    }
}
