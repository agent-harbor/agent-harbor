// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Pure planning of the sandbox's filesystem write policy.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1 (static-mode
//! write policy) and §16 step 9 (sealing).
//!
//! This module decides *what* the sandbox child must mount, hide, seal and
//! re-open for writing. It performs no system calls, so every decision is unit
//! testable without privileges (and is the main target of the isolation
//! mutation tests). [`crate::mount_api`] carries the plan out inside the
//! sandbox's mount namespace.
//!
//! The invariant it encodes: in static mode the set of writable paths is
//! exactly [`WritePlan::writable`], and nothing on it can re-expose the host
//! (`/` is never writable, overlays never shadow the workspace, hidden paths
//! are applied after overlays). In every posture the host cgroupfs
//! ([`CGROUPFS_DIR`]) is read-only.

use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

/// Directories that static mode overlays with an ephemeral copy-on-write layer
/// by default, relative to `$HOME`, when the corresponding environment
/// variable does not name them. See [`default_tool_cache_dirs`].
///
/// Each entry is `(environment variable, fallback relative to $HOME)`. The
/// environment variable wins when it is set to an absolute path.
pub const DEFAULT_TOOL_CACHE_DIRS: &[(Option<&str>, &str)] = &[
    (Some("XDG_CACHE_HOME"), ".cache"),
    (Some("CARGO_HOME"), ".cargo"),
    (Some("RUSTUP_HOME"), ".rustup"),
    (Some("GOPATH"), "go"),
    (None, ".npm"),
    (None, ".yarn"),
    (None, ".bun"),
    (None, ".pnpm-store"),
    (None, ".gradle"),
    (None, ".m2"),
];

/// Host D-Bus system bus directory, hidden in every posture (§5.4.1).
pub const SYSTEM_BUS_DIR: &str = "/run/dbus";

/// The host's `/run`, hidden in every posture (§5.4.1, "Root-run daemons are
/// hidden"). It holds the sockets of the machine's root-run daemons — Podman's
/// and Docker's, containerd's, libvirt's, Incus's, systemd's
/// `io.systemd.Manager` — and keeping the caller's supplementary groups keeps
/// them usable from inside the sandbox: each is a root-equivalent way to start
/// a process on the host. Only [`HOST_RUN_KEPT`] (and the sandbox's own
/// endpoints) stay visible below it.
pub const HOST_RUN_DIR: &str = "/run";

/// What stays visible of the host's [`HOST_RUN_DIR`], as the host has it (a
/// symlink stays a symlink). None of these is a way to start a process:
///
/// - `current-system`, `booted-system`: the NixOS system profile (`PATH`).
/// - `wrappers`: NixOS's setuid wrappers (`newuidmap`/`newgidmap` for rootless
///   containers, `fusermount3`); `NO_NEW_PRIVS` makes them run unprivileged.
/// - `opengl-driver`, `opengl-driver-32`: NixOS's GPU driver libraries.
/// - `nscd`: the name-service cache, which only answers lookups (NixOS
///   resolves users and hosts through it).
/// - `cdi`: Container Device Interface specifications (files) that rootless
///   containers use to reach GPUs.
///
/// The resolver configuration `/etc/resolv.conf` points into `/run` on some
/// hosts is kept as well, through [`PolicyInputs::kept_host_paths`].
pub const HOST_RUN_KEPT: &[&str] = &[
    "/run/current-system",
    "/run/booted-system",
    "/run/wrappers",
    "/run/opengl-driver",
    "/run/opengl-driver-32",
    "/run/nscd",
    "/run/cdi",
];

/// Directories outside [`HOST_RUN_DIR`] that hold the socket of a root-run
/// container or VM daemon, hidden in every posture like `/run` itself.
pub const HOST_DAEMON_DIRS: &[&str] =
    &["/var/lib/incus", "/var/lib/lxd", "/var/snap/lxd/common/lxd"];

/// The host's cgroup filesystem, read-only in every posture
/// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.1, §10, §11).
///
/// The sandbox's own delegated `sbx-<uuid>/` cgroup holds its limits
/// (`memory.max`, `pids.max`, `cpu.max`, ...), and the launcher creates it,
/// like the rest of its delegated scope, as the caller, whom the workload
/// runs as. File permissions therefore do not stop the workload: with a
/// writable cgroupfs it could lift its own limits, or write its PID into the
/// `cgroup.procs` of another cgroup of the scope and leave its own. Static
/// mode seals it with the rest of the tree; dynamic mode adds it to
/// [`WritePlan::readonly_paths`] whatever read-only paths the caller asks
/// for. Recursively: on a cgroup v1 or hybrid host the hierarchies are
/// mounted below it. A sandbox that allows nesting gets a fresh, delegated
/// `cgroup2` mounted over it once the tree is sealed (§31.2); that is a new
/// mount, not this one re-opened.
pub const CGROUPFS_DIR: &str = "/sys/fs/cgroup";

/// Error produced when the policy inputs are inconsistent or unsafe.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// A path in the policy is relative or contains `.`/`..` components.
    #[error("sandbox policy path must be absolute and normalized: {0}")]
    NotNormalized(String),
    /// A writable carve-out would make the whole tree writable again.
    #[error("the filesystem root cannot be a writable sandbox path")]
    RootWritable,
}

