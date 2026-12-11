// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The external programs the sandbox's network setup executes (`ip`, `nft`,
//! `slirp4netns`), found only where the sandboxed agent cannot write, and
//! executed by absolute path with a fixed environment.
//!
//! # The hazard
//!
//! These programs used to be executed by bare name, so `execvp` took the
//! first match on the launcher's `PATH`. A `PATH` commonly lists directories
//! the sandboxed agent can write (`~/.local/bin`, `~/.cargo/bin`, a project's
//! `node_modules/.bin`, ...), so the agent could plant its own `nft` there:
//!
//! - the in-netns filtering DNS resolver (EX8b) runs `nft add element` on every
//!   allowed lookup, from inside the sandbox, with `CAP_NET_ADMIN` raised into
//!   the helper's ambient set (EG4). A planted `nft` there could delete the
//!   egress and host-loopback tables: unrestricted egress, plus the host's
//!   `127.0.0.1` and the REST server on it;
//! - the setup runs `ip` and `nft` with the same capability before the
//!   workload starts;
//! - the launcher runs `slirp4netns` on the host, outside the sandbox, with
//!   the caller's own privileges.
//!
//! # The rule
//!
//! A helper is looked up like `execvp` would, over the absolute entries of
//! the launcher's `PATH` and then [`SYSTEM_HELPER_DIRS`]. A candidate counts
//! only when every entry on the way to it is controlled by root
//! ([`RootControl`]): each directory, each symbolic link, and the file itself.
//! Root must own the entry, and nobody else may write it. A group-writable
//! directory is allowed only with the sticky bit set, which covers
//! `/nix/store` (`root:nixbld 1775`). A world-writable directory is never
//! allowed, because the sandbox replaces `/tmp` with a private one.
//! Candidates that fail are skipped, so a planted `nft` in an agent-writable
//! directory never shadows the system's.
//!
//! The decision rests on the directory entries, not on who owns the file. With
//! multi-user Nix, any user can add a root-owned file with arbitrary content to
//! the store, but cannot add an entry to a root-controlled directory that
//! points at it. This is the reason the lookup walks the path entry by entry
//! and does not just canonicalize it.
//!
//! The lookup runs in the launcher, before the sandbox forks, where ownership
//! reads as it does on the host. Inside the sandbox's user namespace, root's
//! files read as the overflow UID, and in a devcontainer-style mapping the
//! caller's own files read as UID 0. The resolved absolute paths reach the
//! setup helper and the resolver through the setup payload.
//!
//! Every helper is executed by that resolved path, symbolic-link free, with:
//! - `argv[0]` set to the helper's name, for multi-call binaries (BusyBox
//!   dispatches on it);
//! - an environment of [`HELPER_PATH`] and `LC_ALL=C` only. Nothing from the
//!   launcher's environment (`LD_PRELOAD`, `LD_LIBRARY_PATH`, ...) can change
//!   what the program loads.
//!
//! The same rule finds the setuid helpers that map a sandbox's user namespace
//! onto the caller's subordinate ranges, `newuidmap` and `newgidmap` (see
//! [`super::id_map_helpers`]). Their search also covers NixOS's setuid
//! wrappers ([`HelperSearch::for_setuid_helpers`]).
//!
//! The same rule guards `ah sudo` against planted programs (`ah-sudo-broker`,
//! "root-controlled PATH"). See
//! <https://man7.org/linux/man-pages/man7/path_resolution.7.html> and
//! <https://man7.org/linux/man-pages/man7/user_namespaces.7.html>.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};

use crate::Result;
use crate::error::Error;

/// Directories searched after the absolute entries of the launcher's `PATH`,
/// in this order: the NixOS system profile, then the standard system
/// directories. `/usr/local` is left out: Debian makes it `root:staff 2775`,
/// which the rule would refuse anyway.
pub(crate) const SYSTEM_HELPER_DIRS: [&str; 5] = [
    "/run/current-system/sw/bin",
    "/usr/sbin",
    "/usr/bin",
    "/sbin",
    "/bin",
];

