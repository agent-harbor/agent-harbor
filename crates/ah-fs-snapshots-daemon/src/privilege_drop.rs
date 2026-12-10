// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The identity a child of the daemon takes before `execve(2)`.
//!
//! The daemon runs as root, and every child it forks starts with the daemon's
//! credentials, supplementary groups included: on macOS root is a member of
//! `admin`, `operator`, `kmem`, `tty` and more, and on Linux the daemon holds
//! whatever groups the process that started it gave it. `setgid(2)` and
//! `setuid(2)` replace only the primary group and the user. A child that drops
//! privileges with them alone keeps every one of those groups and the access
//! they grant: on macOS `operator` alone reads the raw disk devices
//! (`/dev/rdisk*` are `root:operator`, mode 0640).
//!
//! [`ChildIdentity`] is how each of the daemon's privilege-drop paths takes an
//! identity: the sandbox launch, with and without chroot, `RunElevated` and
//! the FUSE host. It gives the child the supplementary groups `initgroups(3)`
//! gives a user, and only then its group and its user
//! (`specs/Sandboxing/Privileged-Daemon.md` § "3. Fork and pre-exec setup").
//!
//! The work is split around `fork(2)`, the way `initgroups(3)` itself is
//! `getgrouplist(3)` followed by `setgroups(2)`:
//!
//! - [`ChildIdentity::resolve`] runs in the daemon and reads the user
//!   database (`getpwuid_r(3)`, `getgrouplist(3)`). Those calls take locks,
//!   allocate and, on macOS, ask opendirectoryd over XPC. None of that is
//!   safe in the child of a multi-threaded process between `fork` and `exec`,
//!   which is where a `pre_exec` closure runs (see the safety notes of
//!   [`std::os::unix::process::CommandExt::pre_exec`]). This is also how the
//!   standard libraries of Go (`syscall.Credential`) and Python
//!   (`subprocess.Popen(extra_groups=...)`) start a child as another user.
//! - [`ChildIdentity::apply`] runs in the child. It makes three system calls,
//!   `setgroups`, `setgid` and `setuid`, in that order, since the two group
//!   calls need the privilege that `setuid` gives up. It allocates nothing and
//!   stops at the first failure, so a child whose groups could not be replaced
//!   never execs.

use std::ffi::{CStr, CString};
use std::fmt;
use std::io;

use tracing::warn;

/// Largest buffer, in groups, that resolution offers `getgrouplist(3)`.
/// Linux accepts at most 65536 supplementary groups (`NGROUPS_MAX`).
const GROUP_LIST_LIMIT: usize = 65_536;

/// Largest buffer, in bytes, that resolution offers `getpwuid_r(3)`; it
/// starts from `sysconf(_SC_GETPW_R_SIZE_MAX)` and doubles on `ERANGE`.
const PASSWD_BUFFER_LIMIT: usize = 1 << 20;

/// The credentials a forked child of the daemon takes before `execve(2)`:
/// supplementary groups, primary group and user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChildIdentity {
    uid: libc::uid_t,
    gid: libc::gid_t,
    /// `None`: leave the supplementary groups as the child inherited them
    /// (see [`ChildIdentity::resolve`]).
    groups: Option<Vec<libc::gid_t>>,
}

impl ChildIdentity {
    /// The identity a child takes to run as `uid` and `gid`, resolved in the
    /// daemon before it forks the child.
    ///
    /// A daemon running as root gives the child the supplementary groups
    /// `initgroups(3)` would: the groups the user database lists for the user
    /// `uid` names, together with `gid`, or no group at all when `uid` names
    /// no user. A daemon that is not root cannot change supplementary groups
    /// (`setgroups(2)` needs `CAP_SETGID`), can only start children as its own
    /// user, and a child of it keeps the groups it inherits, which are that
    /// user's: [`Self::supplementary_groups`] is then `None`.
    ///
    /// It reads the user database, which can block (NSS modules,
    /// opendirectoryd): async code calls [`Self::resolve_async`].
    ///
    /// # Errors
    ///
    /// Fails when the user database cannot be read, so that the caller
    /// refuses to start the child instead of guessing its groups. A uid that
    /// names no user is not an error.
    pub fn resolve(uid: u32, gid: u32) -> io::Result<Self> {
        // SAFETY: geteuid(2) has no preconditions and cannot fail.
        let daemon_is_root = unsafe { libc::geteuid() } == 0;
        Self::resolve_for_daemon(uid, gid, daemon_is_root)
    }

