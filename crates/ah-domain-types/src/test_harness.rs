// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The guard that keeps a test run away from real ZFS datasets.
//!
//! A test that launches an agent through `ah`, or drives a session whose hooks
//! take snapshots, issues ZFS mutations from a child process the test does not
//! inspect. Without a pinned daemon socket, such a child resolves the
//! machine-wide snapshots daemon (Linux `/run/agentharborfsd/…`, macOS
//! `/var/run/agent-harbor/…`), whose allowlist contains the host's real
//! datasets — the user's home among them. On a fleet
//! host thousands of retained snapshots of `/home` accumulated that way
//! (milestone HSL1, `milestones/2026-11-02-Host-Home-Snapshot-Leak.milestones.org`).
//!
//! The rule (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Tests never
//! reach a real dataset"): a process running **under the test harness** may
//! mutate ZFS only
//!
//! - on a dataset of the ZFS test pool (a dataset path with an `AH_test_zfs`
//!   component, or the dataset named by `AH_ZFS_TEST_DATASET` and its
//!   descendants), and
//! - never through the machine-wide snapshots daemon socket.
//!
//! Everything else fails loudly, **before** any request reaches a daemon or a
//! `zfs` command runs. The check is a pure function of the environment, so the
//! client layer (`ah_fs_snapshots_daemon::client::DaemonClient`) and the direct
//! `zfs` paths (`ah gc zfs-snapshots`'s fallback) share it.
//!
//! "Under the test harness" is decided by the environment a test process and
//! every child it does not explicitly scrub inherit: cargo-nextest sets
//! `NEXTEST` (alongside `NEXTEST_RUN_ID`) in every test process, and
//! `AH_TEST_HARNESS` is the explicit marker the repository's test recipes and
//! non-Rust harnesses export. A test that clears its child's environment
//! (`Command::env_clear`) also clears these markers; such a test must pin the
//! daemon socket and dataset itself.

use std::path::Path;

// The machine-wide socket is recognised by the one predicate the snapshots
// daemon's dev-mode default also asks: Linux's `/run/agentharborfsd/…` and the
// macOS LaunchDaemon's `/var/run/agent-harbor/…`, whose daemons serve the
// host's real datasets.
use crate::workspace::is_system_wide_snapshots_socket;

/// Set by cargo-nextest in every test process (and inherited by children).
pub const NEXTEST_ENV: &str = "NEXTEST";
/// The explicit "this process runs under an Agent Harbor test harness" marker.
/// Exported by `scripts/run-test-suite.sh` and by non-Rust harnesses.
pub const AH_TEST_HARNESS_ENV: &str = "AH_TEST_HARNESS";
/// Names the ZFS test dataset when it is not `<pool>/AH_test_zfs/test_dataset`.
pub const AH_ZFS_TEST_DATASET_ENV: &str = "AH_ZFS_TEST_DATASET";
/// The ZFS test pool's name (`specs/Test-Filesystem.md`). It may be a pool of
/// its own or a dataset below an existing pool, so it is matched as a path
/// component.
pub const ZFS_TEST_POOL_COMPONENT: &str = "AH_test_zfs";

/// Whether this process runs under a test harness, read from the process
/// environment.
pub fn under_test_harness() -> bool {
    under_test_harness_with(|name| std::env::var_os(name))
}

/// [`under_test_harness`] with an injected environment lookup.
pub fn under_test_harness_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    let set = |name: &str| env(name).is_some_and(|value| !value.is_empty() && value != "0");
    set(NEXTEST_ENV) || set(AH_TEST_HARNESS_ENV)
}

/// The test-suite run identity `scripts/run-test-suite.sh` exports.
pub const TEST_SUITE_RUN_ID_ENV: &str = "AH_TEST_SUITE_RUN_ID";

