// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The setuid host helpers the launcher runs outside the sandbox
//! (`newuidmap`, `newgidmap`), found only in fixed, root-controlled system
//! directories and executed by absolute path with a fixed environment.
//!
//! # The hazard (audit SEC-474, SEC-722)
//!
//! The launcher used to execute them by bare name, on the host and outside
//! any sandbox, with its whole environment: `execvp` took the first match on
//! its `PATH`, which then ran as the user (as root, for a root launch). A
//! `PATH` commonly lists directories that the sandboxed agent, or anyone who
//! can get a directory onto it, can fill: `~/.local/bin`, a project's
//! `node_modules/.bin` or `.envrc` directory, a dev shell's `/nix/store`
//! entries (any user with nix-daemon access can put content in the store).
//!
//! # The rule
//!
//! - **Fixed directories only.** The launcher's `PATH` is never searched.
//!   `newuidmap` and `newgidmap` are looked for in [`SETUID_HELPER_DIRS`]
//!   (NixOS's setuid wrappers, then the standard system directories).
//! - **Root-controlled.** A candidate counts only when every entry on the way
//!   to it is controlled by root ([`RootControl`]): each directory, each
//!   symbolic link, and the file itself. Root must own the entry, and nobody
//!   else may write it; a directory may be group-writable only with the
//!   sticky bit. A candidate that fails is refused: the launch that needs it
//!   fails before the sandbox forks, naming it.
//! - **Privileged.** `newuidmap` and `newgidmap` work only setuid root or
//!   with file capabilities (Fedora). A copy with neither, such as NixOS's
//!   system-profile one or any in `/nix/store` (the store holds neither), can
//!   never map anything, so it is never run ([`Privilege`]).
//!
//! The walk ([`RootControl`], [`entry_is_root_controlled`]) is the
//! DNS-hardening unit's (f0c999b21e), moved here unchanged so that both units
//! share one copy.
//!
//! Every helper is executed by its resolved, symbolic-link free path, with
//! `argv[0]` set to its name and an environment of [`HELPER_PATH`] and
//! `LC_ALL=C` only ([`helper_command`]): nothing from the launcher's
//! environment (`LD_PRELOAD`, `LD_LIBRARY_PATH`, ...) changes what it loads.
//!
//! See <https://man7.org/linux/man-pages/man7/path_resolution.7.html>,
//! <https://man7.org/linux/man-pages/man1/newuidmap.1.html> and
//! <https://man7.org/linux/man-pages/man7/capabilities.7.html> ("File
//! capabilities").

use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Component, Path, PathBuf};

use tracing::debug;

/// Where `newuidmap` and `newgidmap` are looked for, in this order: NixOS's
/// setuid wrappers (its system profile's copies carry no privilege), then the
/// standard system directories. `/usr/local` is left out: Debian makes it
/// `root:staff 2775`, which the rule refuses anyway.
pub(crate) const SETUID_HELPER_DIRS: [&str; 5] = [
    "/run/wrappers/bin",
    "/usr/bin",
    "/usr/sbin",
    "/bin",
    "/sbin",
];

/// The whole `PATH` a helper runs with: the system directories only. None of
/// the helpers executes another program, so this is a safe default and not a
/// search path that matters.
pub(crate) const HELPER_PATH: &str = "/run/current-system/sw/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// The most symbolic links one lookup follows, as the kernel's own limit for
/// one path resolution (`path_resolution(7)`).
const MAX_SYMLINK_HOPS: usize = 40;

/// The extended attribute that holds a file's capabilities
/// (`capabilities(7)`, "File capabilities"), NUL-terminated for the syscall.
const CAPABILITY_XATTR: &[u8] = b"security.capability\0";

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

/// A command for the helper `name` resolved before the fork at `resolved`
/// (see [`helper_command`]).
///
/// # Errors
///
/// When nothing was resolved, or `resolved` is not absolute: the helper is
/// then never run, and in particular never by name on a `PATH`.
pub(crate) fn resolved_command(
    resolved: Option<&Path>,
    name: &str,
) -> crate::Result<std::process::Command> {
    let path = resolved.ok_or_else(|| {
        crate::error::Error::Execution(format!(
            "{name} was not resolved before the fork; refusing to run it by name \
             (audit SEC-474, SEC-722)"
        ))
    })?;
    helper_command(path, name).ok_or_else(|| {
        crate::error::Error::Execution(format!(
            "refusing to run {name} from {}: not an absolute path",
            path.display()
        ))
    })
}