    /// [`Self::resolve`] on tokio's blocking pool.
    pub async fn resolve_async(uid: u32, gid: u32) -> io::Result<Self> {
        tokio::task::spawn_blocking(move || Self::resolve(uid, gid))
            .await
            .map_err(io::Error::other)?
    }

    /// [`Self::resolve`] for a daemon that is (`daemon_is_root`) or is not
    /// root.
    fn resolve_for_daemon(uid: u32, gid: u32, daemon_is_root: bool) -> io::Result<Self> {
        let groups = if daemon_is_root {
            Some(initgroups_list(uid, gid)?)
        } else {
            None
        };
        Ok(Self { uid, gid, groups })
    }

    /// An identity with the given supplementary groups, for a caller that
    /// already knows them. [`Self::apply`] passes them to `setgroups(2)` as
    /// they are.
    pub fn with_supplementary_groups(uid: u32, gid: u32, groups: Vec<u32>) -> Self {
        Self {
            uid,
            gid,
            groups: Some(groups),
        }
    }

    /// The user the child runs as.
    pub fn uid(&self) -> u32 {
        self.uid
    }

    /// The primary group the child runs with.
    pub fn gid(&self) -> u32 {
        self.gid
    }

    /// The supplementary groups [`Self::apply`] sets, or `None` when it
    /// leaves the inherited ones alone.
    pub fn supplementary_groups(&self) -> Option<&[u32]> {
        self.groups.as_deref()
    }

    /// Takes this identity: `setgroups(2)` (unless
    /// [`Self::supplementary_groups`] is `None`), then `setgid(2)`, then
    /// `setuid(2)`.
    ///
    /// Call it only in a forked child before `execve(2)`, from a `pre_exec`
    /// closure, never in the daemon: it changes the calling process's
    /// credentials, and a process that has left root by `setuid` cannot
    /// return. It makes those system calls and nothing else, and does not
    /// allocate, so it is safe in the child of a multi-threaded process.
    ///
    /// On macOS the kernel keeps the effective gid as the first supplementary
    /// group, so after `setgid` the child's group list starts with `gid` even
    /// when it was given none.
    ///
    /// # Errors
    ///
    /// The first call that failed; the later ones are not made. The caller
    /// must not exec then: a `pre_exec` closure that returns the error (it
    /// converts into [`io::Error`] with the call's `errno`) fails the spawn.
    pub fn apply(&self) -> Result<(), DropError> {
        if let Some(groups) = &self.groups {
            // The kernel refuses more than NGROUPS_MAX groups with EINVAL; so
            // does this, for a length the call's `int` count (on the BSDs)
            // could not carry.
            if groups.len() > libc::c_int::MAX as usize {
                return Err(DropError {
                    step: DropStep::SetGroups,
                    source: io::Error::from_raw_os_error(libc::EINVAL),
                });
            }
            let list = if groups.is_empty() {
                std::ptr::null()
            } else {
                groups.as_ptr()
            };
            // SAFETY: `list` is null for an empty list, otherwise it points to
            // `groups.len()` gids owned by `self`, which outlives the call. The
            // count is `size_t` on Linux and `int` on the BSDs, and the length
            // fits both (checked above).
            if unsafe { libc::setgroups(groups.len() as _, list) } != 0 {
                return Err(DropError::last_os_error(DropStep::SetGroups));
            }
        }
        // SAFETY: setgid(2) and setuid(2) take plain integers.
        if unsafe { libc::setgid(self.gid) } != 0 {
            return Err(DropError::last_os_error(DropStep::SetGid));
        }
        // SAFETY: as above.
        if unsafe { libc::setuid(self.uid) } != 0 {
            return Err(DropError::last_os_error(DropStep::SetUid));
        }
        Ok(())
    }
}

/// The system call of [`ChildIdentity::apply`] that failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropStep {
    SetGroups,
    SetGid,
    SetUid,
}

impl DropStep {
    fn syscall(self) -> &'static str {
        match self {
            Self::SetGroups => "setgroups",
            Self::SetGid => "setgid",
            Self::SetUid => "setuid",
        }
    }
}

/// A failed [`ChildIdentity::apply`]: the step and its `errno`.
#[derive(Debug)]
pub struct DropError {
    step: DropStep,
    source: io::Error,
}