/// NixOS's setuid and capability wrappers (`security.wrappers`). The
/// privileged `newuidmap` and `newgidmap` live only here: the copies in the
/// system profile and the store have no setuid bit, because the store cannot
/// hold one. Searched for those setuid helpers only, before
/// [`SYSTEM_HELPER_DIRS`] (see [`HelperSearch::for_setuid_helpers`]). Under
/// the rule of [`RootControl`] it is an ordinary root-owned directory: `/run`,
/// the `/run/wrappers` tmpfs, the link `bin` and the directory it names.
pub(crate) const SETUID_WRAPPER_DIR: &str = "/run/wrappers/bin";

/// The whole `PATH` a helper runs with: the system directories only. None of
/// the helpers executes another program, so this is a safe default and
/// not a search path that matters.
pub(crate) const HELPER_PATH: &str = "/run/current-system/sw/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The most symbolic links one lookup follows, as the kernel's own limit for
/// one path resolution (`path_resolution(7)`).
const MAX_SYMLINK_HOPS: usize = 40;

/// A program the sandbox's network setup executes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) enum NetworkHelper {
    /// `ip` (iproute2): brings up the sandbox's loopback interface.
    Ip,
    /// `nft` (nftables): installs the egress firewall and, from the filtering
    /// resolver, admits resolved addresses.
    Nft,
    /// `slirp4netns`: the user-mode network stack behind internet access.
    Slirp4netns,
}

impl NetworkHelper {
    /// The program's file name, which is also its `argv[0]`.
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Nft => "nft",
            Self::Slirp4netns => "slirp4netns",
        }
    }

    /// What a launch needs the helper for, for the refusal message.
    const fn purpose(self) -> &'static str {
        match self {
            Self::Ip => "ip (iproute2), needed to bring up the sandbox's loopback interface",
            Self::Nft => "nft (nftables), needed to install the sandbox's egress firewall",
            Self::Slirp4netns => "slirp4netns, needed for the requested internet access",
        }
    }
}

/// A helper at an absolute, symbolic-link free path that was reached through
/// root-controlled entries only (see the module documentation).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct TrustedHelper {
    helper: NetworkHelper,
    path: PathBuf,
}

impl TrustedHelper {
    /// A helper at `path`, unchecked: for tests that pass a path through the
    /// setup payload or point the setup at a stand-in.
    #[cfg(test)]
    pub(crate) fn unchecked(helper: NetworkHelper, path: PathBuf) -> Self {
        Self { helper, path }
    }

    /// The resolved absolute path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    /// A command that executes this helper, by its absolute path and with the
    /// fixed environment (see [`helper_command`]). Fails closed for a path
    /// that is not absolute, which only a malformed setup payload could hold.
    pub(crate) fn command(&self) -> Result<std::process::Command> {
        helper_command(&self.path, self.helper.name()).ok_or_else(|| {
            Error::Execution(format!(
                "refusing to run {} from {}: not an absolute path",
                self.helper.name(),
                self.path.display()
            ))
        })
    }
}

/// A command for the helper at the absolute `path`, with `argv[0]` set to
/// `name` and an environment of [`HELPER_PATH`] and `LC_ALL=C` only.
///
/// A path that is not absolute would be looked up again on a search path
/// (std looks a bare name up on the `PATH` the command is given). It runs
/// nothing here and returns `None`.
pub(crate) fn helper_command(path: &Path, name: &str) -> Option<std::process::Command> {
    if !path.is_absolute() {
        return None;
    }
    let mut command = std::process::Command::new(path);
    command.arg0(name).env_clear().env("PATH", HELPER_PATH).env("LC_ALL", "C");
    Some(command)
}

/// The helpers one launch executes, resolved in the launcher before the
/// sandbox forks and carried to the setup in its payload. `None` for a helper
/// the launch does not need, or (for `nft`, which only some launches need)
/// one that was not found: a launch that needs it then fails closed where it
/// would run it.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct NetworkHelpers {
    pub(crate) ip: Option<TrustedHelper>,
    pub(crate) nft: Option<TrustedHelper>,
    pub(crate) slirp4netns: Option<TrustedHelper>,
}