/// Whether a process runs under a test harness or a test-suite run: the
/// markers of [`under_test_harness_with`] (`NEXTEST`, `AH_TEST_HARNESS`) or a
/// non-empty `AH_TEST_SUITE_RUN_ID`.
///
/// This is the predicate that decides whether a daemon refuses the user's own
/// state (`ah_server::primary_state_guard`) and whether a local task window
/// gets the task manager's own `HOME` instead of the real user's
/// (`ah_core::local_task_manager`), so the window is given a test's home
/// exactly when a daemon started from it would refuse the real one
/// (`specs/Auto-Daemonization.md` § "Test-run binding").
pub fn under_test_run_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> bool {
    under_test_harness_with(&env)
        || env(TEST_SUITE_RUN_ID_ENV).is_some_and(|value| !value.is_empty())
}

/// Whether `path` looks like a test executable cargo built: a file directly in
/// a `deps` directory whose stem ends in cargo's `-<16 hex digits>` metadata
/// hash (`target/debug/deps/onboard_modes_m6-0123456789abcdef`, with `.exe` on
/// Windows).
///
/// This is the signal that survives a plain `cargo test`, which sets none of
/// the environment markers [`under_test_harness_with`] reads. Production
/// binaries never live there: `cargo build`/`cargo run` place them one level
/// up (`target/debug/ah`) and an installed `ah` lives in a `bin` directory.
/// Cargo's layout: <https://doc.rust-lang.org/cargo/reference/build-cache.html>.
pub fn is_cargo_test_executable(path: &Path) -> bool {
    let in_deps = path.parent().and_then(Path::file_name).is_some_and(|dir| dir == "deps");
    let hashed_stem = path.file_stem().and_then(|stem| stem.to_str()).is_some_and(|stem| {
        stem.rsplit_once('-').is_some_and(|(name, hash)| {
            !name.is_empty() && hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit())
        })
    });
    in_deps && hashed_stem
}

/// Whether this process is a test: it runs under a test harness
/// ([`under_test_harness`]) or is itself a cargo test executable
/// ([`is_cargo_test_executable`]).
///
/// Guards that must keep a test away from the developer's real per-user
/// state (the login registration, the user configuration file) ask this
/// rather than [`under_test_harness`] alone, so a test run through plain
/// `cargo test` is caught too.
pub fn under_test_process() -> bool {
    under_test_process_with(
        |name| std::env::var_os(name),
        std::env::current_exe().ok().as_deref(),
    )
}

/// [`under_test_process`] with an injected environment lookup and executable
/// path.
pub fn under_test_process_with(
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
    current_exe: Option<&Path>,
) -> bool {
    under_test_harness_with(env) || current_exe.is_some_and(is_cargo_test_executable)
}

/// Whether `name` (a dataset, `dataset@snapshot` or `dataset#bookmark`) is a
/// dataset of the ZFS test pool, given the `AH_ZFS_TEST_DATASET` override.
pub fn is_test_zfs_dataset(name: &str, test_dataset_override: Option<&str>) -> bool {
    let dataset = name.split(['@', '#']).next().unwrap_or_default().trim();
    if dataset.is_empty() {
        return false;
    }
    if dataset.split('/').any(|component| component == ZFS_TEST_POOL_COMPONENT) {
        return true;
    }
    test_dataset_override
        .map(str::trim)
        .filter(|root| !root.is_empty())
        .is_some_and(|root| {
            dataset == root
                || dataset.strip_prefix(root).is_some_and(|rest| {
                    // A sibling clone (`<root>-ah_clone_x`) is part of the test
                    // dataset's family; a different dataset that merely shares
                    // a prefix (`<root>2`) is not.
                    rest.starts_with('/') || rest.starts_with("-ah_")
                })
        })
}

