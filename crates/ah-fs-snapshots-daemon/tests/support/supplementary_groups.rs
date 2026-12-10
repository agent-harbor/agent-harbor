// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared setup for the tests that check a child of the daemon does not keep
//! the daemon's supplementary groups when it drops to another identity
//! (`specs/Sandboxing/Privileged-Daemon.md` § "3. Fork and pre-exec setup").
//!
//! Every test that includes this module is root-only and Linux-only: it gives
//! **this test process** two supplementary groups that no account is a member
//! of ([`hold_foreign_groups`]), standing in for the groups a root daemon holds
//! (on macOS `admin`, `operator`, `tty`; on Linux whatever its parent gave it),
//! and reads a child's credentials from `/proc/self/status`. Supplementary
//! groups belong to the whole process, so each test binary that includes this
//! module holds only tests that want them.
//!
//! The module uses only `libc` and the standard library, so a test file built
//! on it compiles against a daemon that predates the fix (the red run).

#![allow(dead_code)] // each test binary uses a different part of it

use std::collections::BTreeSet;
use std::ffi::{CStr, CString};
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::OnceLock;

/// A shell script that prints the lines of `/proc/self/status` that carry the
/// process's credentials: `Uid:` and `Gid:` (real, effective, saved and
/// filesystem ids) and `Groups:` (the supplementary groups, what
/// `getgroups(2)` returns). It uses only shell builtins, so `/proc/self` is the
/// shell the daemon started, with the credentials the daemon gave it.
pub const PROBE_SCRIPT: &str = "while read -r key value; do \
     case \"$key\" in Uid:|Gid:|Groups:) printf '%s %s\\n' \"$key\" \"$value\";; esac; \
     done < /proc/self/status";

/// The argv that runs [`PROBE_SCRIPT`].
pub fn probe_argv() -> Vec<String> {
    vec![
        "/bin/sh".to_string(),
        "-c".to_string(),
        PROBE_SCRIPT.to_string(),
    ]
}

/// True when this process can give itself supplementary groups and children
/// other identities. Records why the test is skipped otherwise ([`skip`]).
pub fn running_as_root(test: &str) -> bool {
    // SAFETY: geteuid(2) has no preconditions and cannot fail.
    if unsafe { libc::geteuid() } == 0 {
        return true;
    }
    skip(
        test,
        "needs root, to hold supplementary groups and to start a child as another user",
    );
    false
}

/// Records in the test's own log why it is skipped. Nothing goes to the
/// console: the workspace's `clippy.toml` refuses `eprintln!`
/// (`specs/Logging-Guidelines.md`), and the test harness would hide it in a
/// passing test anyway.
pub fn skip(test: &str, reason: &str) {
    TestLog::create(test).line(format!("skipped: {reason}"));
}

/// A per-test log file under `target/test-logs/ah-fs-snapshots-daemon/`.
pub struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    pub fn create(test: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-fs-snapshots-daemon");
        std::fs::create_dir_all(&dir).expect("create test log directory");
        let path = dir.join(format!("{test}-{}.log", std::process::id()));
        let file = std::fs::File::create(&path).expect("create test log");
        Self { path, file }
    }

    pub fn line(&mut self, text: impl AsRef<str>) {
        let _ = writeln!(self.file, "{}", text.as_ref());
        let _ = self.file.flush();
    }

    /// The log's path and size, for an assertion message.
    pub fn locator(&self) -> String {
        let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.path.display())
    }
}

/// This process's supplementary groups (`getgroups(2)`).
pub fn own_groups() -> Vec<libc::gid_t> {
    // SAFETY: a zero-sized query writes nothing and returns the count.
    let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
    assert!(count >= 0, "getgroups: {}", std::io::Error::last_os_error());
    let mut groups = vec![0 as libc::gid_t; count as usize];
    // SAFETY: `groups` has room for `count` entries.
    let filled = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
    assert!(
        filled >= 0,
        "getgroups: {}",
        std::io::Error::last_os_error()
    );
    groups.truncate(filled as usize);
    groups
}