impl NetworkHelpers {
    /// The helper, or the error that fails the setup closed without it.
    pub(crate) fn require(&self, helper: NetworkHelper) -> Result<&TrustedHelper> {
        let found = match helper {
            NetworkHelper::Ip => self.ip.as_ref(),
            NetworkHelper::Nft => self.nft.as_ref(),
            NetworkHelper::Slirp4netns => self.slirp4netns.as_ref(),
        };
        found.ok_or_else(|| {
            Error::Execution(format!(
                "{} was not found in a root-controlled location (the absolute entries of \
                 PATH, then {}); refusing to run it from anywhere else",
                helper.purpose(),
                SYSTEM_HELPER_DIRS.join(", ")
            ))
        })
    }
}

/// Where helpers are looked for, and who may control the entries on the way.
pub(crate) struct HelperSearch {
    /// The launcher's `PATH`. Only its absolute entries are searched.
    search_path: Option<OsString>,
    /// Searched after `search_path`.
    system_dirs: Vec<PathBuf>,
    control: RootControl,
}

impl HelperSearch {
    /// The search a launch uses: `search_path` (the launcher's `PATH`), then
    /// [`SYSTEM_HELPER_DIRS`], judged by [`RootControl::of_this_process`].
    pub(crate) fn for_launcher(search_path: Option<&OsStr>) -> Self {
        Self {
            search_path: search_path.map(OsStr::to_os_string),
            system_dirs: SYSTEM_HELPER_DIRS.iter().map(PathBuf::from).collect(),
            control: RootControl::of_this_process(),
        }
    }

    /// The search for a setuid helper (`newuidmap`, `newgidmap`): as
    /// [`Self::for_launcher`], with NixOS's [`SETUID_WRAPPER_DIR`] searched
    /// before the other system directories: on NixOS the system profile's
    /// copy has no privilege, and an unprivileged copy cannot write the
    /// subordinate map. A setuid bit is not required: Fedora gives these
    /// helpers file capabilities instead.
    pub(crate) fn for_setuid_helpers(search_path: Option<&OsStr>) -> Self {
        let mut search = Self::for_launcher(search_path);
        search.system_dirs.insert(0, PathBuf::from(SETUID_WRAPPER_DIR));
        search
    }

    /// A search over `search_path` only, judged by `control`: for tests,
    /// which must not find the host's own helpers.
    #[cfg(test)]
    pub(crate) fn only(search_path: Option<&OsStr>, control: RootControl) -> Self {
        Self {
            search_path: search_path.map(OsStr::to_os_string),
            system_dirs: Vec::new(),
            control,
        }
    }

    /// Find `helper`: the first candidate `<dir>/<name>` that resolves
    /// through root-controlled entries only. `Err` lists the candidates that
    /// exist but were skipped because something else controls them, for the
    /// refusal message.
    pub(crate) fn find(
        &self,
        helper: NetworkHelper,
    ) -> std::result::Result<TrustedHelper, Vec<PathBuf>> {
        self.find_program(helper.name()).map(|path| TrustedHelper { helper, path })
    }

    /// Find the program `name` (a file name, not a path) the way
    /// [`Self::find`] finds a network helper: the symbolic-link free path of
    /// the first candidate `<dir>/<name>` that resolves through
    /// root-controlled entries only. `Err` lists the candidates that exist but
    /// were skipped; an empty list means none exists where it looked.
    pub(crate) fn find_program(&self, name: &str) -> std::result::Result<PathBuf, Vec<PathBuf>> {
        // A relative entry (`.`, an empty one) is resolved against whatever
        // the working directory is: never a trusted location.
        let path_dirs = self
            .search_path
            .iter()
            .flat_map(std::env::split_paths)
            .filter(|dir| dir.is_absolute());
        let mut skipped = Vec::new();
        for dir in path_dirs.chain(self.system_dirs.iter().cloned()) {
            let candidate = dir.join(name);
            if std::fs::symlink_metadata(&candidate).is_err() {
                continue;
            }
            match self.control.resolve_executable(&candidate) {
                Some(path) => return Ok(path),
                None if !skipped.contains(&candidate) => skipped.push(candidate),
                None => {}
            }
        }
        Err(skipped)
    }
}