/// Everything the planner needs to know about one sandbox launch.
#[derive(Debug, Clone, Default)]
pub struct PolicyInputs {
    /// Static (default-deny) mode. Dynamic mode applies `readonly_paths`, and
    /// like static mode hides the session IPC directories and seals the
    /// endpoint directories.
    pub static_mode: bool,
    /// The workload's working directory (the workspace).
    pub working_dir: Option<PathBuf>,
    /// Targets of the read-write bind mounts (workspace, `--mount-rw`).
    pub bind_targets: Vec<PathBuf>,
    /// Requested copy-on-write overlays (`--overlay` plus the default tool
    /// caches). Only directories that exist should be passed.
    pub overlay_paths: Vec<PathBuf>,
    /// Paths to seal read-only in dynamic mode. The plan seals
    /// [`CGROUPFS_DIR`] as well, whether or not it is listed here.
    pub readonly_paths: Vec<PathBuf>,
    /// Paths to hide in static mode (`--blacklist`).
    pub blacklist_paths: Vec<PathBuf>,
    /// Whether the private `/tmp` (and, in static mode, `/dev/shm`) is mounted.
    pub private_tmp: bool,
    /// Host session runtime directories (`/run/user/<uid>`, `$XDG_RUNTIME_DIR`).
    pub session_runtime_dirs: Vec<PathBuf>,
    /// Sandbox-owned endpoints that must stay reachable even when they live
    /// under a hidden session directory.
    pub preserved_ipc_paths: Vec<PathBuf>,
    /// Directories holding Agent Harbor endpoints the workload connects to
    /// (the task-manager socket's, the command-trace socket's, ...). See
    /// [`WritePlan::ipc_endpoint_dirs`].
    pub ipc_endpoint_dirs: Vec<PathBuf>,
    /// Host paths below [`HOST_RUN_DIR`] to keep visible besides
    /// [`HOST_RUN_KEPT`] (the target of `/etc/resolv.conf`). See
    /// [`WritePlan::kept_host_paths`].
    pub kept_host_paths: Vec<PathBuf>,
}

/// Why a requested overlay was not mounted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OverlaySkip {
    /// It equals or contains the workspace or a bind target, which it would shadow.
    WouldShadowMount(PathBuf),
    /// It lies inside another overlay that is already mounted.
    NestedInOverlay(PathBuf),
}

/// The concrete actions for the sandbox child.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WritePlan {
    /// Seal the entire mount tree read-only (static mode).
    pub seal_root: bool,
    /// Individually sealed paths, each recursively (dynamic mode: the
    /// caller's `readonly_paths`, then [`CGROUPFS_DIR`]). Empty in static
    /// mode, which seals the whole tree.
    pub readonly_paths: Vec<PathBuf>,
    /// Overlays to mount, outermost first.
    pub overlays: Vec<PathBuf>,
    /// Overlays that were requested but skipped, with the reason.
    pub skipped_overlays: Vec<(PathBuf, OverlaySkip)>,
    /// Paths hidden behind an empty mount (blacklist).
    pub hidden_paths: Vec<PathBuf>,
    /// Host IPC directories hidden behind an empty tmpfs, in order. A later
    /// one may contain an earlier one ([`HOST_RUN_DIR`] comes last and
    /// contains the session runtime directories); hiding it carries the
    /// earlier ones' empty mounts across.
    pub hidden_ipc_dirs: Vec<PathBuf>,
    /// Host paths below a hidden IPC directory that stay visible as the host
    /// has them ([`HOST_RUN_KEPT`] and [`PolicyInputs::kept_host_paths`]):
    /// a symlink is recreated, anything else is carried across. A kept path
    /// that contains or lies within another hidden directory (a session
    /// runtime directory, the system bus) is dropped.
    pub kept_host_paths: Vec<PathBuf>,
    /// Sandbox endpoints carried across the hidden IPC directories.
    pub preserved_ipc_paths: Vec<PathBuf>,
    /// Agent Harbor endpoint directories, carried across every covering mount
    /// (private `/tmp`, hidden IPC directories) and sealed read-only last, in
    /// every posture: the workload can `connect(2)` to the sockets in them
    /// but cannot bind, replace or unlink one, so it cannot squat the path an
    /// unsandboxed client connects to.
    pub ipc_endpoint_dirs: Vec<PathBuf>,
    /// Requested endpoint directories that were not carried, because carrying
    /// one would re-expose or seal something it must not (see
    /// [`plan_write_policy`]). Their endpoints are unreachable: the safe
    /// direction.
    pub skipped_ipc_endpoint_dirs: Vec<PathBuf>,
    /// Mount a private `/dev/shm`.
    pub private_dev_shm: bool,
    /// The complete set of writable mounts after sealing. Empty unless
    /// `seal_root`.
    pub writable: Vec<PathBuf>,
}

impl WritePlan {
    /// True when `path` is inside (or equal to) one of the writable areas.
    /// Without [`Self::seal_root`] (dynamic mode) that is every path not
    /// inside (or equal to) one of [`Self::readonly_paths`].
    pub fn allows_write(&self, path: &Path) -> bool {
        if !self.seal_root {
            return !self.readonly_paths.iter().any(|r| path.starts_with(r));
        }
        self.writable.iter().any(|w| path.starts_with(w))
    }

    /// Whether `subdir`, a subdirectory found in one of the carried
    /// [`Self::ipc_endpoint_dirs`], is hidden in the sandbox: it is, unless
    /// it is (or contains) an endpoint directory or preserved endpoint of
    /// this launch. The shared directory of the task-manager socket holds
    /// every session's own scoped endpoint directories (`rec-*`, `trace-*`,
    /// `fork-*`, ...); a sandbox reaches only its own.
    pub fn hides_endpoint_subdir(&self, subdir: &Path) -> bool {
        !self
            .ipc_endpoint_dirs
            .iter()
            .chain(&self.preserved_ipc_paths)
            .any(|kept| kept.starts_with(subdir))
    }

    /// The areas to re-open after sealing, given the overlays that actually
    /// mounted. A planned overlay that failed to mount is dropped: re-opening
    /// its path would make the **host** directory writable instead of an
    /// ephemeral layer over it.
    pub fn writable_after_overlays(&self, mounted_overlays: &[PathBuf]) -> Vec<PathBuf> {
        self.writable
            .iter()
            .filter(|w| !self.overlays.contains(w) || mounted_overlays.contains(w))
            .cloned()
            .collect()
    }
}