fn group_exists(gid: libc::gid_t) -> bool {
    // SAFETY: getgrgid(3) reads the group database; the result is only
    // compared with null. The tests that call it run their lookups once
    // (inside `OnceLock` initialisers), so the static buffer is not shared.
    !unsafe { libc::getgrgid(gid) }.is_null()
}

fn user_exists(uid: libc::uid_t) -> bool {
    // SAFETY: as in `group_exists`.
    !unsafe { libc::getpwuid(uid) }.is_null()
}

/// The first id at or above `start` that `taken` does not claim.
fn first_free(start: u32, taken: impl Fn(u32) -> bool) -> u32 {
    (start..start + 10_000)
        .find(|&id| !taken(id))
        .expect("a free id among 10000 candidates")
}

/// Two gids that name no group, so no account is a member of them.
pub fn foreign_groups() -> [libc::gid_t; 2] {
    static FOREIGN: OnceLock<[libc::gid_t; 2]> = OnceLock::new();
    *FOREIGN.get_or_init(|| {
        let first = first_free(3_141_000, group_exists);
        let second = first_free(first + 1, group_exists);
        [first, second]
    })
}

/// Gives this process [`foreign_groups`] on top of the supplementary groups
/// it has, once, and returns them. Every child this process starts from now on
/// inherits them unless the code that starts it replaces them.
pub fn hold_foreign_groups() -> [libc::gid_t; 2] {
    static HELD: OnceLock<[libc::gid_t; 2]> = OnceLock::new();
    *HELD.get_or_init(|| {
        let foreign = foreign_groups();
        let mut groups = own_groups();
        groups.extend(foreign);
        // SAFETY: `groups` is a live slice of `groups.len()` gids.
        let rc = unsafe { libc::setgroups(groups.len(), groups.as_ptr()) };
        assert_eq!(
            rc,
            0,
            "setgroups({groups:?}) in the test process: {}",
            std::io::Error::last_os_error()
        );
        let held = own_groups();
        assert!(
            foreign.iter().all(|gid| held.contains(gid)),
            "the test process must hold {foreign:?}; it holds {held:?}"
        );
        foreign
    })
}

/// An account a child is dropped to, and the supplementary groups
/// `initgroups(3)` gives it: what its user database entry lists, with its
/// primary group.
#[derive(Clone, Debug)]
pub struct TargetUser {
    pub name: String,
    pub uid: libc::uid_t,
    pub gid: libc::gid_t,
    pub groups: BTreeSet<libc::gid_t>,
}

fn group_list(name: &CStr, gid: libc::gid_t) -> BTreeSet<libc::gid_t> {
    let mut capacity = 64usize;
    loop {
        let mut groups = vec![0 as libc::gid_t; capacity];
        let mut count = capacity as libc::c_int;
        // SAFETY: `groups` has room for `count` entries; `name` is NUL-terminated.
        let rc = unsafe { libc::getgrouplist(name.as_ptr(), gid, groups.as_mut_ptr(), &mut count) };
        if rc >= 0 {
            groups.truncate(count as usize);
            return groups.into_iter().collect();
        }
        assert!(capacity < 1 << 17, "getgrouplist({name:?}) keeps growing");
        capacity = (count as usize).max(capacity * 2);
    }
}