impl DropError {
    /// The error `errno` holds after `step` failed. Reading it allocates
    /// nothing.
    fn last_os_error(step: DropStep) -> Self {
        Self {
            step,
            source: io::Error::last_os_error(),
        }
    }

    /// The system call that failed.
    pub fn step(&self) -> DropStep {
        self.step
    }
}

impl fmt::Display for DropError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed: {}", self.step.syscall(), self.source)
    }
}

impl std::error::Error for DropError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.source)
    }
}

impl From<DropError> for io::Error {
    /// The `errno` alone: it is all that a failed `pre_exec` closure reports to
    /// the parent's `spawn`.
    fn from(error: DropError) -> Self {
        error.source
    }
}

/// The supplementary groups `initgroups(3)` gives the user `uid` names
/// together with `gid`, or none when `uid` names no user.
fn initgroups_list(uid: libc::uid_t, gid: libc::gid_t) -> io::Result<Vec<libc::gid_t>> {
    match user_name(uid)? {
        Some(name) => group_list(&name, gid),
        None => Ok(Vec::new()),
    }
}

/// The name of `uid`'s user database entry, or `None` when it has none.
fn user_name(uid: libc::uid_t) -> io::Result<Option<CString>> {
    // SAFETY: sysconf(3) has no preconditions; -1 means "no fixed size".
    let suggested = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
    let mut len = usize::try_from(suggested)
        .ok()
        .filter(|&len| len > 0)
        .unwrap_or(1024)
        .min(PASSWD_BUFFER_LIMIT);
    loop {
        let mut buf: Vec<libc::c_char> = vec![0; len];
        // SAFETY: all-zero bytes are a valid `passwd` (null pointers, zero
        // ids); getpwuid_r fills it in.
        let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
        let mut found: *mut libc::passwd = std::ptr::null_mut();
        // SAFETY: `entry`, `buf` (of `buf.len()` bytes) and `found` are live
        // for the whole call.
        let rc =
            unsafe { libc::getpwuid_r(uid, &mut entry, buf.as_mut_ptr(), buf.len(), &mut found) };
        match rc {
            0 if found.is_null() || entry.pw_name.is_null() => return Ok(None),
            0 => {
                // SAFETY: on success `pw_name` is a NUL-terminated string in
                // `buf`, which is still alive.
                return Ok(Some(unsafe { CStr::from_ptr(entry.pw_name) }.to_owned()));
            }
            libc::ERANGE if len < PASSWD_BUFFER_LIMIT => {
                len = len.saturating_mul(2).min(PASSWD_BUFFER_LIMIT);
            }
            // getpwuid_r(3), ERRORS: "0 or ENOENT or ESRCH or EBADF or EPERM
            // or ...: The given name or uid was not found."
            // https://man7.org/linux/man-pages/man3/getpwuid_r.3.html
            libc::ENOENT | libc::ESRCH | libc::EBADF | libc::EPERM => return Ok(None),
            errno => return Err(io::Error::from_raw_os_error(errno)),
        }
    }
}

/// What `getgrouplist(3)` lists for `name` with `gid` (which it puts first),
/// cut to the number of groups `setgroups(2)` accepts here.
fn group_list(name: &CStr, gid: libc::gid_t) -> io::Result<Vec<libc::gid_t>> {
    let mut capacity = 32usize;
    let mut groups = loop {
        let mut groups: Vec<libc::gid_t> = vec![0; capacity];
        let mut count = libc::c_int::try_from(capacity).unwrap_or(libc::c_int::MAX);
        // SAFETY: `groups` has room for `count` gids; `name` is NUL-terminated.
        let rc = unsafe { getgrouplist(name, gid, groups.as_mut_ptr(), &mut count) };
        if rc != -1 {
            groups.truncate(usize::try_from(count).unwrap_or(0).min(capacity));
            break groups;
        }
        // Too small. glibc and musl report the size they need in `count`;
        // Apple's libc may not, so grow at least geometrically.
        if capacity >= GROUP_LIST_LIMIT {
            return Err(io::Error::other(format!(
                "getgrouplist({name:?}): the user is in more than {GROUP_LIST_LIMIT} groups"
            )));
        }
        let needed = usize::try_from(count).unwrap_or(0);
        capacity = needed.max(capacity * 2).min(GROUP_LIST_LIMIT);
    };
    // setgroups(2) takes at most NGROUPS_MAX groups: 65536 on Linux, 16 on
    // macOS, where a user is commonly in more. Keep the first ones, the
    // primary group among them: fewer groups never grant more access, and
    // macOS's own initgroups(3) hands the kernel at most 16 as well.
    let limit = ngroups_max();
    if groups.len() > limit {
        warn!(
            user = ?name,
            groups = groups.len(),
            limit,
            "the user is in more supplementary groups than setgroups(2) accepts; the child gets \
             the first ones"
        );
        groups.truncate(limit);
    }
    Ok(groups)
}