/// Resolve the helpers a launch executes: `ip` for a network namespace,
/// `slirp4netns` and (when present) `nft` for internet access. Fails closed,
/// before the sandbox forks, when a required helper is not found in a
/// root-controlled location (agent-harbor#647: a missing helper used to be a
/// warning, and the command ran with isolation half set up or without the
/// network it asked for).
pub(crate) fn resolve_for_launch(
    net_ns: bool,
    internet: bool,
    search: &HelperSearch,
) -> Result<NetworkHelpers> {
    let mut helpers = NetworkHelpers::default();
    let mut missing = Vec::new();
    let mut need =
        |helper: NetworkHelper, slot: &mut Option<TrustedHelper>| match search.find(helper) {
            Ok(found) => *slot = Some(found),
            Err(skipped) if skipped.is_empty() => missing.push(helper.purpose().to_string()),
            Err(skipped) => missing.push(format!(
                "{} (skipped, not a root-controlled executable: {})",
                helper.purpose(),
                skipped
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
        };
    if net_ns {
        need(NetworkHelper::Ip, &mut helpers.ip);
    }
    if internet {
        need(NetworkHelper::Slirp4netns, &mut helpers.slirp4netns);
        // Only a launch that installs a firewall runs `nft`; one that needs
        // it and has none fails closed there, as it always did.
        helpers.nft = search.find(NetworkHelper::Nft).ok();
    }
    if missing.is_empty() {
        return Ok(helpers);
    }
    Err(Error::Execution(format!(
        "sandbox network setup cannot be honoured: {} not found in a root-controlled \
         location (the absolute entries of PATH, then {}); refusing to run the command \
         without the requested network setup",
        missing.join(" and "),
        SYSTEM_HELPER_DIRS.join(", ")
    )))
}

/// What a directory entry is, for [`entry_is_root_controlled`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum EntryKind {
    Directory,
    Symlink,
    File,
    /// A device, socket or FIFO: never part of a helper's path.
    Other,
}

impl EntryKind {
    fn of(file_type: std::fs::FileType) -> Self {
        if file_type.is_dir() {
            Self::Directory
        } else if file_type.is_symlink() {
            Self::Symlink
        } else if file_type.is_file() {
            Self::File
        } else {
            Self::Other
        }
    }
}

/// Whether an entry owned by `uid` with `mode` is controlled by one of
/// `owners`, so that nobody else can replace it or what it leads to:
///
/// - the owner must be one of `owners`;
/// - a symbolic link's own mode means nothing; the directory holding it is
///   checked as its own entry;
/// - a file must not be writable by its group or others;
/// - a directory must not be writable by others. It may be writable by its
///   group only with the sticky bit set, which stops the group from renaming
///   or removing an entry it does not own (`/nix/store` is `root:nixbld
///   1775`). A world-writable sticky directory such as `/tmp` is refused: the
///   sandbox gives the workload its own `/tmp`, so a path through it names
///   something else, controlled by the workload, inside the sandbox.
pub(crate) fn entry_is_root_controlled(
    uid: u32,
    mode: u32,
    kind: EntryKind,
    owners: &[u32],
) -> bool {
    const GROUP_WRITE: u32 = 0o020;
    const OTHER_WRITE: u32 = 0o002;
    const STICKY: u32 = 0o1000;
    if !owners.contains(&uid) {
        return false;
    }
    match kind {
        EntryKind::Symlink => true,
        EntryKind::File => mode & (GROUP_WRITE | OTHER_WRITE) == 0,
        EntryKind::Directory => {
            mode & OTHER_WRITE == 0 && (mode & GROUP_WRITE == 0 || mode & STICKY != 0)
        }
        EntryKind::Other => false,
    }
}

/// Decides whether the entries on the way to a helper are controlled by root
/// (see [`entry_is_root_controlled`]).
#[derive(Debug, Clone)]
pub(crate) struct RootControl {
    /// The UIDs that may own such an entry: root, plus the overflow UID when
    /// this process runs in a user namespace other than the initial one
    /// (see [`RootControl::of_this_process`]).
    owners: Vec<u32>,
    /// For tests: this directory and its ancestors count as controlled
    /// without a check. `None` checks every entry, `/` included.
    vetted: Option<PathBuf>,
}

impl RootControl {
    /// The rule for this process. Root (UID 0) always qualifies.
    ///
    /// In a user namespace other than the initial one, a file whose owner the
    /// namespace does not map reads as owned by the overflow UID. Root's files
    /// read that way inside an Agent Harbor sandbox, where a nested `ah
    /// sandbox` (an opt-in) resolves its own helpers. So the overflow UID
    /// qualifies there too. It is safe to trust: a process can only create
    /// files as an ID its namespace maps, so nothing in the namespace can
    /// create a file owned by the overflow UID. In the initial namespace the
    /// overflow UID is a real account (`nobody`), whose files can be on an
    /// NFS export, so it does not qualify there.
    pub(crate) fn of_this_process() -> Self {
        let mut owners = vec![0];
        if !in_initial_user_namespace() {
            if let Some(overflow) = overflow_uid().filter(|uid| *uid != 0) {
                owners.push(overflow);
            }
        }
        Self {
            owners,
            vetted: None,
        }
    }

    /// For tests: entries owned by one of `owners` qualify, and `vetted` and
    /// its ancestors are taken as controlled without a check. This lets a
    /// test build its own trusted tree in a temporary directory, under a
    /// world-writable `/tmp` and as an unprivileged user.
    #[cfg(test)]
    pub(crate) fn for_tests(owners: Vec<u32>, vetted: &Path) -> Self {
        Self {
            owners,
            vetted: Some(vetted.to_path_buf()),
        }
    }

    /// Whether the entry at `path`, with `meta` (from `lstat`), is
    /// controlled.
    fn controls(&self, path: &Path, meta: &std::fs::Metadata) -> bool {
        if self.vetted.as_deref().is_some_and(|vetted| vetted.starts_with(path)) {
            return true;
        }
        entry_is_root_controlled(
            meta.uid(),
            meta.mode(),
            EntryKind::of(meta.file_type()),
            &self.owners,
        )
    }

    /// Follow the absolute `path` one entry at a time, like the kernel would
    /// when executing it, and return the symbolic-link free path of the
    /// executable it names. Return `None` if any entry on the way is not
    /// controlled (see [`Self::controls`]), if an entry is missing, or if the
    /// path does not end at a regular file with an execute bit.
    ///
    /// A symbolic link is checked as an entry (owner) and then followed. An
    /// absolute target restarts the walk at `/`. A relative target continues
    /// from the link's directory. `..` steps back one entry, which is sound
    /// because the path walked so far contains no link.
    pub(crate) fn resolve_executable(&self, path: &Path) -> Option<PathBuf> {
        if !path.is_absolute() {
            return None;
        }
        let root = Path::new("/");
        if !self.controls(root, &std::fs::symlink_metadata(root).ok()?) {
            return None;
        }
        let mut walked = PathBuf::from("/");
        let mut pending = steps(path);
        let mut hops = 0;
        while let Some(step) = pending.pop_front() {
            let name = match step {
                Step::Parent => {
                    walked.pop();
                    continue;
                }
                Step::Name(name) => name,
            };
            let next = walked.join(&name);
            let meta = std::fs::symlink_metadata(&next).ok()?;
            if !self.controls(&next, &meta) {
                return None;
            }
            if meta.file_type().is_symlink() {
                hops += 1;
                if hops > MAX_SYMLINK_HOPS {
                    return None;
                }
                let target = std::fs::read_link(&next).ok()?;
                if target.is_absolute() {
                    walked = PathBuf::from("/");
                }
                let mut rest = steps(&target);
                rest.extend(pending);
                pending = rest;
            } else {
                // Anything further on must be inside a directory.
                if !pending.is_empty() && !meta.is_dir() {
                    return None;
                }
                walked = next;
            }
        }
        let meta = std::fs::symlink_metadata(&walked).ok()?;
        (meta.is_file() && meta.mode() & 0o111 != 0).then_some(walked)
    }
}

/// One step of a path walk.
#[derive(Debug)]
enum Step {
    Name(OsString),
    Parent,
}

/// The steps of `path`, without its root and `.` entries.
fn steps(path: &Path) -> VecDeque<Step> {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(Step::Name(name.to_os_string())),
            Component::ParentDir => Some(Step::Parent),
            Component::RootDir | Component::CurDir | Component::Prefix(_) => None,
        })
        .collect()
}

