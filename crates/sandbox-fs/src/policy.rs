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
//! are applied after overlays).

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
    /// Paths to seal read-only in dynamic mode.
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
    /// Dynamic mode: the homes that get a throwaway layer
    /// (`specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.4.3). Empty when
    /// the launch has no layer directory: the homes are then sealed with
    /// the rest of the tree. Ignored in static mode.
    pub home_layer_homes: Vec<PathBuf>,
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
    /// Individually sealed paths (dynamic mode `readonly_paths`).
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
    /// Dynamic mode: the homes that get a throwaway layer, outermost only,
    /// none inside a writable mount or below the private `/tmp` or
    /// `/dev/shm` (§5.4.3). Each is split around the host mounts below it
    /// by [`split_home_layer`]; the parts that mount are re-opened writable
    /// ([`Self::writable_after_overlays`]).
    pub home_layers: Vec<PathBuf>,
}

impl WritePlan {
    /// True when `path` is inside (or equal to) one of the writable areas.
    pub fn allows_write(&self, path: &Path) -> bool {
        if !self.seal_root {
            return true;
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
    /// mounted (the planned overlays and the parts of the home layers) and
    /// the private areas the setup mounted (the private `/var/tmp`). A
    /// planned overlay or home that did not get its layer is dropped:
    /// re-opening its path would make the **host** directory writable
    /// instead of an ephemeral layer over it. A mounted part of a split home
    /// (a subdirectory, or a host mount below the home) is added, and so is
    /// each private area: the setup passes one only after mounting it.
    ///
    /// A home layer (a home or a part of a split one) that lies on or below
    /// a path the plan seals (`readonly_paths`) or hides (`hidden_paths`) is
    /// never re-opened: the re-opening is recursive, and would make that
    /// path writable again.
    pub fn writable_after_overlays(
        &self,
        mounted_overlays: &[PathBuf],
        private_areas: &[PathBuf],
    ) -> Vec<PathBuf> {
        let planned_layer = |w: &PathBuf| self.overlays.contains(w) || self.home_layers.contains(w);
        let sealed = |w: &PathBuf| {
            self.readonly_paths
                .iter()
                .chain(&self.hidden_paths)
                .any(|path| w.starts_with(path))
        };
        let mut reopened: Vec<PathBuf> = self
            .writable
            .iter()
            .filter(|w| !planned_layer(w) || mounted_overlays.contains(w))
            .filter(|w| !(self.home_layers.contains(w) && sealed(w)))
            .cloned()
            .collect();
        for part in mounted_overlays {
            if !reopened.contains(part)
                && !sealed(part)
                && self.home_layers.iter().any(|home| part.starts_with(home))
            {
                reopened.push(part.clone());
            }
        }
        for area in private_areas {
            if !reopened.contains(area) {
                reopened.push(area.clone());
            }
        }
        reopened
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

/// The directories of host IPC that every posture hides, in the order they are
/// covered: the session's own, then those of the root-run daemons' sockets
/// (§5.4.1, "Root-run daemons are hidden"), `/run` last: hiding it carries the
/// empty mounts of the ones below it.
pub fn hidden_ipc_dirs(session_runtime_dirs: &[PathBuf]) -> Vec<PathBuf> {
    let mut dirs = session_runtime_dirs.to_vec();
    dirs.push(PathBuf::from(SYSTEM_BUS_DIR));
    dirs.extend(HOST_DAEMON_DIRS.iter().map(PathBuf::from));
    dirs.push(PathBuf::from(HOST_RUN_DIR));
    dedup_ordered(dirs)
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
    // the host, outside the sandbox.
    let hidden_ipc_dirs = hidden_ipc_dirs(&inputs.session_runtime_dirs);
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

    // Dynamic mode (§5.4.3): the tree is sealed as in static mode; the
    // workspace, the read-write binds (`--mount-rw`, the agent's own
    // directories, the shared build caches), the private `/tmp` and
    // `/dev/shm` and the home layers are re-opened. A home without a layer
    // stays sealed: its writes fail with `EROFS`, never reach the host.
    if !inputs.static_mode {
        for home in &inputs.home_layer_homes {
            check_normalized(home)?;
        }
        let home_layers = plan_home_layers(&inputs.home_layer_homes, &mounts, inputs.private_tmp);
        let mut writable: Vec<PathBuf> = mounts.iter().map(|p| (*p).clone()).collect();
        writable.extend(home_layers.iter().cloned());
        writable.push(PathBuf::from("/proc"));
        if inputs.private_tmp {
            writable.push(PathBuf::from("/tmp"));
            writable.push(PathBuf::from("/dev/shm"));
        }
        return Ok(WritePlan {
            seal_root: true,
            readonly_paths: dedup_ordered(inputs.readonly_paths.iter().cloned()),
            hidden_ipc_dirs,
            kept_host_paths,
            preserved_ipc_paths,
            ipc_endpoint_dirs,
            skipped_ipc_endpoint_dirs,
            private_dev_shm: inputs.private_tmp,
            writable: dedup_ordered(writable),
            home_layers,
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
    // Deliberately absent: `/sys/fs/cgroup`. The delegated `sbx-*` directory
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
        home_layers: Vec::new(),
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

/// The homes of [`PolicyInputs::home_layer_homes`] that get a layer: each
/// once, outermost first, dropping `/`, a home below the private `/tmp` or
/// `/dev/shm` (already private there), a home inside another one (its outer
/// home's layer covers it), and a home equal to or inside a writable mount
/// (the workspace or a read-write bind, which writes the host on purpose).
fn plan_home_layers(homes: &[PathBuf], mounts: &[&PathBuf], private_tmp: bool) -> Vec<PathBuf> {
    let mut candidates = dedup_ordered(homes.iter().cloned());
    candidates.sort_by_key(|home| home.components().count());
    let mut layers: Vec<PathBuf> = Vec::new();
    for home in candidates {
        let private = private_tmp && (home.starts_with("/tmp") || home.starts_with("/dev/shm"));
        if home.parent().is_none()
            || private
            || mounts.iter().any(|mount| home.starts_with(mount))
            || layers.iter().any(|outer| home.starts_with(outer))
        {
            continue;
        }
        layers.push(home);
    }
    layers
}

/// The parts of one home's layer (§5.4.3, "Mount order"), see
/// [`split_home_layer`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HomeLayerParts {
    /// Directories that get an overlay of their own, outermost first.
    pub layers: Vec<PathBuf>,
    /// Directories whose own entries stay read-only: each lies on the way
    /// from the home down to a host mount below it, where the kernel refuses
    /// an overlay (`EINVAL`: in the sandbox's user namespace every host
    /// mount is locked, and an overlay's lower directory may have no locked
    /// mount below it).
    pub kept_read_only: Vec<PathBuf>,
}

/// Split `home` into the directories that can get an overlay, given the
/// host mounts (`host_mounts`, the sandbox's mount table before it mounted
/// anything) and the sandbox's own writable mounts (`grants`).
///
/// A directory with no host mount strictly below it is one layer. Otherwise
/// its own entries stay read-only and each of its subdirectories
/// (`subdirs`: real directories only, never a symbolic link) is split the
/// same way; a host mount point among them is a directory like any other,
/// so it gets a layer of its own when nothing is mounted below it. A
/// directory equal to or inside a grant is left out: the grant is carried
/// across the layers and stays writable on the host, as the launch asked.
pub fn split_home_layer(
    home: &Path,
    host_mounts: &[PathBuf],
    grants: &[PathBuf],
    subdirs: &dyn Fn(&Path) -> Vec<PathBuf>,
) -> HomeLayerParts {
    let mut parts = HomeLayerParts::default();
    // An explicit stack instead of recursion: the depth is bounded by the
    // host mounts' depth, but the walk must not depend on that.
    let mut pending = vec![home.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if grants.iter().any(|grant| dir.starts_with(grant)) {
            continue;
        }
        let mount_below = host_mounts.iter().any(|mount| mount.starts_with(&dir) && *mount != dir);
        if !mount_below {
            parts.layers.push(dir);
            continue;
        }
        parts.kept_read_only.push(dir.clone());
        let mut children = subdirs(&dir);
        children.sort();
        // Reversed, so the stack pops them in name order.
        pending.extend(children.into_iter().rev());
    }
    parts.layers.sort_by_key(|dir| dir.components().count());
    parts
}

/// The build caches a dynamic-mode sandbox shares with the host (§5.4.3,
/// "The shared build caches"): bound read-write, so their writes persist.
/// The approved list and nothing more; each entry is one line, so the list
/// is shortened by deleting a line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedBuildCache {
    /// The dev shell's build target: `$CARGO_TARGET_DIR`, else
    /// `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-target/<workspace id>`.
    DevShellBuildTarget,
    /// Cargo's package registries: `registry/` and `git/` of `$CARGO_HOME`
    /// (else the dev shell's `${XDG_CACHE_HOME:-$HOME/.cache}/ah/cargo-home`)
    /// and of `$HOME/.cargo`.
    CargoRegistries,
}

/// See [`SharedBuildCache`].
pub const SHARED_BUILD_CACHES: &[SharedBuildCache] = &[
    SharedBuildCache::DevShellBuildTarget,
    SharedBuildCache::CargoRegistries,
];

/// The subdirectories of a Cargo home that [`SharedBuildCache::CargoRegistries`]
/// shares. `bin/` (installed programs), `config.toml` (which can name a
/// compiler wrapper) and the credential files are not shared.
pub const CARGO_HOME_SHARED_SUBDIRS: &[&str] = &["registry", "git"];

/// The files in a Cargo home that Cargo locks while it downloads into or
/// unpacks in [`CARGO_HOME_SHARED_SUBDIRS`] (`cargo::util::cache_lock`). They
/// are shared together with these: a session and the host would otherwise
/// write the same directories under different locks.
pub const CARGO_HOME_LOCK_FILES: &[&str] = &[".package-cache", ".package-cache-mutate"];

/// The directories [`SHARED_BUILD_CACHES`] names for a launch, each with
/// the entry that names it, given the launcher's `home`, the workspace's id
/// as the dev shell keys its build target (the first 16 hex digits of the
/// SHA-256 of the dev shell's canonical root; `None` when there is none),
/// and the launcher's environment. A variable counts only when it holds an
/// absolute, normalized path. Existence is not checked.
pub fn shared_build_cache_dirs(
    home: &Path,
    workspace_id: Option<&str>,
    env: impl Fn(&str) -> Option<String>,
) -> Vec<(SharedBuildCache, PathBuf)> {
    let var = |key: &str| env(key).map(PathBuf::from).filter(|path| is_normalized_absolute(path));
    let cache_home = var("XDG_CACHE_HOME").unwrap_or_else(|| home.join(".cache"));
    let mut dirs = Vec::new();
    for cache in SHARED_BUILD_CACHES {
        match cache {
            SharedBuildCache::DevShellBuildTarget => {
                if let Some(target) = var("CARGO_TARGET_DIR") {
                    dirs.push((*cache, target));
                } else if let Some(id) = workspace_id
                    .filter(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
                {
                    dirs.push((*cache, cache_home.join("ah").join("cargo-target").join(id)));
                }
            }
            SharedBuildCache::CargoRegistries => {
                let cargo_home =
                    var("CARGO_HOME").unwrap_or_else(|| cache_home.join("ah").join("cargo-home"));
                for base in [cargo_home, home.join(".cargo")] {
                    for sub in CARGO_HOME_SHARED_SUBDIRS {
                        dirs.push((*cache, base.join(sub)));
                    }
                }
            }
        }
    }
    let mut unique: Vec<(SharedBuildCache, PathBuf)> = Vec::new();
    for (cache, dir) in dirs {
        if !unique.iter().any(|(_, known)| *known == dir) {
            unique.push((cache, dir));
        }
    }
    unique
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

    fn dynamic_inputs() -> PolicyInputs {
        PolicyInputs {
            static_mode: false,
            readonly_paths: vec![p("/etc"), p("/usr"), p("/etc")],
            home_layer_homes: vec![p("/home/u")],
            ..static_inputs()
        }
    }

    /// Dynamic mode seals the root like static mode (§5.4.3): writable are
    /// the workspace, the home's layer, /proc and the private /tmp and
    /// /dev/shm; everything outside the home is sealed. It carries no
    /// static-mode overlays or hidden paths.
    #[test]
    fn dynamic_mode_seals_root_and_layers_the_home() {
        let inputs = PolicyInputs {
            overlay_paths: vec![p("/home/u/.cache")],
            blacklist_paths: vec![p("/home/u/secret")],
            ..dynamic_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert!(plan.seal_root);
        assert_eq!(plan.readonly_paths, vec![p("/etc"), p("/usr")]);
        assert!(plan.overlays.is_empty());
        assert!(plan.hidden_paths.is_empty());
        assert_eq!(plan.home_layers, vec![p("/home/u")]);
        assert_eq!(
            plan.writable,
            vec![
                p("/home/u/proj"),
                p("/home/u"),
                p("/proc"),
                p("/tmp"),
                p("/dev/shm")
            ]
        );
        assert!(plan.private_dev_shm);
        for denied in ["/srv/x", "/var/tmp/x", "/opt/y", "/home/other/z", "/home/x"] {
            assert!(!plan.allows_write(Path::new(denied)), "{denied}");
        }
    }

    /// Without a layer directory there are no home layers: the home is
    /// sealed with the rest of the tree (fail closed, the (a1) fallback).
    #[test]
    fn dynamic_mode_without_layer_seals_home() {
        let inputs = PolicyInputs {
            home_layer_homes: Vec::new(),
            ..dynamic_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert!(plan.seal_root);
        assert!(plan.home_layers.is_empty());
        assert!(!plan.allows_write(Path::new("/home/u/.bashrc")));
        assert!(plan.allows_write(Path::new("/home/u/proj/src")));
    }

    /// A home layer whose overlay did not mount is not re-opened: the host
    /// home stays sealed rather than becoming writable on the host.
    #[test]
    fn unmounted_home_layer_is_not_reopened() {
        let plan = plan_write_policy(&dynamic_inputs()).unwrap();
        let reopened = plan.writable_after_overlays(&[], &[]);
        assert!(!reopened.contains(&p("/home/u")));
        assert!(reopened.contains(&p("/home/u/proj")));
        let reopened = plan.writable_after_overlays(&[p("/home/u")], &[]);
        assert!(reopened.contains(&p("/home/u")));
        // The parts of a split home are re-opened; a layer outside every
        // planned home is not.
        let reopened = plan.writable_after_overlays(&[p("/home/u/a"), p("/srv/x")], &[]);
        assert!(reopened.contains(&p("/home/u/a")));
        assert!(!reopened.contains(&p("/home/u")));
        assert!(!reopened.contains(&p("/srv/x")));
    }

    /// A home layer on or below a path the plan seals or hides is never
    /// re-opened (the re-opening is recursive): a home that is itself a
    /// read-only path, a split part below one, and a part that is a hidden
    /// path are ignored. Control: another part of the same home is
    /// re-opened, and so is the workspace.
    #[test]
    fn a_home_layer_on_a_sealed_or_hidden_path_is_not_reopened() {
        let mut plan = plan_write_policy(&dynamic_inputs()).unwrap();
        plan.readonly_paths.push(p("/home/u/ro"));
        plan.hidden_paths.push(p("/home/u/.mozilla"));
        let reopened = plan.writable_after_overlays(
            &[
                p("/home/u/a"),
                p("/home/u/ro/sub"),
                p("/home/u/ro"),
                p("/home/u/.mozilla"),
            ],
            &[],
        );
        assert!(reopened.contains(&p("/home/u/a")), "control: {reopened:?}");
        assert!(
            reopened.contains(&p("/home/u/proj")),
            "control: {reopened:?}"
        );
        for sealed in ["/home/u/ro/sub", "/home/u/ro", "/home/u/.mozilla"] {
            assert!(
                !reopened.contains(&p(sealed)),
                "{sealed} re-opened: {reopened:?}"
            );
        }
        let mut plan = plan_write_policy(&dynamic_inputs()).unwrap();
        plan.readonly_paths.push(p("/home/u"));
        let reopened = plan.writable_after_overlays(&[p("/home/u")], &[]);
        assert!(
            !reopened.contains(&p("/home/u")),
            "a sealed home re-opened: {reopened:?}"
        );
    }

    /// A private area the setup mounted (the private `/var/tmp`) is
    /// re-opened; without it, it stays sealed.
    #[test]
    fn a_mounted_private_area_is_reopened() {
        let plan = plan_write_policy(&dynamic_inputs()).unwrap();
        assert!(!plan.writable.contains(&p("/var/tmp")));
        let reopened = plan.writable_after_overlays(&[p("/home/u")], &[p("/var/tmp")]);
        assert!(reopened.contains(&p("/var/tmp")));
        assert!(reopened.contains(&p("/home/u")));
        let without = plan.writable_after_overlays(&[p("/home/u")], &[]);
        assert!(!without.contains(&p("/var/tmp")));
        assert_eq!(reopened.len(), without.len() + 1);
    }

    /// The home-layer list keeps one layer per distinct outermost home and
    /// drops `/`, homes in the private /tmp, nested homes and homes inside
    /// a writable mount.
    #[test]
    fn home_layers_are_outermost_and_outside_grants() {
        let inputs = PolicyInputs {
            home_layer_homes: vec![
                p("/home/u/inner"),
                p("/home/u"),
                p("/home/u"),
                p("/"),
                p("/tmp/standin"),
                p("/home/u/proj/h"),
                p("/srv/acct"),
            ],
            ..dynamic_inputs()
        };
        let plan = plan_write_policy(&inputs).unwrap();
        assert_eq!(plan.home_layers, vec![p("/home/u"), p("/srv/acct")]);
        // Without a private /tmp, a home there needs a layer of its own.
        let inputs = PolicyInputs {
            private_tmp: false,
            home_layer_homes: vec![p("/tmp/standin")],
            ..dynamic_inputs()
        };
        assert_eq!(
            plan_write_policy(&inputs).unwrap().home_layers,
            vec![p("/tmp/standin")]
        );
    }

    /// A relative home is refused like any other relative input.
    #[test]
    fn home_layer_home_must_be_absolute() {
        let inputs = PolicyInputs {
            home_layer_homes: vec![p("home/u")],
            ..dynamic_inputs()
        };
        assert!(plan_write_policy(&inputs).is_err());
    }

    /// With no host mount below it, the home is one layer.
    #[test]
    fn split_home_without_mounts_is_one_layer() {
        let none = |_: &Path| -> Vec<PathBuf> { panic!("no listing needed") };
        let parts = split_home_layer(Path::new("/home/u"), &[p("/home"), p("/")], &[], &none);
        assert_eq!(parts.layers, vec![p("/home/u")]);
        assert!(parts.kept_read_only.is_empty());
    }

    /// A host mount below the home splits the way down to it: the
    /// directories on the way keep their own entries read-only, their
    /// other subdirectories and the mount itself get layers, and a grant is
    /// left out.
    #[test]
    fn split_home_around_a_host_mount() {
        let tree = |dir: &Path| -> Vec<PathBuf> {
            match dir.to_str().unwrap() {
                "/home/u" => vec![p("/home/u/proj"), p("/home/u/data"), p("/home/u/.config")],
                "/home/u/data" => vec![p("/home/u/data/mnt"), p("/home/u/data/notes")],
                other => panic!("unexpected listing of {other}"),
            }
        };
        let parts = split_home_layer(
            Path::new("/home/u"),
            &[p("/home/u/data/mnt"), p("/home")],
            &[p("/home/u/proj")],
            &tree,
        );
        assert_eq!(parts.kept_read_only, vec![p("/home/u"), p("/home/u/data")]);
        assert_eq!(
            parts.layers,
            vec![
                p("/home/u/.config"),
                p("/home/u/data/mnt"),
                p("/home/u/data/notes")
            ]
        );
    }

    /// A host mount with another one below it is itself split.
    #[test]
    fn split_home_nested_host_mounts() {
        let tree = |dir: &Path| -> Vec<PathBuf> {
            match dir.to_str().unwrap() {
                "/h" => vec![p("/h/m")],
                "/h/m" => vec![p("/h/m/n"), p("/h/m/o")],
                other => panic!("unexpected listing of {other}"),
            }
        };
        let parts = split_home_layer(Path::new("/h"), &[p("/h/m"), p("/h/m/n")], &[], &tree);
        assert_eq!(parts.kept_read_only, vec![p("/h"), p("/h/m")]);
        assert_eq!(parts.layers, vec![p("/h/m/n"), p("/h/m/o")]);
    }

    /// The shared caches are exactly the approved two: the dev shell's
    /// build target and Cargo's registry and git directories; never
    /// Cargo's `bin/` or its configuration.
    #[test]
    fn shared_build_caches_are_the_approved_list() {
        assert_eq!(
            SHARED_BUILD_CACHES,
            &[
                SharedBuildCache::DevShellBuildTarget,
                SharedBuildCache::CargoRegistries
            ]
        );
        assert_eq!(CARGO_HOME_SHARED_SUBDIRS, &["registry", "git"]);
        assert_eq!(
            CARGO_HOME_LOCK_FILES,
            &[".package-cache", ".package-cache-mutate"]
        );
        let dirs: Vec<PathBuf> =
            shared_build_cache_dirs(Path::new("/home/u"), Some("0123abcd0123abcd"), |_| None)
                .into_iter()
                .map(|(_, dir)| dir)
                .collect();
        assert_eq!(
            dirs,
            vec![
                p("/home/u/.cache/ah/cargo-target/0123abcd0123abcd"),
                p("/home/u/.cache/ah/cargo-home/registry"),
                p("/home/u/.cache/ah/cargo-home/git"),
                p("/home/u/.cargo/registry"),
                p("/home/u/.cargo/git"),
            ]
        );
    }

    /// The launcher's variables take precedence; a relative or
    /// non-normalized value is ignored, and a workspace id that is not a
    /// plain token names no build target.
    #[test]
    fn shared_build_caches_follow_the_environment() {
        let env = |key: &str| match key {
            "CARGO_TARGET_DIR" => Some("/build/t".to_string()),
            "CARGO_HOME" => Some("/c/h".to_string()),
            "XDG_CACHE_HOME" => Some("relative/cache".to_string()),
            _ => None,
        };
        let dirs = shared_build_cache_dirs(Path::new("/home/u"), Some("x"), env);
        assert_eq!(
            dirs[0],
            (SharedBuildCache::DevShellBuildTarget, p("/build/t"))
        );
        let dirs: Vec<PathBuf> = dirs.into_iter().map(|(_, dir)| dir).collect();
        assert_eq!(
            dirs,
            vec![
                p("/build/t"),
                p("/c/h/registry"),
                p("/c/h/git"),
                p("/home/u/.cargo/registry"),
                p("/home/u/.cargo/git"),
            ]
        );
        let dirs = shared_build_cache_dirs(Path::new("/home/u"), Some("../x"), |_| None);
        assert!(!dirs.iter().any(|(cache, _)| *cache == SharedBuildCache::DevShellBuildTarget));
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
        let reopened = plan.writable_after_overlays(&[p("/home/u/.cargo")], &[]);
        assert!(!reopened.contains(&p("/home/u/.cache")));
        assert!(reopened.contains(&p("/home/u/.cargo")));
        for kept in ["/home/u/proj", "/proc", "/tmp", "/dev/shm"] {
            assert!(reopened.contains(&p(kept)), "{kept} dropped");
        }
        assert_eq!(
            plan.writable_after_overlays(&[], &[]).len(),
            plan.writable.len() - 2
        );
        assert_eq!(
            plan.writable_after_overlays(&plan.overlays.clone(), &[]),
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