/// `NGROUPS_MAX` as the running system reports it.
fn ngroups_max() -> usize {
    // SAFETY: sysconf(3) has no preconditions.
    let reported = unsafe { libc::sysconf(libc::_SC_NGROUPS_MAX) };
    // 16 is macOS's value and above POSIX's minimum (`_POSIX_NGROUPS_MAX`, 8).
    usize::try_from(reported).ok().filter(|&limit| limit > 0).unwrap_or(16)
}

/// `getgrouplist(3)`, whose group arguments Apple's libc declares `int`.
#[cfg(target_vendor = "apple")]
unsafe fn getgrouplist(
    name: &CStr,
    gid: libc::gid_t,
    groups: *mut libc::gid_t,
    count: &mut libc::c_int,
) -> libc::c_int {
    // `gid_t` is a `u32`, the size and alignment of `int`; a gid above
    // `i32::MAX` keeps its bits through both casts.
    unsafe {
        libc::getgrouplist(
            name.as_ptr(),
            gid as libc::c_int,
            groups.cast::<libc::c_int>(),
            count,
        )
    }
}

/// `getgrouplist(3)`.
#[cfg(not(target_vendor = "apple"))]
unsafe fn getgrouplist(
    name: &CStr,
    gid: libc::gid_t,
    groups: *mut libc::gid_t,
    count: &mut libc::c_int,
) -> libc::c_int {
    unsafe { libc::getgrouplist(name.as_ptr(), gid, groups, count) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A uid with no user database entry.
    fn uid_without_user() -> libc::uid_t {
        (2_718_000..2_728_000)
            .find(|&uid| matches!(user_name(uid), Ok(None)))
            .expect("a uid without a user among 10000 candidates")
    }

    #[test]
    fn a_daemon_that_is_not_root_leaves_supplementary_groups_alone() {
        let identity = ChildIdentity::resolve_for_daemon(0, 0, false).expect("resolve");
        assert_eq!(identity.supplementary_groups(), None);
        assert_eq!((identity.uid(), identity.gid()), (0, 0));
    }

    #[test]
    fn a_uid_without_a_user_gets_no_supplementary_groups() {
        let uid = uid_without_user();
        let identity = ChildIdentity::resolve_for_daemon(uid, 4242, true).expect("resolve");
        assert_eq!(identity.supplementary_groups(), Some(&[][..]));
    }

    #[test]
    fn a_user_gets_its_database_groups_with_the_given_gid() {
        // Root's entry exists everywhere; the gid is one root's entry does not
        // name, so it can only come from the `gid` argument.
        let identity = ChildIdentity::resolve_for_daemon(0, 4242, true).expect("resolve");
        let groups = identity.supplementary_groups().expect("a root daemon sets the groups");
        assert_eq!(groups.first(), Some(&4242), "groups: {groups:?}");
        assert_eq!(user_name(0).expect("lookup"), Some(c"root".to_owned()));
    }

    #[test]
    fn an_identity_with_explicit_groups_applies_them_as_given() {
        let identity = ChildIdentity::with_supplementary_groups(7, 8, vec![9, 8]);
        assert_eq!(identity.supplementary_groups(), Some(&[9, 8][..]));
        assert_eq!((identity.uid(), identity.gid()), (7, 8));
    }

    #[test]
    fn a_drop_error_names_its_step_and_keeps_its_errno_for_the_parent() {
        let error = DropError {
            step: DropStep::SetGroups,
            source: io::Error::from_raw_os_error(libc::EPERM),
        };
        assert_eq!(error.step(), DropStep::SetGroups);
        assert!(
            error.to_string().starts_with("setgroups failed: "),
            "{error}"
        );
        assert_eq!(io::Error::from(error).raw_os_error(), Some(libc::EPERM));
    }
}