/// Whether this process is in the initial user namespace, which maps every
/// ID onto itself (`/proc/self/uid_map` is the single line `0 0
/// 4294967295`). If the map is unreadable, the answer is yes, so the overflow
/// UID is not trusted.
fn in_initial_user_namespace() -> bool {
    std::fs::read_to_string("/proc/self/uid_map")
        .map(|map| map.split_whitespace().eq(["0", "0", "4294967295"]))
        .unwrap_or(true)
}

/// The UID that files with an owner unmapped in this user namespace read as
/// (`/proc/sys/kernel/overflowuid`, 65534 by default).
fn overflow_uid() -> Option<u32> {
    std::fs::read_to_string("/proc/sys/kernel/overflowuid")
        .ok()?
        .trim()
        .parse()
        .ok()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    /// A temporary tree that tests treat as root-controlled down to its own
    /// directory, with entries owned by the user running the test. Shared
    /// with the tests of `id_map_helpers`.
    pub(crate) struct Tree {
        pub(crate) dir: tempfile::TempDir,
        pub(crate) control: RootControl,
    }

    impl Tree {
        pub(crate) fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let control = RootControl::for_tests(vec![nix::unistd::geteuid().as_raw()], dir.path());
            Self { dir, control }
        }

        /// A directory at `rel` with `mode`; the directories above it in the
        /// tree get `0o755` whatever the umask.
        pub(crate) fn dir(&self, rel: &str, mode: u32) -> PathBuf {
            let path = self.dir.path().join(rel);
            std::fs::create_dir_all(&path).expect("mkdir");
            for parent in path.ancestors().skip(1) {
                if parent == self.dir.path() {
                    break;
                }
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))
                    .expect("chmod");
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            path
        }

        /// An executable file at `rel` with `mode`.
        pub(crate) fn file(&self, rel: &str, mode: u32) -> PathBuf {
            let path = self.dir.path().join(rel);
            std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).expect("chmod");
            path
        }

        pub(crate) fn search(&self, dirs: &[&Path]) -> HelperSearch {
            let path = std::env::join_paths(dirs).expect("join PATH");
            HelperSearch::only(Some(&path), self.control.clone())
        }
    }

    /// The ownership and mode rule, entry kind by entry kind.
    #[test]
    fn only_entries_root_controls_qualify() {
        use EntryKind::*;
        let root = [0];
        // Owner: root qualifies, anyone else does not, whatever the mode.
        assert!(entry_is_root_controlled(0, 0o755, Directory, &root));
        assert!(!entry_is_root_controlled(1000, 0o755, Directory, &root));
        assert!(!entry_is_root_controlled(1000, 0o755, File, &root));
        assert!(!entry_is_root_controlled(1000, 0o777, Symlink, &root));
        // Files: no group or other write.
        assert!(entry_is_root_controlled(0, 0o555, File, &root));
        assert!(entry_is_root_controlled(0, 0o4755, File, &root));
        assert!(!entry_is_root_controlled(0, 0o775, File, &root));
        assert!(!entry_is_root_controlled(0, 0o757, File, &root));
        // Directories: group write only with the sticky bit (/nix/store),
        // other write never (/tmp).
        assert!(entry_is_root_controlled(0, 0o1775, Directory, &root));
        assert!(!entry_is_root_controlled(0, 0o775, Directory, &root));
        assert!(!entry_is_root_controlled(0, 0o1777, Directory, &root));
        assert!(!entry_is_root_controlled(0, 0o757, Directory, &root));
        // A link's own mode is meaningless.
        assert!(entry_is_root_controlled(0, 0o777, Symlink, &root));
        // Devices, sockets, FIFOs never.
        assert!(!entry_is_root_controlled(0, 0o644, Other, &root));
        // A second trusted owner (the overflow UID in a user namespace).
        assert!(entry_is_root_controlled(65534, 0o555, File, &[0, 65534]));
    }

    /// A planted helper in a directory the agent can write is skipped, even
    /// when it comes first on PATH, and the next controlled one is used.
    #[test]
    fn a_planted_helper_first_on_path_is_skipped() {
        let tree = Tree::new();
        let planted = tree.dir("agent-bin", 0o777);
        tree.file("agent-bin/nft", 0o755);
        let system = tree.dir("sbin", 0o755);
        let real = tree.file("sbin/nft", 0o755);

        let search = tree.search(&[&planted, &system]);
        let found = search.find(NetworkHelper::Nft).expect("the controlled nft");
        assert_eq!(found.path(), real);

        // Group write without the sticky bit is as bad as world write.
        std::fs::set_permissions(&planted, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(search.find(NetworkHelper::Nft).unwrap().path(), real);
    }

    /// A planted file itself writable by others is skipped.
    #[test]
    fn a_helper_others_can_write_is_skipped() {
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        let writable = tree.file("bin/ip", 0o777);
        let search = tree.search(&[&dir]);
        assert_eq!(search.find(NetworkHelper::Ip), Err(vec![writable]));
    }

    /// A link the agent can replace is skipped even when it points at a
    /// controlled program: trust comes from the directory entries on the way,
    /// not from the target's owner (the multi-user Nix store lets anyone add
    /// root-owned files).
    #[test]
    fn a_link_in_an_agent_writable_directory_is_skipped() {
        let tree = Tree::new();
        let store = tree.dir("store/pkg/bin", 0o755);
        let real = tree.file("store/pkg/bin/slirp4netns", 0o755);
        let planted = tree.dir("agent-bin", 0o777);
        symlink(&real, planted.join("slirp4netns")).unwrap();

        let search = tree.search(&[&planted]);
        assert!(search.find(NetworkHelper::Slirp4netns).is_err());
        // The same program found through controlled entries is used.
        let search = tree.search(&[&planted, &store]);
        assert_eq!(
            search.find(NetworkHelper::Slirp4netns).unwrap().path(),
            real
        );
    }

    /// Controlled links are followed to the program they lead to, which is
    /// what the setup executes (the NixOS profile links into the store).
    #[test]
    fn controlled_links_resolve_to_the_program() {
        let tree = Tree::new();
        tree.dir("store/iproute2/bin", 0o755);
        let real = tree.file("store/iproute2/bin/ip", 0o555);
        let profile = tree.dir("profile/bin", 0o755);
        // A relative link with `..`, then an absolute one, as a NixOS
        // profile chains them into the store.
        symlink(real.as_path(), tree.dir.path().join("store/ip-link")).unwrap();
        symlink("../../store/ip-link", profile.join("ip")).unwrap();

        let found = tree.search(&[&profile]).find(NetworkHelper::Ip).expect("found");
        assert_eq!(found.path(), real);
        assert!(!found.path().components().any(|c| c == Component::ParentDir));
    }

    /// Relative PATH entries (`bin`, empty, `.`) are dropped before any
    /// lookup: they name whatever the working directory holds.
    #[test]
    fn relative_path_entries_are_never_searched() {
        let tree = Tree::new();
        tree.dir("bin", 0o755);
        tree.file("bin/nft", 0o755);
        let relative = OsString::from("bin::.");
        let search = HelperSearch::only(Some(&relative), tree.control.clone());
        assert_eq!(search.find(NetworkHelper::Nft), Err(vec![]));
    }

    /// Not executable, not a regular file, or a link loop: never a helper.
    #[test]
    fn only_executable_regular_files_qualify() {
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        tree.file("bin/nft", 0o644);
        tree.dir("bin/ip", 0o755);
        symlink("slirp4netns", dir.join("slirp4netns")).unwrap();
        let search = tree.search(&[&dir]);
        assert!(search.find(NetworkHelper::Nft).is_err());
        assert!(search.find(NetworkHelper::Ip).is_err());
        assert!(search.find(NetworkHelper::Slirp4netns).is_err());
    }

    /// Outside a test tree, the rule judges every entry from `/`: a directory
    /// owned by another user is refused even though everything above it is
    /// root's. Needs root to give the directory away.
    #[test]
    fn a_directory_another_user_owns_is_refused() {
        if !nix::unistd::geteuid().is_root() {
            ci_skip_tracker::skip_void!("needs root to chown a directory to another user");
        }
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        tree.file("bin/nft", 0o755);
        let root_only = RootControl::for_tests(vec![0], tree.dir.path());
        assert!(root_only.resolve_executable(&dir.join("nft")).is_some());
        std::os::unix::fs::chown(&dir, Some(4242), Some(4242)).expect("chown");
        assert!(root_only.resolve_executable(&dir.join("nft")).is_none());
    }

    /// The production rule refuses anything under a world-writable `/tmp`.
    #[test]
    fn nothing_under_a_world_writable_tmp_qualifies() {
        let dir = tempfile::tempdir().expect("tempdir");
        let bin = dir.path().join("nft");
        std::fs::write(&bin, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        let world_writable_ancestor = bin.ancestors().any(|dir| {
            std::fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir() && m.mode() & 0o002 != 0)
        });
        if !world_writable_ancestor {
            ci_skip_tracker::skip_void!(
                "the temporary directory is not under a world-writable one"
            );
        }
        assert!(RootControl::of_this_process().resolve_executable(&bin).is_none());
    }

    /// The command runs the absolute path with `argv[0]` the helper's name
    /// and nothing of the launcher's environment.
    #[test]
    fn a_helper_runs_with_a_fixed_environment_and_its_own_name() {
        use ah_process_output::ReliableOutput as _;
        let shell = TrustedHelper::unchecked(NetworkHelper::Nft, PathBuf::from("/bin/sh"));
        let output = shell
            .command()
            .expect("an absolute path")
            .args(["-c", "echo \"argv0=$0\"; env"])
            .reliable_output()
            .expect("run /bin/sh");
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("argv0=nft\n"), "{stdout}");
        assert!(
            stdout.contains(&format!("PATH={HELPER_PATH}\n")),
            "{stdout}"
        );
        assert!(stdout.contains("LC_ALL=C\n"), "{stdout}");
        // The shell may add PWD, SHLVL and `_` itself; nothing else may appear.
        for line in stdout.lines().skip(1) {
            let key = line.split('=').next().unwrap_or_default();
            assert!(
                ["PATH", "LC_ALL", "PWD", "SHLVL", "_", "OLDPWD"].contains(&key),
                "unexpected variable in a helper's environment: {line}"
            );
        }
        assert!(helper_command(Path::new("nft"), "nft").is_none());
        let relative = TrustedHelper::unchecked(NetworkHelper::Nft, PathBuf::from("nft"));
        assert!(relative.command().is_err());
    }

    /// The launch's resolution: a missing helper refuses the launch, an
    /// optional `nft` does not.
    #[test]
    fn a_launch_needs_ip_and_slirp4netns_but_not_nft() {
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        tree.file("bin/ip", 0o755);
        let search = tree.search(&[&dir]);
        let helpers = resolve_for_launch(true, false, &search).expect("ip found");
        assert!(helpers.ip.is_some() && helpers.slirp4netns.is_none() && helpers.nft.is_none());
        let err = resolve_for_launch(true, true, &search).expect_err("no slirp4netns");
        assert!(err.to_string().contains("slirp4netns"), "{err}");
        tree.file("bin/slirp4netns", 0o755);
        let helpers = resolve_for_launch(true, true, &search).expect("both found");
        assert!(helpers.nft.is_none());
        let err = helpers.require(NetworkHelper::Nft).expect_err("nft missing");
        assert!(err.to_string().contains("nft (nftables)"), "{err}");
        tree.file("bin/nft", 0o755);
        let helpers = resolve_for_launch(true, true, &search).expect("all found");
        assert_eq!(
            helpers.require(NetworkHelper::Nft).unwrap().path(),
            dir.join("nft")
        );
    }

    /// The setuid helpers' search tries NixOS's wrappers first among the
    /// system directories (the system profile's `newuidmap` has no setuid
    /// bit), then the same ones as the network helpers' search, which never
    /// looks in the wrappers. It searches the same `PATH` and judges every
    /// entry by the same rule as the launcher's search: only root's entries
    /// qualify, never the caller's own (`only_entries_root_controls_qualify`).
    #[test]
    fn newuidmap_search_starts_at_the_nixos_setuid_wrappers() {
        let wrappers = PathBuf::from("/run/wrappers/bin");
        let path = OsStr::new("/home/user/.local/bin:/usr/bin");
        let setuid = HelperSearch::for_setuid_helpers(Some(path));
        let network = HelperSearch::for_launcher(Some(path));
        assert_eq!(setuid.system_dirs.first(), Some(&wrappers));
        assert_eq!(&setuid.system_dirs[1..], network.system_dirs.as_slice());
        assert!(!network.system_dirs.contains(&wrappers));
        assert_eq!(setuid.search_path, network.search_path);
        assert_eq!(
            format!("{:?}", setuid.control),
            format!("{:?}", RootControl::of_this_process())
        );
    }
}