/// True when `path` is absolute and has no `..` components (interior `.`
/// components are folded away by [`Path::components`]).
///
/// An absolute Windows path starts with a [`Component::Prefix`] (the drive
/// `C:` or a UNC share) before its root, so a prefix belongs to a normalized
/// absolute path too; on Unix there is never one. Without it every Windows
/// path was refused, and a caller that runs on every platform (the developer
/// caches an agent in an AH-managed home inherits, `ah-cli`'s
/// `managed_home_env`) silently dropped every value there.
pub fn is_normalized_absolute(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|c| {
            matches!(
                c,
                Component::Prefix(_) | Component::RootDir | Component::Normal(_)
            )
        })
}

fn check_normalized(path: &Path) -> Result<(), PolicyError> {
    if is_normalized_absolute(path) {
        Ok(())
    } else {
        Err(PolicyError::NotNormalized(path.display().to_string()))
    }
}

/// Removes duplicates while keeping the first occurrence's order.
fn dedup_ordered(paths: impl IntoIterator<Item = PathBuf>) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    paths.into_iter().filter(|p| seen.insert(p.clone())).collect()
}

/// Decide the write policy for one launch. See the module docs.
pub fn plan_write_policy(inputs: &PolicyInputs) -> Result<WritePlan, PolicyError> {
    let all_inputs = inputs
        .working_dir
        .iter()
        .chain(&inputs.bind_targets)
        .chain(&inputs.overlay_paths)
        .chain(&inputs.readonly_paths)
        .chain(&inputs.blacklist_paths)
        .chain(&inputs.session_runtime_dirs)
        .chain(&inputs.preserved_ipc_paths)
        .chain(&inputs.kept_host_paths);
    for path in all_inputs {
        check_normalized(path)?;
    }

    let mounts: Vec<&PathBuf> = inputs.working_dir.iter().chain(&inputs.bind_targets).collect();
    if mounts.iter().any(|p| p.as_path() == Path::new("/")) {
        return Err(PolicyError::RootWritable);
    }

    // Host session IPC is hidden in every posture (§5.4.1, "Host session IPC
    // is hidden"): a writable or read-only view alike lets `connect(2)` reach
    // the user bus, through which `systemd-run --user` starts a process on
    // the host, outside the sandbox. So are the root-run daemons' sockets
    // ("Root-run daemons are hidden"), `/run` last: hiding it carries the
    // empty mounts of the ones below it.
    let mut ipc_dirs = inputs.session_runtime_dirs.clone();
    ipc_dirs.push(PathBuf::from(SYSTEM_BUS_DIR));
    ipc_dirs.extend(HOST_DAEMON_DIRS.iter().map(PathBuf::from));
    ipc_dirs.push(PathBuf::from(HOST_RUN_DIR));
    let hidden_ipc_dirs = dedup_ordered(ipc_dirs);
    let run = Path::new(HOST_RUN_DIR);
    let kept_host_paths = dedup_ordered(
        HOST_RUN_KEPT
            .iter()
            .map(PathBuf::from)
            .chain(inputs.kept_host_paths.iter().cloned())
            .filter(|k| {
                k.starts_with(run)
                    && k.as_path() != run
                    && !hidden_ipc_dirs
                        .iter()
                        .filter(|h| h.as_path() != run)
                        .any(|h| h.starts_with(k) || k.starts_with(h))
            }),
    );

    // An endpoint directory is carried, so it must not contain anything the
    // plan covers or keeps writable — carrying it would re-expose a hidden
    // directory or the host `/tmp`, and sealing it would seal the workspace —
    // nor lie inside a blacklisted path it would re-expose.
    let protected: Vec<PathBuf> = mounts
        .iter()
        .map(|p| (*p).clone())
        .chain(hidden_ipc_dirs.iter().cloned())
        .chain(["/tmp", "/dev", "/dev/shm", "/proc"].map(PathBuf::from))
        .collect();
    let (ipc_endpoint_dirs, skipped_ipc_endpoint_dirs): (Vec<PathBuf>, Vec<PathBuf>) =
        dedup_ordered(inputs.ipc_endpoint_dirs.iter().cloned())
            .into_iter()
            .partition(|dir| {
                is_normalized_absolute(dir)
                    && !protected.iter().any(|p| p.starts_with(dir))
                    && !inputs.blacklist_paths.iter().any(|b| dir.starts_with(b))
            });
    let preserved_ipc_paths = dedup_ordered(
        inputs
            .preserved_ipc_paths
            .iter()
            .chain(&ipc_endpoint_dirs)
            .filter(|p| hidden_ipc_dirs.iter().any(|h| p.starts_with(h)))
            .cloned(),
    );

    if !inputs.static_mode {
        // The host cgroupfs is sealed in this posture too, whatever the
        // caller's list says (see [`CGROUPFS_DIR`]). `sandbox-core` seals the
        // read-only paths after every bind it makes in this posture
        // (`seal_tree`), and the plan re-opens nothing, so no workspace or
        // `--mount-rw` at, above or below it makes it writable again.
        let readonly_paths =
            inputs.readonly_paths.iter().cloned().chain([PathBuf::from(CGROUPFS_DIR)]);
        return Ok(WritePlan {
            readonly_paths: dedup_ordered(readonly_paths),
            hidden_ipc_dirs,
            kept_host_paths,
            preserved_ipc_paths,
            ipc_endpoint_dirs,
            skipped_ipc_endpoint_dirs,
            ..WritePlan::default()
        });
    }

    // Overlays: outermost first so nesting is detected against already-chosen
    // overlays regardless of the order they were requested in.
    let mut requested = dedup_ordered(inputs.overlay_paths.iter().cloned());
    requested.sort_by_key(|p| p.components().count());
    let mut overlays: Vec<PathBuf> = Vec::new();
    let mut skipped_overlays = Vec::new();
    for overlay in requested {
        if let Some(mount) = mounts.iter().find(|m| m.starts_with(&overlay)) {
            skipped_overlays.push((overlay, OverlaySkip::WouldShadowMount((*mount).clone())));
        } else if let Some(outer) = overlays.iter().find(|o| overlay.starts_with(o)) {
            let outer = outer.clone();
            skipped_overlays.push((overlay, OverlaySkip::NestedInOverlay(outer)));
        } else {
            overlays.push(overlay);
        }
    }
    if overlays.iter().any(|o| o.as_path() == Path::new("/")) {
        return Err(PolicyError::RootWritable);
    }

    let mut writable: Vec<PathBuf> = mounts.iter().map(|p| (*p).clone()).collect();
    writable.extend(overlays.iter().cloned());
    writable.push(PathBuf::from("/proc"));
    if inputs.private_tmp {
        writable.push(PathBuf::from("/tmp"));
        writable.push(PathBuf::from("/dev/shm"));
    }
    // Deliberately absent: [`CGROUPFS_DIR`]. The delegated `sbx-*` directory
    // holds the sandbox's own limits (`memory.max`, `pids.max`, ...) and is
    // owned by the caller, so a writable cgroupfs would let the workload lift
    // its limits or migrate out of its cgroup.

    Ok(WritePlan {
        seal_root: true,
        readonly_paths: Vec::new(),
        overlays,
        skipped_overlays,
        hidden_paths: dedup_ordered(inputs.blacklist_paths.iter().cloned()),
        hidden_ipc_dirs,
        kept_host_paths,
        preserved_ipc_paths,
        ipc_endpoint_dirs,
        skipped_ipc_endpoint_dirs,
        private_dev_shm: inputs.private_tmp,
        writable: dedup_ordered(writable),
    })
}