/// Whether a **host-wide periodic ZFS pass** whose on/off switch is the
/// environment variable `switch` may run in this process.
///
/// Two passes of the `ah` daemon read every dataset and snapshot on the host:
/// the leak GC (`AH_LEAK_GC_ENABLED`: a host-wide `zfs get -s local` and
/// `zfs list` every ten minutes) and the local resource reconciler's ZFS
/// inventory (`AH_FS_RECONCILE_ENABLED`: a host-wide `zfs list` plus two
/// `zfs get` per Agent Harbor object every five minutes). Both are on by
/// default, which is right for the user's own daemon and wrong for the daemon
/// of a test: a test daemon that outlived its test polled the host's ZFS for
/// as long as it lived, and 133 of them on one host piled up 601 `zfs`
/// processes in uninterruptible sleep until the OOM killer took the user's
/// session (`specs/FS-Snapshots/FS-Snapshots-Overview.md` § "Tests never
/// reach a real dataset").
///
/// So: outside a test harness, `true` (the caller's own default applies).
/// Under the test harness ([`under_test_harness_with`]), `true` only when the
/// test turned the pass on **explicitly** (`switch` set to `1`, `true`, `yes`
/// or `on`); unset, or any other value, keeps it off.
pub fn host_wide_zfs_pass_allowed_with(
    switch: &str,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> bool {
    if !under_test_harness_with(&env) {
        return true;
    }
    env(switch).is_some_and(|value| {
        matches!(
            value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    })
}

/// [`host_wide_zfs_pass_allowed_with`] read from the process environment.
pub fn host_wide_zfs_pass_allowed(switch: &str) -> bool {
    host_wide_zfs_pass_allowed_with(switch, |name| std::env::var_os(name))
}

/// The snapshots daemon socket a test may use: `AH_FS_SNAPSHOTS_DAEMON_SOCKET`
/// when set, otherwise the default resolution (the checkout's own socket in dev
/// mode). The machine-wide socket is refused with an actionable message: its
/// daemon would snapshot the host's datasets, `/home` among them.
///
/// Tests that drive real ZFS pin the result into every child they start
/// (`AH_FS_SNAPSHOTS_DAEMON_SOCKET`), so no child resolves a socket of its own.
pub fn isolated_snapshots_socket() -> Result<std::path::PathBuf, String> {
    let socket = std::env::var_os("AH_FS_SNAPSHOTS_DAEMON_SOCKET")
        .filter(|socket| !socket.is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(crate::workspace::get_default_socket_path);
    if is_system_wide_snapshots_socket(&socket) {
        return Err(format!(
            "refusing to run: the snapshot daemon socket {} is the machine-wide one; run the test \
             through a test entry point (`just test-*`, `cargo nextest run`), which selects \
             this checkout's test daemon (AH_DEV_MODE=1), or set AH_FS_SNAPSHOTS_DAEMON_SOCKET \
             to it",
            socket.display()
        ));
    }
    Ok(socket)
}

/// Refuse a ZFS mutation a test process must not perform. `targets` are the
/// ZFS names the mutation acts on; `socket` is the daemon socket it would be
/// sent to (`None` for a direct `zfs` command). Returns the refusal message, or
/// `Ok(())` when the process is not under a test harness or the mutation stays
/// inside the test pool through a non-machine-wide daemon.
pub fn check_zfs_mutation_under_test(
    operation: &str,
    targets: &[&str],
    socket: Option<&Path>,
) -> Result<(), String> {
    check_zfs_mutation_under_test_with(operation, targets, socket, |name| std::env::var_os(name))
}

/// [`check_zfs_mutation_under_test`] with an injected environment lookup.
pub fn check_zfs_mutation_under_test_with(
    operation: &str,
    targets: &[&str],
    socket: Option<&Path>,
    env: impl Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<(), String> {
    if !under_test_harness_with(&env) {
        return Ok(());
    }
    if let Some(socket) = socket.filter(|socket| is_system_wide_snapshots_socket(socket)) {
        return Err(format!(
            "refusing ZFS {operation} of {} under the test harness: the snapshots daemon socket \
             {} is the machine-wide one, whose daemon serves this host's real datasets. Run the \
             test through a test entry point (`just test-*`, `cargo nextest run`), which \
             selects this checkout's test daemon (AH_DEV_MODE=1), or point \
             AH_FS_SNAPSHOTS_DAEMON_SOCKET at this checkout's test daemon",
            targets.join(", "),
            socket.display()
        ));
    }
    let override_dataset = env(AH_ZFS_TEST_DATASET_ENV).map(|v| v.to_string_lossy().into_owned());
    if let Some(outside) = targets
        .iter()
        .find(|target| !is_test_zfs_dataset(target, override_dataset.as_deref()))
    {
        return Err(format!(
            "refusing ZFS {operation} of '{outside}' under the test harness: it is not a dataset \
             of the ZFS test pool ({ZFS_TEST_POOL_COMPONENT}, or {AH_ZFS_TEST_DATASET_ENV}). A \
             test must create its snapshots and clones on the test pool only \
             (specs/Test-Filesystem.md)"
        ));
    }
    Ok(())
}

/// Lets one test reach the real OS keyring under a test run (`1`, `true`,
/// `yes` or `on`). Only a test that exercises the keyring backend itself sets
/// it, on its own process; no harness exports it.
pub const AH_TEST_OS_KEYRING_ENV: &str = "AH_TEST_OS_KEYRING";
/// Set to `1` by a harness that gave the process a private OS store (a macOS
/// login Keychain in the test's own `HOME`, or a Secret Service on a private
/// session bus): that store is the test's, not the developer's, so the
/// keyring is not refused (`ah_local_db::TEST_ISOLATED_OS_STORE_ENV`).
pub const AH_TEST_ISOLATED_OS_STORE_ENV: &str = "AH_TEST_ISOLATED_OS_STORE";

/// Why this process must not touch the OS keyring (the macOS Keychain, the
/// Windows Credential Manager, the Linux Secret Service), or `None` when it may.
///
/// Under a test run ([`under_test_run_with`]) the keyring is the developer's
/// own: a test that reads it takes a real credential, and one that writes it
/// leaves entries behind in the user's login keychain. Code that keeps a
/// secret then uses its file store under the test's `AH_HOME`; code that has
/// no such store fails with this message instead of reaching the keyring
/// (`specs/Credentials-Management.md` §"Under a test run"). A test that
/// exercises a keyring backend opts in with [`AH_TEST_OS_KEYRING_ENV`]; a
/// harness that gave the process a private store says so with
/// [`AH_TEST_ISOLATED_OS_STORE_ENV`].
///
/// `ah-vault` keeps a copy of this predicate (`ah_vault::unlock::
/// os_keyring_refusal_with`) because it cannot depend on this crate; a test in
/// `ah-local-db` holds the two equal.
pub fn os_keyring_refusal_with(env: impl Fn(&str) -> Option<std::ffi::OsString>) -> Option<String> {
    if !under_test_run_with(&env) {
        return None;
    }
    let opted_in = env(AH_TEST_OS_KEYRING_ENV).is_some_and(|value| {
        matches!(
            value.to_string_lossy().trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    }) || env(AH_TEST_ISOLATED_OS_STORE_ENV).is_some_and(|value| value == "1");
    (!opted_in).then(|| {
        format!(
            "refused under a test run: the OS keyring is the developer's own; use the file store \
             under AH_HOME, or set {AH_TEST_OS_KEYRING_ENV}=1 in a test that exercises the keyring"
        )
    })
}

/// [`os_keyring_refusal_with`] read from the process environment.
pub fn os_keyring_refusal() -> Option<String> {
    os_keyring_refusal_with(|name| std::env::var_os(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::ffi::OsString;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> {
        let map: HashMap<String, OsString> =
            pairs.iter().map(|(k, v)| (k.to_string(), OsString::from(v))).collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn harness_markers_are_nextest_and_the_explicit_marker() {
        assert!(under_test_harness_with(env(&[("NEXTEST", "1")])));
        assert!(under_test_harness_with(env(&[("AH_TEST_HARNESS", "1")])));
        assert!(!under_test_harness_with(env(&[("AH_TEST_HARNESS", "0")])));
        assert!(!under_test_harness_with(env(&[])));
    }

    #[test]
    fn any_harness_marker_or_a_run_id_is_a_test_run() {
        assert!(!under_test_run_with(env(&[])));
        assert!(under_test_run_with(env(&[("NEXTEST", "1")])));
        assert!(under_test_run_with(env(&[("AH_TEST_HARNESS", "1")])));
        assert!(under_test_run_with(env(&[(TEST_SUITE_RUN_ID_ENV, "abc")])));
        assert!(!under_test_run_with(env(&[(TEST_SUITE_RUN_ID_ENV, "")])));
    }

    /// A cargo-built test executable is recognised by its location and hash
    /// suffix; the binaries a user runs are not.
    #[test]
    fn cargo_test_executables_are_recognised_by_layout() {
        for test_binary in [
            "/w/target/debug/deps/onboard_modes_m6-0123456789abcdef",
            "/w/target/release/deps/ah_core-fedcba9876543210",
            "C:/w/target/debug/deps/resident_autostart-0123456789abcdef.exe",
        ] {
            assert!(
                is_cargo_test_executable(Path::new(test_binary)),
                "{test_binary} is a cargo test executable"
            );
        }
        for user_binary in [
            "/w/target/debug/ah",
            "/usr/bin/ah",
            "/nix/store/abc-agent-harbor/bin/ah",
            // A `deps` directory but no cargo hash.
            "/opt/deps/ah",
            // A hash-like suffix outside `deps`.
            "/w/target/debug/ah-0123456789abcdef",
            // Wrong hash length or alphabet.
            "/w/target/debug/deps/ah-0123456789abcde",
            "/w/target/debug/deps/ah-0123456789abcdeg",
            "/w/target/debug/deps/-0123456789abcdef",
        ] {
            assert!(
                !is_cargo_test_executable(Path::new(user_binary)),
                "{user_binary} is not a cargo test executable"
            );
        }
    }

    #[test]
    fn a_test_process_is_one_under_the_harness_or_a_cargo_test_executable() {
        let user_binary = Path::new("/usr/bin/ah");
        let test_binary = Path::new("/w/target/debug/deps/x-0123456789abcdef");
        assert!(!under_test_process_with(env(&[]), Some(user_binary)));
        assert!(!under_test_process_with(env(&[]), None));
        assert!(under_test_process_with(env(&[]), Some(test_binary)));
        assert!(under_test_process_with(
            env(&[("NEXTEST", "1")]),
            Some(user_binary)
        ));
        assert!(under_test_process_with(
            env(&[("AH_TEST_HARNESS", "1")]),
            None
        ));
    }

    /// A test daemon runs no host-wide ZFS pass unless its test asks for one;
    /// a daemon outside the harness keeps its own default.
    #[test]
    fn host_wide_zfs_passes_are_off_under_the_harness_unless_turned_on() {
        const SWITCH: &str = "AH_LEAK_GC_ENABLED";
        assert!(host_wide_zfs_pass_allowed_with(SWITCH, env(&[])));
        assert!(host_wide_zfs_pass_allowed_with(
            SWITCH,
            env(&[(SWITCH, "0")])
        ));
        for marker in ["NEXTEST", "AH_TEST_HARNESS"] {
            assert!(!host_wide_zfs_pass_allowed_with(
                SWITCH,
                env(&[(marker, "1")])
            ));
            for off in ["0", "", "off", "maybe"] {
                assert!(
                    !host_wide_zfs_pass_allowed_with(SWITCH, env(&[(marker, "1"), (SWITCH, off)])),
                    "{marker} with {SWITCH}={off:?}"
                );
            }
            for on in ["1", "true", "YES", " on "] {
                assert!(
                    host_wide_zfs_pass_allowed_with(SWITCH, env(&[(marker, "1"), (SWITCH, on)])),
                    "{marker} with {SWITCH}={on:?}"
                );
            }
        }
    }

    #[test]
    fn test_pool_membership_is_by_path_component_or_override() {
        assert!(is_test_zfs_dataset("AH_test_zfs/test_dataset", None));
        assert!(is_test_zfs_dataset(
            "zfs_root/AH_test_zfs/test_dataset@ah_snapshot_x",
            None
        ));
        assert!(is_test_zfs_dataset(
            "zfs_root/AH_test_zfs/test_dataset-ah_clone_x",
            None
        ));
        assert!(!is_test_zfs_dataset("zfs_root/root/home", None));
        assert!(!is_test_zfs_dataset(
            "zfs_root/root/home@ah_snapshot_retained-snapshot-x",
            None
        ));
        assert!(!is_test_zfs_dataset("rpool/AH_test_zfsX/data", None));
        assert!(is_test_zfs_dataset("tank/ci/ds/child", Some("tank/ci/ds")));
        assert!(is_test_zfs_dataset(
            "tank/ci/ds-ah_branch_b",
            Some("tank/ci/ds")
        ));
        assert!(!is_test_zfs_dataset("tank/ci/ds2", Some("tank/ci/ds")));
        assert!(!is_test_zfs_dataset("", None));
    }

    /// The refusal is decided from the names alone: a test process asking to
    /// snapshot the host's home dataset is refused, through any socket.
    #[test]
    fn a_test_process_cannot_mutate_a_dataset_outside_the_test_pool() {
        let under_test = env(&[("NEXTEST", "1")]);
        let error = check_zfs_mutation_under_test_with(
            "snapshot",
            &["zfs_root/root/home@ah_snapshot_x"],
            Some(Path::new(
                "/run/user/1000/agentharborfsd/wt/ah-fs-snapshots-daemon",
            )),
            &under_test,
        )
        .expect_err("a home snapshot from a test must be refused");
        assert!(
            error.contains("zfs_root/root/home@ah_snapshot_x"),
            "{error}"
        );
        assert!(
            error.contains("not a dataset of the ZFS test pool"),
            "{error}"
        );

        let error = check_zfs_mutation_under_test_with(
            "snapshot",
            &["zfs_root/AH_test_zfs/test_dataset@ah_snapshot_x"],
            Some(Path::new("/run/agentharborfsd/ah-fs-snapshots-daemon")),
            &under_test,
        )
        .expect_err("the machine-wide socket must be refused under test");
        assert!(error.contains("machine-wide"), "{error}");

        check_zfs_mutation_under_test_with(
            "snapshot",
            &["zfs_root/AH_test_zfs/test_dataset@ah_snapshot_x"],
            Some(Path::new(
                "/run/user/1000/agentharborfsd/wt/ah-fs-snapshots-daemon",
            )),
            &under_test,
        )
        .expect("a test-pool snapshot through a checkout daemon is allowed");
    }

    /// The machine-wide socket is recognised as machine-wide on *every*
    /// platform, not only on the one that resolves it.
    ///
    /// Regression (the break came from 2307a385f): the directory constant was
    /// `#[cfg(target_os = "linux")]`, so this predicate — and with it the whole
    /// crate — did not compile off Linux. The repair had to be the constant and
    /// not the predicate: answering `false` on macOS, or `#[cfg]`-ing the check
    /// out, would make the refusal in [`isolated_snapshots_socket`] and
    /// [`check_zfs_mutation_under_test`] silently disappear on the platform
    /// where it was never exercised — fail-open in the one place whose job is
    /// to keep a test away from a daemon that snapshots the host's `/home`.
    /// So this test asserts the answer, not the platform, and it runs
    /// everywhere.
    #[test]
    fn the_machine_wide_socket_is_recognised_on_every_platform() {
        for machine_wide in [
            "/run/agentharborfsd",
            "/run/agentharborfsd/ah-fs-snapshots-daemon",
            "/run/agentharborfsd/wt/ah-fs-snapshots-daemon",
            // The macOS LaunchDaemon's socket, under both spellings: `/var` is
            // a symlink to `/private/var` there, and `starts_with` compares
            // components, so each spelling must be named.
            "/var/run/agent-harbor",
            "/var/run/agent-harbor/ah-fs-snapshots-daemon",
            "/private/var/run/agent-harbor/ah-fs-snapshots-daemon",
            // Linux's socket through the `/var/run` -> `/run` compatibility
            // symlink.
            "/var/run/agentharborfsd/ah-fs-snapshots-daemon",
        ] {
            assert!(
                is_system_wide_snapshots_socket(Path::new(machine_wide)),
                "{machine_wide} is the machine-wide daemon's socket on every platform"
            );
        }
        for other in [
            // A daemon the user started: per-user runtime dir, never /run.
            "/run/user/1000/agentharborfsd/wt/ah-fs-snapshots-daemon",
            // A different directory that merely shares a name prefix: the
            // predicate matches whole path components, not bytes.
            "/run/agentharborfsd-other/ah-fs-snapshots-daemon",
            // The enrollment daemon's directory, which is deliberately not it.
            "/run/agent-harbor/ah-fs-snapshots-daemon",
            // This checkout's dev-mode socket on macOS.
            "/Users/dev/Library/Caches/agent-harbor/run/wt/ah-fs-snapshots-daemon",
            // Name-prefix neighbours of the macOS directory, both spellings.
            "/var/run/agent-harbor-other/ah-fs-snapshots-daemon",
            "/private/var/run/agent-harbor-other/ah-fs-snapshots-daemon",
            // The bare `/var/run` and `/private/var/run` are not the socket's
            // directory.
            "/var/run/ah-fs-snapshots-daemon",
            "/private/var/run/ah-fs-snapshots-daemon",
        ] {
            assert!(
                !is_system_wide_snapshots_socket(Path::new(other)),
                "{other} is not the machine-wide daemon's socket"
            );
        }
    }

    /// The refusal that predicate feeds is likewise platform-independent: a
    /// test-pool dataset through a machine-wide socket — Linux's, or macOS's
    /// under either spelling — is refused on every platform.
    ///
    /// Regression (issue `2026-11-02-the-machine-wide-snapshots-socket-refusal-knows-only-linuxs-socket-so-macos-production-socket-is-handed-over-unrefused`):
    /// the predicate knew only `/run/agentharborfsd`, so the macOS
    /// LaunchDaemon's socket was handed over unrefused.
    #[test]
    fn the_machine_wide_socket_refusal_is_platform_independent() {
        for machine_wide in [
            "/run/agentharborfsd/ah-fs-snapshots-daemon",
            "/var/run/agent-harbor/ah-fs-snapshots-daemon",
            "/private/var/run/agent-harbor/ah-fs-snapshots-daemon",
        ] {
            let error = check_zfs_mutation_under_test_with(
                "snapshot",
                &["zfs_root/AH_test_zfs/test_dataset@ah_snapshot_x"],
                Some(Path::new(machine_wide)),
                env(&[("NEXTEST", "1")]),
            )
            .expect_err("a machine-wide socket must be refused on every platform");
            assert!(error.contains("machine-wide"), "{machine_wide}: {error}");
            assert!(error.contains(machine_wide), "{machine_wide}: {error}");
        }
    }

    #[test]
    fn production_processes_are_not_restricted() {
        check_zfs_mutation_under_test_with(
            "snapshot",
            &["zfs_root/root/home@ah_snapshot_x"],
            Some(Path::new("/run/agentharborfsd/ah-fs-snapshots-daemon")),
            env(&[]),
        )
        .expect("outside a test harness the guard does not apply");
    }

    /// Under a test run the keyring is refused, naming the file store and the
    /// opt-in; the opt-in lifts it; production never refuses.
    #[test]
    fn the_os_keyring_is_refused_under_a_test_run_unless_opted_in() {
        for markers in [
            &[("NEXTEST", "1")][..],
            &[("AH_TEST_HARNESS", "1")][..],
            &[("AH_TEST_SUITE_RUN_ID", "abc")][..],
            &[("NEXTEST", "1"), ("AH_TEST_OS_KEYRING", "0")][..],
        ] {
            let refusal = os_keyring_refusal_with(env(markers)).expect("refused");
            assert!(
                refusal.contains("AH_HOME") && refusal.contains(AH_TEST_OS_KEYRING_ENV),
                "{refusal}"
            );
        }
        for value in ["1", "true", "YES", " on "] {
            assert_eq!(
                os_keyring_refusal_with(env(&[("NEXTEST", "1"), ("AH_TEST_OS_KEYRING", value)])),
                None,
                "{value}"
            );
        }
        assert_eq!(
            os_keyring_refusal_with(env(&[("NEXTEST", "1"), ("AH_TEST_ISOLATED_OS_STORE", "1")])),
            None,
            "a private store is the test's own"
        );
        assert!(
            os_keyring_refusal_with(env(&[
                ("NEXTEST", "1"),
                ("AH_TEST_ISOLATED_OS_STORE", "yes")
            ]))
            .is_some(),
            "the isolated-store marker is exactly `1`, as ah-local-db reads it"
        );
        assert_eq!(os_keyring_refusal_with(env(&[])), None);
        assert_eq!(
            os_keyring_refusal_with(env(&[("AH_TEST_OS_KEYRING", "1")])),
            None
        );
    }
}
