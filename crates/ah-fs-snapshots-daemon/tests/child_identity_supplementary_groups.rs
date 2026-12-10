// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ChildIdentity`, the privilege drop that every daemon path starting a child
//! as another identity goes through, gives the child the target's
//! supplementary groups and none of the daemon's
//! (`specs/Sandboxing/Privileged-Daemon.md` § "3. Fork and pre-exec setup").
//! Those paths are the macOS sandbox launch with and without chroot, whose
//! `pre_exec` closures compile only on macOS, `RunElevated` (also tested end
//! to end, in `run_elevated_supplementary_groups.rs`) and the FUSE host.
//!
//! This test process holds two supplementary groups that no account is a
//! member of (`support::hold_foreign_groups`), as a root daemon holds root's.
//! Each test starts `/bin/sh` with `ChildIdentity::apply` as its `pre_exec`
//! step, the way those paths do, and the shell prints its credentials from
//! `/proc/self/status`.
//!
//! Root and Linux only, like the support module.

#![cfg(target_os = "linux")]

#[path = "support/supplementary_groups.rs"]
mod support;

use std::collections::BTreeSet;
use std::os::unix::process::CommandExt as _;
use std::process::{Command, Stdio};

use ah_fs_snapshots_daemon::privilege_drop::ChildIdentity;
use ah_process_output::ReliableOutput as _;
use support::TestLog;

/// A command running the credentials probe that takes `identity` before it
/// execs, as the daemon's privilege-drop paths do.
fn probe_command(identity: ChildIdentity) -> Command {
    let argv = support::probe_argv();
    let mut command = Command::new(&argv[0]);
    command
        .args(&argv[1..])
        .current_dir("/")
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null());
    // SAFETY: `apply` makes only the setgroups, setgid and setuid system
    // calls and allocates nothing, so it may run between fork and exec.
    unsafe {
        command.pre_exec(move || identity.apply().map_err(std::io::Error::from));
    }
    command
}

/// Runs the probe as `identity` and returns what it printed.
fn probe(identity: ChildIdentity, log: &mut TestLog) -> String {
    let output = probe_command(identity)
        .reliable_output()
        .unwrap_or_else(|err| panic!("the probe must start: {err}; {}", log.locator()));
    log.line(format!(
        "probe exited {:?}; stderr {:?}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    ));
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A child dropped to an account gets the groups `initgroups(3)` gives it,
/// resolved in the parent, and none of the parent's.
#[test]
fn a_child_dropped_to_a_user_takes_its_groups_not_the_daemons() {
    const TEST: &str = "a_child_dropped_to_a_user_takes_its_groups_not_the_daemons";
    if !support::running_as_root(TEST) {
        return;
    }
    let Some(target) = support::target_user() else {
        support::skip(TEST, "/etc/passwd lists no non-root account");
        return;
    };
    let foreign = support::hold_foreign_groups();
    let mut log = TestLog::create(TEST);
    log.line(format!(
        "parent holds {:?}, of which {foreign:?} no account is in; target {target:?}",
        support::own_groups()
    ));

    let identity = ChildIdentity::resolve(target.uid, target.gid).expect("resolve identity");
    log.line(format!("resolved {identity:?}"));
    let resolved: Option<BTreeSet<u32>> =
        identity.supplementary_groups().map(|groups| groups.iter().copied().collect());
    assert_eq!(
        resolved.as_ref(),
        Some(&target.groups),
        "a root daemon resolves the user's groups; {}",
        log.locator()
    );

    let output = probe(identity, &mut log);
    support::assert_child_identity(&output, target.uid, target.gid, &target.groups, &mut log);
}

/// A child dropped to a uid that names no user has no supplementary groups.
#[test]
fn a_child_dropped_to_a_uid_without_a_user_has_no_supplementary_groups() {
    const TEST: &str = "a_child_dropped_to_a_uid_without_a_user_has_no_supplementary_groups";
    if !support::running_as_root(TEST) {
        return;
    }
    let foreign = support::hold_foreign_groups();
    let (uid, gid) = support::identity_without_user();
    let mut log = TestLog::create(TEST);
    log.line(format!(
        "parent holds {:?}, of which {foreign:?} no account is in; target uid={uid} gid={gid} \
         (no user)",
        support::own_groups()
    ));

    let identity = ChildIdentity::resolve(uid, gid).expect("resolve identity");
    log.line(format!("resolved {identity:?}"));
    assert_eq!(
        identity.supplementary_groups(),
        Some(&[][..]),
        "{}",
        log.locator()
    );

    let output = probe(identity, &mut log);
    support::assert_child_identity(&output, uid, gid, &BTreeSet::new(), &mut log);
}

/// When the supplementary groups cannot be replaced the drop stops, and the
/// child never runs: it fails closed rather than exec with the parent's
/// groups. Linux refuses more than `NGROUPS_MAX` (65536) groups with `EINVAL`.
#[test]
fn a_child_whose_groups_cannot_be_set_never_runs() {
    const TEST: &str = "a_child_whose_groups_cannot_be_set_never_runs";
    if !support::running_as_root(TEST) {
        return;
    }
    support::hold_foreign_groups();
    let (uid, gid) = support::identity_without_user();
    let mut log = TestLog::create(TEST);
    let identity = ChildIdentity::with_supplementary_groups(uid, gid, vec![gid; 65_537]);

    let spawned = probe_command(identity).reliable_output();
    log.line(format!(
        "spawn with 65537 supplementary groups: {spawned:?}"
    ));
    let err = spawned
        .err()
        .unwrap_or_else(|| panic!("the child must not run; {}", log.locator()));
    assert_eq!(
        err.raw_os_error(),
        Some(libc::EINVAL),
        "the spawn reports setgroups' errno: {err}; {}",
        log.locator()
    );
}