/// A non-root account from `/etc/passwd`, preferring one that is a member of
/// a group besides its primary one, so a test sees the user's own groups
/// applied rather than merely the daemon's removed. `None` when the host has
/// no such account.
pub fn target_user() -> Option<TargetUser> {
    static TARGET: OnceLock<Option<TargetUser>> = OnceLock::new();
    TARGET
        .get_or_init(|| {
            let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
            let foreign = foreign_groups();
            let mut candidates = passwd.lines().filter_map(|line| {
                let fields: Vec<&str> = line.split(':').collect();
                let (name, uid, gid) = (
                    *fields.first()?,
                    fields.get(2)?.parse().ok()?,
                    fields.get(3)?.parse().ok()?,
                );
                if uid == 0 || name.is_empty() || foreign.contains(&gid) {
                    return None;
                }
                let groups = group_list(&CString::new(name).ok()?, gid);
                Some(TargetUser {
                    name: name.to_string(),
                    uid,
                    gid,
                    groups,
                })
            });
            let first = candidates.next()?;
            if first.groups.len() > 1 {
                return Some(first);
            }
            Some(candidates.find(|t| t.groups.len() > 1).unwrap_or(first))
        })
        .clone()
}

/// A uid with no user database entry and a gid with no group entry, neither
/// one of [`foreign_groups`]. A child dropped to them must have no
/// supplementary groups at all: there is no user to take them from.
pub fn identity_without_user() -> (libc::uid_t, libc::gid_t) {
    static ID: OnceLock<(libc::uid_t, libc::gid_t)> = OnceLock::new();
    *ID.get_or_init(|| {
        let foreign = foreign_groups();
        let uid = first_free(2_718_000, user_exists);
        let gid = first_free(2_718_000, |gid| group_exists(gid) || foreign.contains(&gid));
        (uid, gid)
    })
}

/// The credentials [`PROBE_SCRIPT`] printed.
#[derive(Debug, PartialEq, Eq)]
pub struct ProbedCredentials {
    /// Real, effective, saved and filesystem uid.
    pub uids: Vec<libc::uid_t>,
    /// Real, effective, saved and filesystem gid.
    pub gids: Vec<libc::gid_t>,
    pub groups: BTreeSet<libc::gid_t>,
}

/// Parses [`PROBE_SCRIPT`]'s output; `None` when a line is missing.
pub fn parse_probe(output: &str) -> Option<ProbedCredentials> {
    let ids = |key: &str| -> Option<Vec<u32>> {
        let line = output.lines().find(|line| line.starts_with(key))?;
        line[key.len()..].split_whitespace().map(|id| id.parse().ok()).collect()
    };
    Some(ProbedCredentials {
        uids: ids("Uid:")?,
        gids: ids("Gid:")?,
        groups: ids("Groups:")?.into_iter().collect(),
    })
}

/// Asserts that a child dropped to `uid`/`gid` runs as that identity, with
/// exactly `expected` as its supplementary groups and none of the
/// [`foreign_groups`] this process holds.
pub fn assert_child_identity(
    probe_output: &str,
    uid: libc::uid_t,
    gid: libc::gid_t,
    expected: &BTreeSet<libc::gid_t>,
    log: &mut TestLog,
) {
    let foreign = foreign_groups();
    log.line(format!("child probe output:\n{probe_output}"));
    let probed = parse_probe(probe_output).unwrap_or_else(|| {
        panic!(
            "the child printed no credentials: {probe_output:?}; {}",
            log.locator()
        )
    });
    log.line(format!("parsed: {probed:?}"));
    assert_eq!(
        probed.uids,
        vec![uid; 4],
        "the child must run as uid {uid} (real, effective, saved, fs); {}",
        log.locator()
    );
    assert_eq!(
        probed.gids,
        vec![gid; 4],
        "the child must run as gid {gid} (real, effective, saved, fs); {}",
        log.locator()
    );
    let leaked: Vec<_> = foreign.iter().filter(|gid| probed.groups.contains(gid)).collect();
    assert!(
        leaked.is_empty(),
        "the child kept the daemon's supplementary groups {leaked:?}: it has {:?}, the \
         target's are {expected:?}; {}",
        probed.groups,
        log.locator()
    );
    assert_eq!(
        &probed.groups,
        expected,
        "the child's supplementary groups must be the target's; {}",
        log.locator()
    );
}