/// `paths`, for a message.
pub(crate) fn display_paths(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Whether a helper must carry privilege to be run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Privilege {
    /// For tests: any root-controlled executable will do, which exercises
    /// the root-control walk alone.
    #[cfg(test)]
    NotRequired,
    /// Setuid root, or file capabilities (`newuidmap`, `newgidmap`). One with
    /// neither is skipped, as if absent: it is safe not to run, and could do
    /// nothing if run.
    SetuidRootOrCapabilities,
}

/// Whether the file at the symbolic-link free `path` carries privilege:
/// setuid with `root_uid` as its owner, or file capabilities. The kernel
/// decides at exec whether either takes effect (a setuid file whose owner
/// this user namespace does not map, which reads as the overflow UID, does
/// not); a file with neither never runs privileged.
fn is_privileged(path: &Path, root_uid: u32) -> bool {
    const SETUID: u32 = 0o4000;
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    (meta.uid() == root_uid && meta.mode() & SETUID != 0) || has_file_capabilities(path)
}

/// Whether the file at `path` carries a `security.capability` attribute,
/// which only a process with `CAP_SETFCAP` can set.
fn has_file_capabilities(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt as _;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: both strings are NUL-terminated and outlive the call; a null
    // buffer of size 0 asks only for the attribute's size, and writes nothing.
    let size = unsafe {
        nix::libc::lgetxattr(
            c_path.as_ptr(),
            CAPABILITY_XATTR.as_ptr().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    size > 0
}

/// What a [`HelperSearch`] found for one helper.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Found {
    /// The first candidate that qualifies: its symbolic-link free path.
    Helper(PathBuf),
    /// No candidate qualifies, and none was refused: the helper is not
    /// installed, or only without the privilege it needs.
    Absent,
    /// No candidate qualifies, and these exist but were refused: something
    /// other than root controls the way to them, or they are not executable
    /// regular files. They are never run, and the launch that needs the
    /// helper fails, naming them.
    Refused(Vec<PathBuf>),
}

/// Where and how one kind of host helper is looked for: fixed directories
/// only, never the launcher's `PATH`.
#[derive(Debug, Clone)]
pub(crate) struct HelperSearch {
    /// Searched in this order.
    dirs: Vec<PathBuf>,
    /// The rule every entry on the way to a candidate must pass.
    control: RootControl,
    /// Whether a candidate must carry privilege.
    privilege: Privilege,
    /// The owner a setuid candidate must have: root, but for tests.
    root_uid: u32,
}

impl HelperSearch {
    /// The search for `newuidmap` and `newgidmap`: [`SETUID_HELPER_DIRS`],
    /// root-controlled, setuid root or with file capabilities.
    pub(crate) fn setuid_helpers() -> Self {
        Self {
            dirs: SETUID_HELPER_DIRS.iter().map(PathBuf::from).collect(),
            control: RootControl::of_this_process(),
            privilege: Privilege::SetuidRootOrCapabilities,
            root_uid: 0,
        }
    }

    /// For tests: search `dirs` under `control`, with `root_uid` as the owner
    /// a setuid candidate must have.
    #[cfg(test)]
    pub(crate) fn only(
        dirs: &[&Path],
        control: RootControl,
        privilege: Privilege,
        root_uid: u32,
    ) -> Self {
        Self {
            dirs: dirs.iter().map(|dir| dir.to_path_buf()).collect(),
            control,
            privilege,
            root_uid,
        }
    }

    /// The directories searched, in order, for messages.
    pub(crate) fn dirs(&self) -> String {
        display_paths(&self.dirs)
    }

    /// Look `name` up in the fixed directories, in order. The first
    /// candidate whose whole path root controls and that carries privilege
    /// (unless a test's search requires none) is the helper. Candidates on a path something
    /// else controls are refused, and named if nothing qualifies.
    pub(crate) fn find(&self, name: &str) -> Found {
        let mut refused = Vec::new();
        for dir in &self.dirs {
            let candidate = dir.join(name);
            if std::fs::symlink_metadata(&candidate).is_err() {
                continue;
            }
            match self.control.resolve_executable(&candidate) {
                None => {
                    if !refused.contains(&candidate) {
                        refused.push(candidate);
                    }
                }
                Some(path)
                    if self.privilege == Privilege::SetuidRootOrCapabilities
                        && !is_privileged(&path, self.root_uid) =>
                {
                    debug!(
                        ?path,
                        "{name} is neither setuid root nor has file capabilities: never run"
                    );
                }
                Some(path) => return Found::Helper(path),
            }
        }
        if refused.is_empty() {
            Found::Absent
        } else {
            Found::Refused(refused)
        }
    }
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
pub(crate) mod tests {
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

        /// A search of `dirs` with no privilege required.
        pub(crate) fn search(&self, dirs: &[&Path]) -> HelperSearch {
            HelperSearch::only(dirs, self.control.clone(), Privilege::NotRequired, 0)
        }

        /// A search of `dirs` for setuid helpers, where the user running the
        /// test stands for root.
        pub(crate) fn setuid_search(&self, dirs: &[&Path]) -> HelperSearch {
            HelperSearch::only(
                dirs,
                self.control.clone(),
                Privilege::SetuidRootOrCapabilities,
                nix::unistd::geteuid().as_raw(),
            )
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

    /// A candidate in a directory something other than root can write is
    /// refused, never run. A refused candidate earlier in the list does not
    /// stop a controlled one later.
    #[test]
    fn a_helper_where_root_does_not_control_is_refused() {
        let tree = Tree::new();
        let writable = tree.dir("agent-bin", 0o777);
        let planted = tree.file("agent-bin/newuidmap", 0o755);
        let system = tree.dir("sbin", 0o755);
        assert_eq!(
            tree.search(&[&writable, &system]).find("newuidmap"),
            Found::Refused(vec![planted.clone()])
        );
        let real = tree.file("sbin/newuidmap", 0o755);
        assert_eq!(
            tree.search(&[&writable, &system]).find("newuidmap"),
            Found::Helper(real)
        );
        // Group write without the sticky bit is as bad as world write.
        std::fs::set_permissions(&writable, std::fs::Permissions::from_mode(0o775)).unwrap();
        assert_eq!(
            tree.search(&[&writable]).find("newuidmap"),
            Found::Refused(vec![planted])
        );
    }

    /// A file itself writable by others is refused.
    #[test]
    fn a_helper_others_can_write_is_refused() {
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        let writable = tree.file("bin/newuidmap", 0o777);
        assert_eq!(
            tree.search(&[&dir]).find("newuidmap"),
            Found::Refused(vec![writable])
        );
    }

    /// A link the agent can replace is refused even when it points at a
    /// controlled program: trust comes from the directory entries on the way,
    /// not from the target's owner (the multi-user Nix store lets anyone add
    /// root-owned files).
    #[test]
    fn a_link_in_an_agent_writable_directory_is_refused() {
        let tree = Tree::new();
        let store = tree.dir("store/pkg/bin", 0o755);
        let real = tree.file("store/pkg/bin/newuidmap", 0o755);
        let planted = tree.dir("agent-bin", 0o777);
        symlink(&real, planted.join("newuidmap")).unwrap();
        assert!(matches!(
            tree.search(&[&planted]).find("newuidmap"),
            Found::Refused(_)
        ));
        // The same program found through controlled entries is used.
        assert_eq!(
            tree.search(&[&planted, &store]).find("newuidmap"),
            Found::Helper(real)
        );
    }

    /// Controlled links are followed to the program they lead to, which is
    /// what the launcher executes (the NixOS profile links into the store).
    #[test]
    fn controlled_links_resolve_to_the_program() {
        let tree = Tree::new();
        tree.dir("store/newuidmap/bin", 0o755);
        let real = tree.file("store/newuidmap/bin/newuidmap", 0o555);
        let profile = tree.dir("profile/bin", 0o755);
        // A relative link with `..`, then an absolute one, as a NixOS
        // profile chains them into the store.
        symlink(real.as_path(), tree.dir.path().join("store/newuidmap-link")).unwrap();
        symlink("../../store/newuidmap-link", profile.join("newuidmap")).unwrap();
        let Found::Helper(found) = tree.search(&[&profile]).find("newuidmap") else {
            panic!("the controlled link chain is followed");
        };
        assert_eq!(found, real);
        assert!(!found.components().any(|c| c == Component::ParentDir));
    }

    /// Not executable, not a regular file, or a link loop: never a helper.
    #[test]
    fn only_executable_regular_files_qualify() {
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        tree.file("bin/nft", 0o644);
        tree.dir("bin/ip", 0o755);
        symlink("newuidmap", dir.join("newuidmap")).unwrap();
        let search = tree.search(&[&dir]);
        for name in ["nft", "ip", "newuidmap"] {
            assert!(matches!(search.find(name), Found::Refused(_)), "{name}");
        }
        assert_eq!(search.find("absent"), Found::Absent);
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
        let output = helper_command(Path::new("/bin/sh"), "newuidmap")
            .expect("an absolute path")
            .args(["-c", "echo \"argv0=$0\"; env"])
            .reliable_output()
            .expect("run /bin/sh");
        assert!(output.status.success());
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(stdout.contains("argv0=newuidmap\n"), "{stdout}");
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
        assert!(helper_command(Path::new("newuidmap"), "newuidmap").is_none());
    }

    /// Nothing resolved, or a relative path: nothing runs. Otherwise the
    /// command runs the resolved path, with the fixed environment.
    #[test]
    fn a_helper_never_runs_unresolved() {
        assert!(resolved_command(None, "newuidmap").is_err());
        assert!(resolved_command(Some(Path::new("newuidmap")), "newuidmap").is_err());
        let command = resolved_command(Some(Path::new("/usr/bin/newuidmap")), "newuidmap")
            .expect("an absolute path");
        assert_eq!(command.get_program(), "/usr/bin/newuidmap");
        assert!(
            command
                .get_envs()
                .any(|(key, value)| key == "PATH"
                    && value == Some(std::ffi::OsStr::new(HELPER_PATH)))
        );
    }

    /// The production searches: fixed directories only (no `PATH` reaches
    /// them), judged by this process's root-control rule. The setuid
    /// helpers' search starts at NixOS's setuid wrappers and never looks in
    /// its system profile, whose copies carry no privilege.
    #[test]
    fn newuidmap_searches_fixed_directories_only() {
        let setuid = HelperSearch::setuid_helpers();
        let fixed = |dirs: &[&str]| dirs.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(setuid.dirs, fixed(&SETUID_HELPER_DIRS));
        assert_eq!(setuid.dirs[0], PathBuf::from("/run/wrappers/bin"));
        assert!(!setuid.dirs.contains(&PathBuf::from("/run/current-system/sw/bin")));
        assert_eq!(setuid.privilege, Privilege::SetuidRootOrCapabilities);
        let this_process = RootControl::of_this_process();
        assert_eq!(setuid.root_uid, 0);
        assert_eq!(setuid.control.owners, this_process.owners);
        assert_eq!(setuid.control.vetted, None);
    }

    /// A setuid helper counts only setuid with root as its owner. A copy
    /// without privilege (NixOS's system profile, any `/nix/store` one) is
    /// skipped as if absent, and a privileged one later in the list is used.
    #[test]
    fn newuidmap_needs_setuid_root_or_file_capabilities() {
        let tree = Tree::new();
        let profile = tree.dir("profile/bin", 0o755);
        let plain = tree.file("profile/bin/newuidmap", 0o755);
        assert_eq!(
            tree.setuid_search(&[&profile]).find("newuidmap"),
            Found::Absent
        );
        assert_eq!(
            tree.search(&[&profile]).find("newuidmap"),
            Found::Helper(plain.clone())
        );
        let wrappers = tree.dir("wrappers/bin", 0o755);
        let setuid = tree.file("wrappers/bin/newuidmap", 0o4755);
        assert_eq!(
            tree.setuid_search(&[&profile, &wrappers]).find("newuidmap"),
            Found::Helper(setuid.clone())
        );
        // Setuid, but owned by someone other than root: no privilege.
        let other_root = HelperSearch::only(
            &[&wrappers],
            tree.control.clone(),
            Privilege::SetuidRootOrCapabilities,
            nix::unistd::geteuid().as_raw().wrapping_add(1),
        );
        assert_eq!(other_root.find("newuidmap"), Found::Absent);
        assert!(!has_file_capabilities(&plain));
    }

    /// File capabilities count as privilege (Fedora's `newuidmap` carries
    /// `cap_setuid`). Needs root to set them.
    #[test]
    fn newuidmap_with_file_capabilities_counts() {
        if !nix::unistd::geteuid().is_root() {
            ci_skip_tracker::skip_void!("needs root (CAP_SETFCAP) to set file capabilities");
        }
        let tree = Tree::new();
        let dir = tree.dir("bin", 0o755);
        let file = tree.file("bin/newuidmap", 0o755);
        // `vfs_cap_data` revision 2, effective, permitted `cap_setuid` (7).
        let value: Vec<u8> = [0x0200_0001_u32, 1 << 7, 0, 0, 0]
            .iter()
            .flat_map(|word| word.to_le_bytes())
            .collect();
        use std::os::unix::ffi::OsStrExt as _;
        let c_path = std::ffi::CString::new(file.as_os_str().as_bytes()).unwrap();
        // SAFETY: NUL-terminated strings and a buffer of `value.len()` bytes.
        let set = unsafe {
            nix::libc::lsetxattr(
                c_path.as_ptr(),
                CAPABILITY_XATTR.as_ptr().cast(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        };
        if set != 0 {
            ci_skip_tracker::skip_void!("this filesystem does not take file capabilities");
        }
        assert!(has_file_capabilities(&file));
        assert_eq!(
            tree.setuid_search(&[&dir]).find("newuidmap"),
            Found::Helper(file)
        );
    }
}