/// The default tool-cache directories for `home`, resolved through `env`.
///
/// An environment variable only overrides the default when it holds an
/// absolute, normalized path; anything else (unset, empty, relative) falls
/// back to the `$HOME`-relative default. Existence is not checked here.
pub fn default_tool_cache_dirs(home: &Path, env: impl Fn(&str) -> Option<String>) -> Vec<PathBuf> {
    let dirs = DEFAULT_TOOL_CACHE_DIRS.iter().map(|(var, fallback)| {
        var.and_then(&env)
            .map(PathBuf::from)
            .filter(|p| is_normalized_absolute(p))
            .unwrap_or_else(|| home.join(fallback))
    });
    dedup_ordered(dirs)
}

/// The host session runtime directories to hide for a host `uid`: always
/// `/run/user/<uid>`, plus `xdg_runtime_dir` when it is a different absolute
/// path.
pub fn session_runtime_dirs(uid: u32, xdg_runtime_dir: Option<&str>) -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from(format!("/run/user/{uid}"))];
    if let Some(xdg) = xdg_runtime_dir.map(PathBuf::from) {
        if is_normalized_absolute(&xdg) && xdg != Path::new("/") {
            dirs.push(xdg);
        }
    }
    dedup_ordered(dirs)
}

// The planner's inputs are POSIX paths (`/home/...`), which are not absolute
// on Windows.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    fn static_inputs() -> PolicyInputs {
        PolicyInputs {
            static_mode: true,
            working_dir: Some(p("/home/u/proj")),
            bind_targets: vec![p("/home/u/proj")],
            private_tmp: true,
            session_runtime_dirs: vec![p("/run/user/1000")],
            ..PolicyInputs::default()
        }
    }

    /// The writable set is exactly workspace + /proc + private /tmp + /dev/shm;
    /// $HOME, the workspace parent and every other host path stay sealed.
    #[test]
    fn static_mode_writable_set_is_closed() {
        let plan = plan_write_policy(&static_inputs()).unwrap();
        assert!(plan.seal_root);
        assert_eq!(
            plan.writable,
            vec![p("/home/u/proj"), p("/proc"), p("/tmp"), p("/dev/shm")]
        );
        for denied in [
            "/home/u",
            "/home/u/.bashrc",
            "/home",
            "/srv/x",
            "/nix/var/x",
            "/var/tmp/x",
            "/",
        ] {
            assert!(
                !plan.allows_write(Path::new(denied)),
                "{denied} must be sealed"
            );
        }
        for allowed in [
            "/home/u/proj",
            "/home/u/proj/src/a.rs",
            "/tmp/x",
            "/dev/shm/x",
            "/proc/self/x",
        ] {
            assert!(
                plan.allows_write(Path::new(allowed)),
                "{allowed} must be writable"
            );
        }
        // A sibling that merely shares a name prefix is not inside the workspace.
        assert!(!plan.allows_write(Path::new("/home/u/project-evil")));
    }

    /// Without a private /tmp (`--tmpfs-size 0`) the host /tmp stays sealed and
    /// no /dev/shm is mounted.
    #[test]
    fn static_mode_without_private_tmp_seals_host_tmp() {
        let inputs = PolicyInputs {
            private_tmp: false,
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert!(!plan.private_dev_shm);
        assert!(!plan.allows_write(Path::new("/tmp/x")));
        assert!(!plan.allows_write(Path::new("/dev/shm/x")));
    }

    /// Dynamic mode never seals the root, and of the static-mode measures
    /// carries only the readonly list, to which it adds the host cgroupfs
    /// (see `every_posture_seals_cgroupfs`), and the IPC hiding (see
    /// `every_posture_hides_session_ipc`).
    #[test]
    fn dynamic_mode_only_applies_readonly_paths() {
        let inputs = PolicyInputs {
            static_mode: false,
            readonly_paths: vec![p("/etc"), p("/usr"), p("/etc")],
            overlay_paths: vec![p("/home/u/.cache")],
            blacklist_paths: vec![p("/home/u/secret")],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert!(!plan.seal_root);
        assert_eq!(
            plan.readonly_paths,
            vec![p("/etc"), p("/usr"), p("/sys/fs/cgroup")]
        );
        assert!(plan.overlays.is_empty());
        assert!(plan.hidden_paths.is_empty());
        assert!(plan.writable.is_empty());
        assert!(!plan.private_dev_shm);
        assert!(plan.allows_write(Path::new("/home/u/x")));
        // A read-only path is not writable, nor is anything below it; a
        // sibling that merely shares a name prefix is.
        for sealed in ["/etc", "/etc/hosts", "/usr/bin/env"] {
            assert!(
                !plan.allows_write(Path::new(sealed)),
                "{sealed} is writable"
            );
        }
        assert!(plan.allows_write(Path::new("/etcetera/x")));
    }

    /// Files of the host cgroupfs that a sandbox workload must never write
    /// (§5.4.1, §10, §11): the limits of the sandbox's own delegated
    /// `sbx-<uuid>/` cgroup, and the `cgroup.procs` files through which it
    /// could move itself out of it. Those of the delegated scope belong to
    /// the caller, whom the workload runs as, so file permissions do not stop
    /// the write; the last ones, above the scope, stand for the rest of the
    /// hierarchy.
    const CGROUP_FILES: &[&str] = &[
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/ah-sandbox-7-u.scope/sbx-u/memory.max",
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/ah-sandbox-7-u.scope/sbx-u/pids.max",
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/ah-sandbox-7-u.scope/sbx-u/cpu.max",
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/ah-sandbox-7-u.scope/sbx-u/cgroup.procs",
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/app.slice/ah-sandbox-7-u.scope/ah-supervisor/cgroup.procs",
        "/sys/fs/cgroup/user.slice/user-1000.slice/user@1000.service/cgroup.procs",
        "/sys/fs/cgroup/cgroup.procs",
        "/sys/fs/cgroup",
    ];

    /// Asserts that `plan` keeps the host cgroupfs read-only: the plan seals
    /// the whole tree or a read-only path at or above `/sys/fs/cgroup`, and
    /// no area it makes writable again (a re-opened area, an overlay) lies
    /// at, above or below it.
    fn assert_cgroupfs_sealed(plan: &WritePlan, context: &str) {
        let cgroupfs = Path::new("/sys/fs/cgroup");
        assert!(
            plan.seal_root || plan.readonly_paths.iter().any(|r| cgroupfs.starts_with(r)),
            "{context}: nothing in the plan seals {}: {plan:?}",
            cgroupfs.display()
        );
        for area in plan.writable.iter().chain(&plan.overlays) {
            assert!(
                !area.starts_with(cgroupfs) && !cgroupfs.starts_with(area),
                "{context}: {} re-opens {}",
                area.display(),
                cgroupfs.display()
            );
        }
        for file in CGROUP_FILES {
            assert!(
                !plan.allows_write(Path::new(file)),
                "{context}: {file} must be sealed"
            );
        }
    }

    /// Issue 2026-12-10, "In the default dynamic mode a Linux sandbox
    /// workload can lift its own cgroup limits and leave its cgroup, because
    /// /sys/fs/cgroup stays writable": only the static plan sealed cgroupfs;
    /// the dynamic plan, the default posture of `ah sandbox` and `ah agent
    /// start`, sealed nothing but the caller's `readonly_paths` (by default
    /// `/etc`, `/usr`, `/bin`, `/sbin`, `/lib`, `/lib64`). Every posture
    /// seals it, whatever `readonly_paths` the caller asks for.
    #[test]
    fn every_posture_seals_cgroupfs() {
        let caller_readonly_paths = [
            // `FilesystemConfig::default()`'s, which `ah sandbox` keeps.
            ["/etc", "/usr", "/bin", "/sbin", "/lib", "/lib64"].map(p).to_vec(),
            Vec::new(),
            vec![p("/opt/tools")],
        ];
        for static_mode in [true, false] {
            for readonly_paths in &caller_readonly_paths {
                let inputs = PolicyInputs {
                    static_mode,
                    readonly_paths: readonly_paths.clone(),
                    ..static_inputs()
                };
                let plan = plan_write_policy(&inputs).unwrap();
                assert_cgroupfs_sealed(
                    &plan,
                    &format!("static_mode={static_mode}, readonly_paths={readonly_paths:?}"),
                );
                if !static_mode {
                    // The caller's paths are sealed as asked, in their order.
                    assert_eq!(
                        plan.readonly_paths[..readonly_paths.len()],
                        readonly_paths[..],
                        "the caller's read-only paths come first, unchanged"
                    );
                }
            }
        }
    }

    /// No input re-opens cgroupfs in dynamic mode: not a workspace or a
    /// `--mount-rw` bind at, above or below it (dynamic mode seals its
    /// read-only paths after every bind, `sandbox-core`'s `seal_tree`), not
    /// an overlay (dynamic mode mounts none), not a caller list that already
    /// names it or a path around it (sealed once, or both: harmless).
    #[test]
    fn no_dynamic_mode_input_re_opens_cgroupfs() {
        let adversarial = [
            PolicyInputs {
                static_mode: false,
                working_dir: Some(p("/sys/fs/cgroup/user.slice")),
                bind_targets: vec![p("/sys/fs/cgroup"), p("/sys"), p("/sys/fs/cgroup/x")],
                overlay_paths: vec![p("/sys/fs/cgroup"), p("/sys/fs"), p("/sys")],
                ipc_endpoint_dirs: vec![p("/sys/fs/cgroup/ah")],
                ..static_inputs()
            },
            PolicyInputs {
                static_mode: false,
                readonly_paths: vec![p("/sys/fs/cgroup"), p("/etc")],
                ..static_inputs()
            },
            PolicyInputs {
                static_mode: false,
                readonly_paths: vec![p("/sys")],
                ..static_inputs()
            },
        ];
        for inputs in adversarial {
            let plan = plan_write_policy(&inputs).unwrap();
            assert_cgroupfs_sealed(&plan, &format!("{inputs:?}"));
            assert!(!plan.seal_root);
            assert!(plan.writable.is_empty() && plan.overlays.is_empty());
            assert!(
                plan.readonly_paths
                    .iter()
                    .filter(|r| r.as_path() == Path::new("/sys/fs/cgroup"))
                    .count()
                    <= 1,
                "sealed once: {:?}",
                plan.readonly_paths
            );
        }
    }

    /// Static mode hides the session runtime dirs and the system bus, and only
    /// preserves sandbox endpoints that are actually under a hidden dir.
    #[test]
    fn static_mode_hides_session_ipc() {
        let inputs = PolicyInputs {
            session_runtime_dirs: vec![p("/run/user/1000"), p("/run/user/1000")],
            preserved_ipc_paths: vec![
                p("/run/user/1000/agentfs-interpose/rt"),
                p("/var/run/other.sock"),
            ],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert_eq!(
            plan.hidden_ipc_dirs,
            [p("/run/user/1000"), p("/run/dbus")]
                .into_iter()
                .chain(HOST_DAEMON_DIRS.iter().map(PathBuf::from))
                .chain([p("/run")])
                .collect::<Vec<_>>()
        );
        assert_eq!(
            plan.preserved_ipc_paths,
            vec![p("/run/user/1000/agentfs-interpose/rt")]
        );
    }

    /// W1 host review of 68cdafdf8, item 3: from a dynamic-posture sandbox
    /// (`ah agent start`'s, and plain `ah sandbox`'s) `systemd-run --user`
    /// reached the host over the user bus. Every posture hides the session
    /// runtime directories and the system bus, like static mode.
    #[test]
    fn every_posture_hides_session_ipc() {
        for static_mode in [true, false] {
            let inputs = PolicyInputs {
                static_mode,
                session_runtime_dirs: vec![p("/run/user/1000"), p("/run/user/1000/alt")],
                preserved_ipc_paths: vec![p("/run/user/1000/agentfs-interpose/rt")],
                ..static_inputs()
            };
            let plan = plan_write_policy(&inputs).unwrap();
            assert_eq!(
                plan.hidden_ipc_dirs,
                [p("/run/user/1000"), p("/run/user/1000/alt"), p("/run/dbus")]
                    .into_iter()
                    .chain(HOST_DAEMON_DIRS.iter().map(PathBuf::from))
                    .chain([p("/run")])
                    .collect::<Vec<_>>(),
                "static_mode={static_mode}"
            );
            assert_eq!(
                plan.preserved_ipc_paths,
                vec![p("/run/user/1000/agentfs-interpose/rt")],
                "static_mode={static_mode}"
            );
        }
    }

    /// W1 host review round 3 of 397298971, item 2: the root-run Podman,
    /// Incus and libvirt daemons and systemd's `io.systemd.Manager` were
    /// reachable from every posture. Every posture hides `/run` (last, so the
    /// session directories' empty mounts are carried across) and the daemon
    /// directories elsewhere, keeping only the listed `/run` entries and the
    /// resolver configuration — never a hidden directory or a path around one.
    #[test]
    fn every_posture_hides_root_run_daemons() {
        for static_mode in [true, false] {
            let inputs = PolicyInputs {
                static_mode,
                kept_host_paths: vec![
                    p("/run/systemd/resolve/stub-resolv.conf"),
                    // Each would re-expose (part of) a hidden directory.
                    p("/run/user/1000/bus"),
                    p("/run/user"),
                    p("/run/dbus/system_bus_socket"),
                    p("/run"),
                    // Outside `/run`: not the planner's to keep.
                    p("/var/lib/incus/unix.socket"),
                    p("/etc/resolv.conf"),
                ],
                ..static_inputs()
            };
            let plan = plan_write_policy(&inputs).unwrap();
            for daemon in [
                "/run/podman/podman.sock",
                "/run/docker.sock",
                "/run/containerd/containerd.sock",
                "/run/libvirt/libvirt-sock",
                "/run/systemd/io.systemd.Manager",
                "/run/systemd/private",
                "/var/lib/incus/unix.socket",
                "/var/lib/lxd/unix.socket",
                "/var/snap/lxd/common/lxd/unix.socket",
            ] {
                let daemon = Path::new(daemon);
                assert!(
                    plan.hidden_ipc_dirs.iter().any(|h| daemon.starts_with(h)),
                    "static_mode={static_mode}: {} is not hidden",
                    daemon.display()
                );
                assert!(
                    !plan.kept_host_paths.iter().any(|k| daemon.starts_with(k)),
                    "static_mode={static_mode}: {} is kept",
                    daemon.display()
                );
            }
            assert_eq!(
                plan.hidden_ipc_dirs.last(),
                Some(&p("/run")),
                "static_mode={static_mode}: /run must be hidden after what lies below it"
            );
            assert_eq!(
                plan.kept_host_paths,
                HOST_RUN_KEPT
                    .iter()
                    .map(PathBuf::from)
                    .chain([p("/run/systemd/resolve/stub-resolv.conf")])
                    .collect::<Vec<_>>(),
                "static_mode={static_mode}"
            );
        }
    }

    /// W1 host review of 68cdafdf8, item 2: a sandboxed process bound a
    /// listener in the directory of the task manager's socket. Agent Harbor
    /// endpoint directories are carried (so the workload can still connect)
    /// and sealed read-only in every posture; one whose carrying would
    /// re-expose a hidden directory, the host `/tmp` or a blacklisted path,
    /// or whose sealing would seal the workspace, is not carried at all.
    #[test]
    fn endpoint_dirs_are_carried_read_only_unless_that_would_expose_or_seal_too_much() {
        for static_mode in [true, false] {
            let inputs = PolicyInputs {
                static_mode,
                blacklist_paths: vec![p("/home/u/secret")],
                ipc_endpoint_dirs: vec![
                    p("/run/user/1000/ah"),
                    p("/tmp/ah-sock-x"),
                    p("/home/u/sockets"),
                    // Too broad: each would undo a hidden or private mount.
                    p("/run/user/1000"),
                    p("/run/user"),
                    p("/tmp"),
                    p("/"),
                    p("/run"),
                    // Would seal the workspace.
                    p("/home/u"),
                    p("/home/u/proj"),
                    // Would re-expose a blacklisted path.
                    p("/home/u/secret/sockets"),
                    p("relative"),
                ],
                ..static_inputs()
            };
            let plan = plan_write_policy(&inputs).unwrap();
            assert_eq!(
                plan.ipc_endpoint_dirs,
                vec![
                    p("/run/user/1000/ah"),
                    p("/tmp/ah-sock-x"),
                    p("/home/u/sockets")
                ],
                "static_mode={static_mode}"
            );
            assert_eq!(
                plan.skipped_ipc_endpoint_dirs.len(),
                9,
                "static_mode={static_mode}"
            );
            assert!(
                plan.preserved_ipc_paths.contains(&p("/run/user/1000/ah")),
                "an endpoint dir under a hidden directory is carried across it"
            );
            // None of them is ever a writable area.
            for dir in &plan.ipc_endpoint_dirs {
                assert!(!plan.writable.contains(dir), "{}", dir.display());
            }
        }
    }

    /// W1 host review round 3 of 397298971: other sessions' `fork-*`,
    /// `rec-*` and `trace-*` endpoint directories were reachable in the
    /// carried task-manager socket directory. Only this launch's own endpoint
    /// directories (and what leads to them) stay.
    #[test]
    fn only_this_launchs_endpoint_subdirectories_stay() {
        let inputs = PolicyInputs {
            ipc_endpoint_dirs: vec![
                p("/run/user/1000/ah"),
                p("/run/user/1000/ah/fork-own"),
                p("/run/user/1000/ah/nested/rec-own"),
            ],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        for own in ["/run/user/1000/ah/fork-own", "/run/user/1000/ah/nested"] {
            assert!(!plan.hides_endpoint_subdir(Path::new(own)), "{own}");
        }
        for foreign in [
            "/run/user/1000/ah/fork-other",
            "/run/user/1000/ah/rec-other",
            "/run/user/1000/ah/trace-other",
            "/run/user/1000/ah/fork-own-not",
        ] {
            assert!(plan.hides_endpoint_subdir(Path::new(foreign)), "{foreign}");
        }
    }

    /// Overlays that would shadow the workspace or a rw bind are skipped;
    /// nested overlays are skipped; accepted overlays become writable.
    #[test]
    fn overlays_never_shadow_mounts_and_are_not_nested() {
        let inputs = PolicyInputs {
            bind_targets: vec![p("/home/u/proj"), p("/data/rw")],
            overlay_paths: vec![
                p("/home/u/.cache/sub"),
                p("/home/u/.cache"),
                p("/home/u"),
                p("/data"),
                p("/home/u/.cargo"),
            ],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert_eq!(
            plan.overlays,
            vec![p("/home/u/.cache"), p("/home/u/.cargo")]
        );
        assert!(plan.skipped_overlays.contains(&(
            p("/home/u"),
            OverlaySkip::WouldShadowMount(p("/home/u/proj"))
        )));
        assert!(
            plan.skipped_overlays
                .contains(&(p("/data"), OverlaySkip::WouldShadowMount(p("/data/rw"))))
        );
        assert!(plan.skipped_overlays.contains(&(
            p("/home/u/.cache/sub"),
            OverlaySkip::NestedInOverlay(p("/home/u/.cache"))
        )));
        assert!(plan.allows_write(Path::new("/home/u/.cache/pip/x")));
        assert!(plan.allows_write(Path::new("/data/rw/x")));
        assert!(!plan.allows_write(Path::new("/data/other")));
    }

    /// A planned overlay that failed to mount is not re-opened (re-opening it
    /// would expose the host directory); mounted ones and non-overlay areas are.
    #[test]
    fn failed_overlays_are_not_reopened() {
        let inputs = PolicyInputs {
            overlay_paths: vec![p("/home/u/.cache"), p("/home/u/.cargo")],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        let reopened = plan.writable_after_overlays(&[p("/home/u/.cargo")]);
        assert!(!reopened.contains(&p("/home/u/.cache")));
        assert!(reopened.contains(&p("/home/u/.cargo")));
        for kept in ["/home/u/proj", "/proc", "/tmp", "/dev/shm"] {
            assert!(reopened.contains(&p(kept)), "{kept} dropped");
        }
        assert_eq!(
            plan.writable_after_overlays(&[]).len(),
            plan.writable.len() - 2
        );
        assert_eq!(
            plan.writable_after_overlays(&plan.overlays.clone()),
            plan.writable
        );
    }

    /// An overlay equal to the workspace would also shadow it.
    #[test]
    fn overlay_equal_to_workspace_is_skipped() {
        let inputs = PolicyInputs {
            overlay_paths: vec![p("/home/u/proj")],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert!(plan.overlays.is_empty());
    }

    /// The root can never become writable, through a bind or an overlay.
    #[test]
    fn root_carve_outs_are_rejected() {
        for inputs in [
            PolicyInputs {
                bind_targets: vec![p("/")],
                ..static_inputs()
            },
            PolicyInputs {
                working_dir: Some(p("/")),
                bind_targets: vec![],
                ..static_inputs()
            },
            PolicyInputs {
                working_dir: None,
                bind_targets: vec![],
                overlay_paths: vec![p("/")],
                ..static_inputs()
            },
        ] {
            assert_eq!(plan_write_policy(&inputs), Err(PolicyError::RootWritable));
        }
        // A root bind is rejected in dynamic mode as well.
        let dynamic = PolicyInputs {
            static_mode: false,
            bind_targets: vec![p("/")],
            ..static_inputs()
        };
        assert_eq!(plan_write_policy(&dynamic), Err(PolicyError::RootWritable));
    }

    /// Relative or `..`-bearing paths are refused, wherever they appear.
    #[test]
    fn unnormalized_paths_are_rejected() {
        // `.` components are dropped by `Path::components`, so only relative
        // paths and `..` can make a path ambiguous.
        let bad = [p("relative"), p("/home/u/../etc"), p("../x")];
        for b in bad {
            let variants = [
                PolicyInputs {
                    working_dir: Some(b.clone()),
                    ..static_inputs()
                },
                PolicyInputs {
                    bind_targets: vec![b.clone()],
                    ..static_inputs()
                },
                PolicyInputs {
                    overlay_paths: vec![b.clone()],
                    ..static_inputs()
                },
                PolicyInputs {
                    readonly_paths: vec![b.clone()],
                    ..static_inputs()
                },
                PolicyInputs {
                    blacklist_paths: vec![b.clone()],
                    ..static_inputs()
                },
                PolicyInputs {
                    session_runtime_dirs: vec![b.clone()],
                    ..static_inputs()
                },
                PolicyInputs {
                    preserved_ipc_paths: vec![b.clone()],
                    ..static_inputs()
                },
            ];
            for v in variants {
                assert!(
                    matches!(plan_write_policy(&v), Err(PolicyError::NotNormalized(_))),
                    "{} accepted",
                    b.display()
                );
            }
        }
    }

    /// cgroupfs (including the sandbox's own delegated directory and its
    /// limit files) is never writable, and the blacklist is hidden.
    #[test]
    fn cgroupfs_sealed_and_blacklist_hidden() {
        let inputs = PolicyInputs {
            blacklist_paths: vec![p("/home/u/secret"), p("/home/u/secret")],
            ..static_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        for denied in [
            "/sys/fs/cgroup/user.slice/ah/sbx-1/memory.max",
            "/sys/fs/cgroup/user.slice/cgroup.procs",
            "/sys/kernel/x",
        ] {
            assert!(
                !plan.allows_write(Path::new(denied)),
                "{denied} must be sealed"
            );
        }
        assert_eq!(plan.hidden_paths, vec![p("/home/u/secret")]);
    }

    /// Default tool caches: env overrides only when absolute+normalized.
    #[test]
    fn default_tool_cache_dirs_resolution() {
        let home = p("/home/u");
        let env = |k: &str| match k {
            "CARGO_HOME" => Some("/opt/cargo".to_string()),
            "XDG_CACHE_HOME" => Some("relative/cache".to_string()),
            "GOPATH" => Some("/home/u/../etc".to_string()),
            "RUSTUP_HOME" => Some(String::new()),
            _ => None,
        };
        let dirs = default_tool_cache_dirs(&home, env);
        assert_eq!(
            dirs,
            vec![
                p("/home/u/.cache"),
                p("/opt/cargo"),
                p("/home/u/.rustup"),
                p("/home/u/go"),
                p("/home/u/.npm"),
                p("/home/u/.yarn"),
                p("/home/u/.bun"),
                p("/home/u/.pnpm-store"),
                p("/home/u/.gradle"),
                p("/home/u/.m2"),
            ]
        );
        // Duplicates collapse (CARGO_HOME pointing at the default).
        let dup = default_tool_cache_dirs(&home, |k| {
            (k == "CARGO_HOME").then(|| "/home/u/.cache".to_string())
        });
        assert_eq!(dup.iter().filter(|d| **d == p("/home/u/.cache")).count(), 1);
    }

    /// Session runtime dirs: /run/user/<uid> always, XDG only when distinct
    /// and absolute.
    #[test]
    fn session_runtime_dirs_resolution() {
        assert_eq!(session_runtime_dirs(7, None), vec![p("/run/user/7")]);
        assert_eq!(
            session_runtime_dirs(7, Some("/run/user/7")),
            vec![p("/run/user/7")]
        );
        assert_eq!(
            session_runtime_dirs(7, Some("/tmp/xdg")),
            vec![p("/run/user/7"), p("/tmp/xdg")]
        );
        assert_eq!(session_runtime_dirs(7, Some("rel")), vec![p("/run/user/7")]);
        assert_eq!(session_runtime_dirs(7, Some("/")), vec![p("/run/user/7")]);
    }

    #[test]
    fn normalized_absolute() {
        assert!(is_normalized_absolute(Path::new("/a/b")));
        assert!(is_normalized_absolute(Path::new("/")));
        assert!(!is_normalized_absolute(Path::new("a/b")));
        assert!(!is_normalized_absolute(Path::new("/a/../b")));
        // `Path::components` folds interior `.` away; the path is unambiguous.
        assert!(is_normalized_absolute(Path::new("/a/./b")));
    }
}

// The tests above are Unix-only (their inputs are POSIX paths). This is the
// Windows half of `is_normalized_absolute`, which the agent launcher uses on
// every platform (`ah-cli`'s `agent::managed_home_env`).
#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;

    /// A Windows path is absolute with its drive or share, and is normalized
    /// under the same rule as a Unix one. Fails if the prefix component is
    /// refused (every Windows path then counts as not normalized).
    #[test]
    fn normalized_absolute_windows_paths_keep_their_prefix() {
        assert!(is_normalized_absolute(Path::new(r"C:\Users\dev\.cache")));
        assert!(is_normalized_absolute(Path::new("C:/Users/dev/.cache")));
        assert!(is_normalized_absolute(Path::new(r"\\server\share\cache")));
        assert!(!is_normalized_absolute(Path::new(r"C:\Users\..\cache")));
        // A drive-relative path and a rooted path without a drive are not
        // absolute on Windows.
        assert!(!is_normalized_absolute(Path::new("C:cache")));
        assert!(!is_normalized_absolute(Path::new(r"\Users\dev")));
    }
}
