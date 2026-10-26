// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Carries out the filesystem write policy inside the sandbox child.
//!
//! Spec: `specs/Sandboxing/Local-Sandboxing-on-Linux.md` §5.1 (private `/tmp`
//! without shadowing), §5.4.1 (static-mode write policy) and §16 step 9.
//!
//! [`sandbox_fs::policy::plan_write_policy`] decides what to do; this module
//! issues the mount calls, in the order that keeps every invariant:
//!
//! 1. the private `/tmp` is mounted with the sandbox's own mounts carried
//!    across it (they are cloned first and re-attached inside the tmpfs);
//!    The same carrying keeps a workspace below `/dev/shm` across the private
//!    `/dev/shm` and, for session sandboxes, the minimal `/dev`;
//! 2. ephemeral overlays are mounted **before** anything is hidden, so an
//!    overlay (whose lower layer ignores submounts) can never re-expose a
//!    hidden path;
//! 3. blacklisted paths and host session IPC directories are hidden, again
//!    carrying the sandbox's own mounts and endpoints across;
//! 4. the whole tree is sealed read-only and exactly the planned writable
//!    areas are re-opened (a pinned directory through its verified
//!    descriptor, see [`super::pinned`]).
//!
//! Every step of the static-mode path fails closed: an error aborts the launch
//! rather than running a partially isolated workload.

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};

use nix::mount::{MsFlags, mount};
use sandbox_fs::mount_api;
use sandbox_fs::policy::{self, PolicyInputs, WritePlan};
use tracing::{debug, info, warn};

use super::{ChildEnv, ProcessManager};
use crate::Result;
use crate::error::Error;

/// A mount cloned out of the tree so it survives a covering mount.
struct CarriedMount {
    target: PathBuf,
    is_file: bool,
    tree: OwnedFd,
}

fn fs_err(context: &str, err: sandbox_fs::error::Error) -> Error {
    Error::Execution(format!("{context}: {err}"))
}

/// The top-level entries of `paths` that lie under (or at) `dir`: nested ones
/// are dropped because a recursive clone of their ancestor already carries them.
pub(crate) fn top_level_under(dir: &Path, paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut under: Vec<PathBuf> = paths.iter().filter(|p| p.starts_with(dir)).cloned().collect();
    under.sort_by_key(|p| p.components().count());
    let mut top: Vec<PathBuf> = Vec::new();
    for p in under {
        if !top.iter().any(|t| p.starts_with(t)) {
            top.push(p);
        }
    }
    top
}

impl ProcessManager {
    /// Whether this launch mounts a private `/tmp` (disabled by `tmpfs_size = "0"`).
    pub(super) fn private_tmp_enabled(&self) -> bool {
        let size = self.config.tmpfs_size.as_deref().unwrap_or("256m");
        !(size.is_empty() || size == "0") && Path::new("/tmp").exists()
    }

    /// The sandbox's own mounts, which must stay visible at their paths when
    /// something covers one of their ancestors.
    pub(super) fn sandbox_mount_targets(&self) -> Vec<PathBuf> {
        let mut targets: Vec<PathBuf> = self
            .filesystem_config
            .as_ref()
            .map(|fs| {
                fs.bind_mounts
                    .iter()
                    .chain(&fs.readonly_bind_mounts)
                    .map(|(_, t)| PathBuf::from(t))
                    .collect()
            })
            .unwrap_or_default();
        if let Some(overlay) = &self.config.agentharborfs_overlay {
            // The overlay is mounted at its bind target (the working directory
            // unless a wider one was asked for), and the carried host paths are
            // mounts of their own on top of it.
            match (&overlay.bind_target, &self.config.working_dir) {
                (Some(target), _) => targets.push(PathBuf::from(target)),
                (None, Some(wd)) => targets.push(PathBuf::from(wd)),
                (None, None) => {}
            }
            targets.extend(overlay.carried_host_paths.iter().map(PathBuf::from));
        }
        targets.retain(|t| t.is_absolute());
        targets
    }

    /// Build the write plan for this launch from the process and filesystem
    /// configuration. Fails closed on invalid inputs.
    ///
    /// `host_uid` is the caller's UID on the host (inside the user namespace
    /// `getuid()` may report a different, inside-ns id); it names the host
    /// session runtime directory to hide, together with the caller's
    /// `XDG_RUNTIME_DIR` (passed in from the environment captured before
    /// forking: this runs in the forked child, which must not read the
    /// process environment).
    pub(super) fn write_plan(
        &self,
        host_uid: u32,
        xdg_runtime_dir: Option<&std::ffi::OsStr>,
    ) -> Result<WritePlan> {
        let Some(fs) = self.filesystem_config.as_ref() else {
            return Ok(WritePlan::default());
        };
        let xdg = xdg_runtime_dir.and_then(std::ffi::OsStr::to_str);
        let inputs = PolicyInputs {
            static_mode: fs.static_mode,
            working_dir: fs
                .working_dir
                .as_deref()
                .or(self.config.working_dir.as_deref())
                .map(PathBuf::from),
            bind_targets: fs.bind_mounts.iter().map(|(_, t)| PathBuf::from(t)).collect(),
            overlay_paths: fs
                .overlay_paths
                .iter()
                .map(PathBuf::from)
                .filter(|p| p.is_dir())
                .collect(),
            readonly_paths: fs.readonly_paths.iter().map(PathBuf::from).collect(),
            blacklist_paths: fs.blacklist_paths.iter().map(PathBuf::from).collect(),
            private_tmp: self.private_tmp_enabled(),
            session_runtime_dirs: policy::session_runtime_dirs(host_uid, xdg),
            preserved_ipc_paths: self
                .config
                .agentharborfs_interpose_runtime_dir
                .iter()
                .map(PathBuf::from)
                .collect(),
            ipc_endpoint_dirs: fs.ipc_endpoint_dirs.iter().map(PathBuf::from).collect(),
            // Where `/etc/resolv.conf` leads (`/run/systemd/resolve/...` on
            // many distributions): name resolution must survive hiding `/run`.
            kept_host_paths: std::fs::canonicalize("/etc/resolv.conf").into_iter().collect(),
        };
        policy::plan_write_policy(&inputs)
            .map_err(|e| Error::Execution(format!("invalid sandbox filesystem policy: {e}")))
    }

    /// Clone every existing path in `carry` that lies under `dir`.
    fn clone_mounts_under(&self, dir: &Path, carry: &[PathBuf]) -> Result<Vec<CarriedMount>> {
        top_level_under(dir, carry)
            .into_iter()
            .filter(|p| p.exists())
            .map(|target| {
                let is_file = !target.is_dir();
                let tree = mount_api::clone_tree(&target)
                    .map_err(|e| fs_err("carry sandbox mount across a covering mount", e))?;
                Ok(CarriedMount {
                    target,
                    is_file,
                    tree,
                })
            })
            .collect()
    }

    fn reattach(carried: Vec<CarriedMount>) -> Result<()> {
        for m in carried {
            mount_api::ensure_mountpoint(&m.target, m.is_file)
                .and_then(|()| mount_api::attach_tree(&m.tree, &m.target))
                .map_err(|e| fs_err("re-attach carried sandbox mount", e))?;
            debug!(target = %m.target.display(), "re-attached carried sandbox mount");
        }
        Ok(())
    }

    /// Mount the private `/tmp`, keeping the sandbox's own mounts under it
    /// (workspace, snapshot mounts, AgentHarborFS branch view, interpose
    /// runtime) at their paths. Replaces the old "skip `/tmp` isolation when a
    /// bind target is under `/tmp`" behaviour (agent-harbor#589).
    pub(super) fn mount_private_tmp_carrying_mounts(
        &self,
        plan: &WritePlan,
        child_env: &mut ChildEnv,
    ) -> Result<()> {
        let mut carry = self.sandbox_mount_targets();
        carry.extend(plan.ipc_endpoint_dirs.iter().cloned());
        if let Some(rt) = self.config.agentharborfs_interpose_runtime_dir.as_deref() {
            let rt = PathBuf::from(rt);
            if rt.starts_with("/tmp") && rt != Path::new("/tmp") {
                if !rt.exists() {
                    return Err(Error::Execution(format!(
                        "AgentHarborFS interpose runtime directory does not exist: {}",
                        rt.display()
                    )));
                }
                carry.push(rt);
            }
        }
        let carried = self.clone_mounts_under(Path::new("/tmp"), &carry)?;
        self.mount_isolated_tmp()?;
        Self::reattach(carried)?;

        // The inherited TMPDIR may name a directory under the host /tmp that no
        // longer exists; `std::env::temp_dir()` users would fail with ENOENT.
        if let Some(tmpdir) = child_env.get("TMPDIR").map(PathBuf::from) {
            if tmpdir.starts_with("/tmp") && !tmpdir.is_dir() {
                debug!(tmpdir = %tmpdir.display(), "resetting TMPDIR to /tmp after mounting the private /tmp");
                child_env.set("TMPDIR", "/tmp");
            }
        }
        Ok(())
    }

    fn tmpfs_size(&self) -> &str {
        self.config.tmpfs_size.as_deref().unwrap_or("256m")
    }

    /// Static mode: a private `/dev/shm`, so POSIX shared memory is neither a
    /// channel to the host nor to other sandboxes.
    pub(super) fn mount_private_dev_shm(&self, plan: &WritePlan) -> Result<()> {
        if !plan.private_dev_shm || !Path::new("/dev/shm").is_dir() {
            return Ok(());
        }
        // A workspace below /dev/shm (test harnesses use it as a fast
        // scratch area) stays at its path, as it does below /tmp.
        let mut carry = self.sandbox_mount_targets();
        carry.extend(plan.ipc_endpoint_dirs.iter().cloned());
        let carried = self.clone_mounts_under(Path::new("/dev/shm"), &carry)?;
        let options = format!("size={},mode=1777", self.tmpfs_size());
        mount_api::mount_tmpfs(Path::new("/dev/shm"), &options)
            .map_err(|e| fs_err("mount private /dev/shm", e))?;
        Self::reattach(carried)
    }

    /// Replace `/dev` with a minimal tree, like `bwrap --dev` (see
    /// `LaunchOptions::minimal_dev`): the harmless character devices, a
    /// private pseudo-terminal instance, the `/proc/self/fd` links and an
    /// empty `/dev/shm` (made private by [`Self::mount_private_dev_shm`],
    /// which must run afterwards).
    ///
    /// The host's device nodes, and the sandbox's own mounts below `/dev`
    /// (a workspace below `/dev/shm`), are cloned (`open_tree`) before a
    /// tmpfs covers `/dev` and re-attached inside it, so the nodes keep their
    /// host identity without the sandbox needing `mknod`. The `devpts`
    /// instance has no `gid=` option because the host's `tty` group is
    /// generally not mapped into the user namespace.
    /// See <https://docs.kernel.org/filesystems/devpts.html>.
    pub(super) fn mount_minimal_dev(&self, plan: &WritePlan) -> Result<()> {
        /// The devices `bwrap --dev` provides (it also has `console`, which a
        /// session without a terminal does not need).
        const DEVICES: &[&str] = &["null", "zero", "full", "random", "urandom", "tty"];
        /// `/proc/self/fd` links every shell and many tools rely on.
        const LINKS: &[(&str, &str)] = &[
            ("fd", "/proc/self/fd"),
            ("stdin", "/proc/self/fd/0"),
            ("stdout", "/proc/self/fd/1"),
            ("stderr", "/proc/self/fd/2"),
            ("ptmx", "pts/ptmx"),
        ];
        let dev = Path::new("/dev");
        let fail = |what: String| Error::Execution(format!("minimal /dev: {what}"));

        let mut devices = Vec::with_capacity(DEVICES.len());
        for name in DEVICES {
            let host = dev.join(name);
            let tree = mount_api::clone_tree(&host)
                .map_err(|e| fail(format!("clone {}: {e}", host.display())))?;
            devices.push((host, tree));
        }
        let mut carry = self.sandbox_mount_targets();
        carry.extend(plan.ipc_endpoint_dirs.iter().cloned());
        let carried = self.clone_mounts_under(dev, &carry)?;

        mount_api::mount_tmpfs(dev, "size=64k,mode=0755")
            .map_err(|e| fail(format!("mount tmpfs: {e}")))?;
        for (path, tree) in &devices {
            mount_api::ensure_mountpoint(path, true)
                .and_then(|()| mount_api::attach_tree(tree, path))
                .map_err(|e| fail(format!("attach {}: {e}", path.display())))?;
        }
        Self::reattach(carried)?;
        for dir in ["pts", "shm"] {
            // `shm` may exist already, holding a carried workspace.
            std::fs::create_dir_all(dev.join(dir))
                .map_err(|e| fail(format!("create /dev/{dir}: {e}")))?;
        }
        mount(
            Some("devpts"),
            "/dev/pts",
            Some("devpts"),
            MsFlags::MS_NOSUID | MsFlags::MS_NOEXEC,
            Some("newinstance,ptmxmode=0666,mode=0620"),
        )
        .map_err(|e| fail(format!("mount a private devpts: {e}")))?;
        for (name, target) in LINKS {
            std::os::unix::fs::symlink(target, dev.join(name))
                .map_err(|e| fail(format!("link /dev/{name}: {e}")))?;
        }
        debug!("minimal /dev with a private devpts instance mounted");
        Ok(())
    }

    /// Mount the planned ephemeral overlays. Their upper layers live in one
    /// scratch tmpfs that is detached afterwards (overlayfs keeps a private
    /// clone), so the workload cannot see or tamper with the upper layers
    /// directly. An overlay that fails to mount stays read-only (safe).
    pub(super) fn mount_ephemeral_overlays(&self, plan: &WritePlan) -> Result<Vec<PathBuf>> {
        for (path, reason) in &plan.skipped_overlays {
            warn!(path = %path.display(), ?reason, "static-mode overlay skipped");
        }
        if plan.overlays.is_empty() {
            return Ok(Vec::new());
        }
        if !self.private_tmp_enabled() {
            warn!("no private /tmp for overlay scratch space; overlay paths stay read-only");
            return Ok(Vec::new());
        }
        let scratch = PathBuf::from(format!("/tmp/.ah-overlay-scratch-{}", std::process::id()));
        std::fs::create_dir_all(&scratch)
            .map_err(|e| Error::Execution(format!("create overlay scratch dir: {e}")))?;
        let options = format!("size={},mode=0700", self.tmpfs_size());
        mount_api::mount_tmpfs(&scratch, &options)
            .map_err(|e| fs_err("mount overlay scratch tmpfs", e))?;
        let mut mounted = Vec::new();
        for (index, overlay) in plan.overlays.iter().enumerate() {
            match mount_api::mount_ephemeral_overlay(overlay, &scratch, index) {
                Ok(()) => {
                    debug!(path = %overlay.display(), "mounted ephemeral overlay");
                    mounted.push(overlay.clone());
                }
                Err(e) => warn!(
                    path = %overlay.display(),
                    error = %e,
                    "ephemeral overlay failed; the path stays read-only"
                ),
            }
        }
        mount_api::detach(&scratch).map_err(|e| fs_err("detach overlay scratch tmpfs", e))?;
        Ok(mounted)
    }

    /// Hide `path` behind an empty mount (a tmpfs for directories, `/dev/null`
    /// for anything else), carrying the given sandbox mounts across it.
    pub(super) fn hide_carrying(
        &self,
        path: &Path,
        dir_mode: &str,
        carry: &[PathBuf],
    ) -> Result<()> {
        if !path.exists() {
            return Ok(());
        }
        if !path.is_dir() {
            return mount_api::hide_file(path).map_err(|e| fs_err("hide path", e));
        }
        let carried = self.clone_mounts_under(path, carry)?;
        mount_api::mount_tmpfs(path, &format!("size=1m,mode={dir_mode}"))
            .map_err(|e| fs_err("hide directory", e))?;
        Self::reattach(carried)
    }

    /// Hide blacklisted paths (static mode), the host session IPC directories
    /// and the host's `/run` with the root-run daemons' sockets (every
    /// posture), keeping the sandbox's own mounts and endpoints and the kept
    /// host paths reachable.
    pub(super) fn hide_planned_paths(
        &self,
        plan: &WritePlan,
        mounted_overlays: &[PathBuf],
    ) -> Result<()> {
        let mut carry = self.sandbox_mount_targets();
        carry.extend(mounted_overlays.iter().cloned());
        for path in &plan.hidden_paths {
            // A blacklisted path inside a sandbox mount is hidden normally; one
            // that contains a sandbox mount keeps that mount (the workspace
            // is never hidden by a blacklist on one of its ancestors).
            self.hide_carrying(path, "0755", &carry)?;
            info!(path = %path.display(), "blacklisted path hidden");
        }
        for dir in &plan.skipped_ipc_endpoint_dirs {
            warn!(
                dir = %dir.display(),
                "Agent Harbor endpoint directory not carried into the sandbox: it would \
                 re-expose or seal a protected path"
            );
        }
        carry.extend(plan.preserved_ipc_paths.iter().cloned());
        // The init files (`/run/ah/sandbox-context`) were written below `/run`.
        carry.extend(self.config.init_files.iter().map(|(path, _)| PathBuf::from(path)));
        // Kept host paths: a symlink is recreated (NixOS tooling reads
        // `/run/current-system` as a link), anything else is carried.
        let mut kept_links = Vec::new();
        for kept in &plan.kept_host_paths {
            match std::fs::symlink_metadata(kept) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    let target = std::fs::read_link(kept)
                        .map_err(|e| fs_err(&format!("read link {}", kept.display()), e.into()))?;
                    kept_links.push((kept.clone(), target));
                }
                Ok(_) => carry.push(kept.clone()),
                Err(_) => {}
            }
        }
        for dir in &plan.hidden_ipc_dirs {
            // 0755: the sandbox user must be able to traverse to a carried endpoint
            // even when the mount was made as namespace root (subordinate maps).
            self.hide_carrying(dir, "0755", &carry)?;
            for (link, target) in kept_links.iter().filter(|(link, _)| link.starts_with(dir)) {
                if let Some(parent) = link.parent() {
                    std::fs::create_dir_all(parent)
                        .map_err(|e| fs_err("recreate a kept host symlink", e.into()))?;
                }
                std::os::unix::fs::symlink(target, link)
                    .map_err(|e| fs_err("recreate a kept host symlink", e.into()))?;
            }
            debug!(dir = %dir.display(), "host IPC directory hidden");
            // A later, wider directory (`/run`) carries this one's empty
            // mount across instead of re-exposing what it hid.
            carry.push(dir.clone());
        }
        // Inside a carried endpoint directory, only this launch's own
        // endpoint directories stay: the task-manager socket's directory
        // holds every session's scoped ones.
        for dir in &plan.ipc_endpoint_dirs {
            let Ok(entries) = std::fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let subdir = entry.path();
                if entry.file_type().is_ok_and(|kind| kind.is_dir())
                    && plan.hides_endpoint_subdir(&subdir)
                {
                    mount_api::mount_tmpfs(&subdir, "size=4k,mode=0755")
                        .map_err(|e| fs_err("hide another session's endpoint directory", e))?;
                    debug!(dir = %subdir.display(), "foreign endpoint directory hidden");
                }
            }
        }
        Ok(())
    }

    /// Seal the tree (static mode) or the configured read-only paths (dynamic
    /// mode), then the Agent Harbor endpoint directories (every posture).
    /// Must run after every other mount of the sandbox setup.
    pub(super) fn apply_sealing(
        &self,
        plan: &WritePlan,
        mounted_overlays: &[PathBuf],
    ) -> Result<()> {
        self.seal_tree(plan, mounted_overlays)?;
        // Re-opening a writable area is recursive, so a read-only bind whose
        // target lies inside one (a stub over a file in the workspace) was
        // just made writable with it. Seal each one again. Fail closed: the
        // caller relies on the workload being unable to replace what the
        // bind shows.
        if let Some(fs) = self.filesystem_config.as_ref() {
            for (_, target) in &fs.readonly_bind_mounts {
                mount_api::set_readonly_recursive(Path::new(target), true)
                    .map_err(|e| fs_err(&format!("re-seal read-only bind {target}"), e))?;
            }
        }
        // Last: re-opening a writable area is recursive, and an endpoint
        // directory carried below one (the private `/tmp`) must not be
        // re-opened with it. Fail closed: a squattable endpoint directory is
        // the defect this prevents.
        for dir in &plan.ipc_endpoint_dirs {
            if !dir.is_dir() {
                debug!(dir = %dir.display(), "endpoint directory absent; nothing to seal");
                continue;
            }
            mount_api::bind_onto_itself(dir)
                .and_then(|()| mount_api::set_readonly_recursive(dir, true))
                .map_err(|e| {
                    fs_err(
                        &format!("seal endpoint directory {} read-only", dir.display()),
                        e,
                    )
                })?;
            debug!(dir = %dir.display(), "Agent Harbor endpoint directory sealed read-only");
        }
        Ok(())
    }

    /// Keep Agent Harbor's configuration and step-up factors out of the
    /// workload's reach, in every posture (SDS7 review; see
    /// [`ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig`]).
    /// Runs after [`Self::apply_sealing`]: a writable area re-opened there
    /// (a workspace at `$HOME`, a `--mount-rw` over `~/.config`) must not
    /// re-open what is sealed here.
    ///
    /// - The user configuration directories are bound onto themselves and
    ///   made read-only, recursively: nothing in them can be written, created,
    ///   renamed or removed.
    /// - The user configuration files elsewhere are bound read-only onto
    ///   themselves: they cannot be written, and, being mount points, not
    ///   replaced by a rename or removed either.
    /// - The step-up factor file of the launch's daemon is covered by
    ///   `/dev/null`, as the hidden set covers it: writes vanish and the file
    ///   cannot be replaced. The hidden set is resolved from the workload's
    ///   environment and this one from the launcher's, so a file the hidden
    ///   set did not cover (or a re-opened writable area uncovered) is
    ///   covered here; one that still is not fails the launch.
    ///
    /// None of that stops a workload from renaming a writable ANCESTOR of
    /// such a path (`mv ~/.config ~/.config.old`) and creating a directory of
    /// its own in its place, which is what Agent Harbor would then read. So
    /// every ancestor the workload could rename is "pinned" first: bound onto
    /// itself (recursively, so everything below it stays as it is, flags
    /// included), which makes it a mount point, and the kernel refuses to
    /// rename or remove a mount point of the caller's own mount namespace
    /// (`EBUSY`, see rename(2)). The workload cannot unmount it: it holds no
    /// capability, and a nested namespace receives the mounts locked.
    ///
    /// Every step fails closed.
    pub(super) fn protect_agent_harbor_config(
        &self,
        protected: &ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig,
    ) -> Result<()> {
        // The launcher created every protected path on the host before it
        // forked (`AgentHarborProtectedConfig::ensure_exist`), before the
        // workload existed. One that is absent here is absent from this
        // sandbox's VIEW (a session sandbox replaces the home directory):
        // what the workload creates at that path cannot reach the host one.
        let in_view = |path: &Path| std::fs::symlink_metadata(path).is_ok();
        let absent = |path: &Path| {
            debug!(path = %path.display(), "protected path not in the sandbox view; nothing to seal");
        };
        pin_renamable_ancestors(protected.all())?;
        for dir in &protected.config_dirs {
            if !in_view(dir) {
                absent(dir);
                continue;
            }
            warn_if_link(dir);
            mount_api::bind_onto_itself(dir)
                .and_then(|()| mount_api::set_readonly_recursive(dir, true))
                .map_err(|e| {
                    fs_err(
                        &format!("seal the configuration directory {}", dir.display()),
                        e,
                    )
                })?;
            debug!(dir = %dir.display(), "Agent Harbor configuration directory sealed read-only");
        }
        for file in &protected.config_files {
            if !in_view(file) {
                absent(file);
                continue;
            }
            warn_if_link(file);
            mount_api::bind_readonly(file, file).map_err(|e| {
                fs_err(
                    &format!("seal the configuration file {}", file.display()),
                    e,
                )
            })?;
            debug!(file = %file.display(), "Agent Harbor configuration file sealed read-only");
        }
        if let Some(file) = &protected.daemon_step_up_factors {
            if !in_view(file) {
                absent(file);
            } else {
                if !is_hidden_file(file) {
                    mount_api::hide_file(file).map_err(|e| {
                        fs_err(
                            &format!("hide the step-up factor file {}", file.display()),
                            e,
                        )
                    })?;
                }
                if !is_hidden_file(file) {
                    return Err(Error::Execution(format!(
                        "the step-up factor file {} is not hidden in the sandbox",
                        file.display()
                    )));
                }
            }
        }
        Ok(())
    }

    fn seal_tree(&self, plan: &WritePlan, mounted_overlays: &[PathBuf]) -> Result<()> {
        if plan.seal_root {
            mount_api::set_readonly_recursive(Path::new("/"), true)
                .map_err(|e| fs_err("seal the sandbox mount tree read-only", e))?;
            let writable = plan.writable_after_overlays(mounted_overlays);
            for writable in &writable {
                // A pinned directory is re-opened through a descriptor
                // verified to be the validated directory, so a path swapped
                // during the setup cannot make anything else writable.
                if let Some(bind) = self.pinned_bind_for(writable) {
                    bind.bind_onto_itself(Some(true))?;
                    continue;
                }
                if !writable.exists() {
                    debug!(path = %writable.display(), "writable area absent; nothing to re-open");
                    continue;
                }
                mount_api::bind_onto_itself(writable)
                    .and_then(|()| mount_api::set_readonly_recursive(writable, false))
                    .map_err(|e| fs_err("re-open a writable sandbox area", e))?;
            }
            info!(
                ?writable,
                "sandbox mount tree sealed read-only (static mode)"
            );
            return Ok(());
        }
        for path in &plan.readonly_paths {
            if !path.exists() {
                continue;
            }
            // Fail closed: a path the caller asked to protect must not stay
            // writable because sealing it failed.
            mount_api::bind_onto_itself(path)
                .and_then(|()| mount_api::set_readonly_recursive(path, true))
                .map_err(|e| fs_err(&format!("seal {} read-only", path.display()), e))?;
            debug!(path = %path.display(), "sealed read-only");
        }
        Ok(())
    }
}

/// The configuration paths to protect for a launch from this process: from
/// its environment, its development-build worktree suffix (both of which
/// select the daemon it talks to, as `ah_local_db::Database::default_daemon_path`
/// resolves it in this process), and the system configuration file's
/// `user-config-location` key. `daemon_dir`, when the launcher names it
/// ([`super::ProcessManager::with_agent_harbor_daemon_dir`]), replaces the
/// daemon directory the environment resolves.
pub(super) fn host_protected_config(
    daemon_dir: Option<&Path>,
) -> ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig {
    use ah_domain_types::agent_harbor_state::{
        STEP_UP_FACTORS_FILE_NAME, StatePlatform, agent_harbor_protected_config,
    };
    // The system file `config_core::paths::system_config_path` reads on
    // Linux. Unreadable or without the key: no redirection to protect.
    let system_key = std::fs::read_to_string("/etc/agent-harbor/config.toml")
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| table.get("user-config-location")?.as_str().map(str::to_owned));
    let worktree_suffix = ah_domain_types::workspace::get_worktree_suffix();
    let mut protected = agent_harbor_protected_config(
        StatePlatform::Linux,
        &|key| std::env::var_os(key),
        system_key.as_deref(),
        worktree_suffix.as_deref(),
    );
    if let Some(dir) = daemon_dir {
        protected.daemon_step_up_factors = Some(dir.join(STEP_UP_FACTORS_FILE_NAME));
    }
    protected
}

/// The ancestors of `paths` (not the paths themselves, nor `/`), each once,
/// outermost first.
pub(crate) fn ancestors_outermost_first<'a>(
    paths: impl IntoIterator<Item = &'a PathBuf>,
) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for path in paths {
        for ancestor in path.ancestors().skip(1) {
            if ancestor.parent().is_some() && !out.iter().any(|a| a == ancestor) {
                out.push(ancestor.to_path_buf());
            }
        }
    }
    out.sort_by_key(|a| a.components().count());
    out
}

/// Pin every ancestor of `paths` that the workload could rename: bind it
/// onto itself, outermost first, so it becomes a mount point (see
/// [`ProcessManager::protect_agent_harbor_config`]). An ancestor can be
/// renamed when its parent directory is writable; this process holds
/// capabilities in the sandbox's user namespace, so `access(2)` here can only
/// over-report what the workload may write, never under-report it.
fn pin_renamable_ancestors<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> Result<()> {
    use nix::unistd::{AccessFlags, access};
    for ancestor in ancestors_outermost_first(paths) {
        let Some(parent) = ancestor.parent() else {
            continue;
        };
        if access(parent, AccessFlags::W_OK).is_err() {
            continue;
        }
        match std::fs::symlink_metadata(&ancestor) {
            Ok(meta) if meta.is_dir() => {}
            Ok(meta) if meta.file_type().is_symlink() => {
                // A link cannot be made a mount point (a mount follows it).
                warn!(
                    path = %ancestor.display(),
                    "a renamable ancestor of Agent Harbor's configuration is a symbolic link: \
                     the sandbox cannot stop the workload from replacing it"
                );
                continue;
            }
            _ => continue,
        }
        mount_api::bind_onto_itself(&ancestor)
            .map_err(|e| fs_err(&format!("pin {} against renaming", ancestor.display()), e))?;
        debug!(dir = %ancestor.display(), "pinned against renaming");
    }
    Ok(())
}

/// Whether `file` is covered the way the hidden set covers a file: by
/// `/dev/null` (`mount_api::hide_file`), so it reads as a character device.
fn is_hidden_file(file: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    std::fs::metadata(file).is_ok_and(|m| m.file_type().is_char_device())
}

/// A protected path that is a symbolic link is protected at its target: the
/// link itself, in a directory the workload may write, could be replaced.
/// Agent Harbor's own directory is sealed as a whole, so a link INSIDE it
/// (a home-manager `config.toml`) is safe; this reports the case that is not.
fn warn_if_link(path: &Path) {
    if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
        warn!(
            path = %path.display(),
            "Agent Harbor configuration path is a symbolic link: its target is sealed \
             read-only, but the link itself can be replaced from inside the sandbox"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(s: &str) -> PathBuf {
        PathBuf::from(s)
    }

    /// Only the outermost sandbox mounts under a covered directory are cloned,
    /// and mounts outside it (or merely sharing a name prefix) are left alone.
    #[test]
    fn top_level_under_selects_outermost_mounts() {
        let mounts = vec![
            p("/tmp/ws/sub"),
            p("/tmp/ws"),
            p("/tmp/other"),
            p("/tmpfoo/x"),
            p("/home/u/proj"),
        ];
        assert_eq!(
            top_level_under(Path::new("/tmp"), &mounts),
            vec![p("/tmp/ws"), p("/tmp/other")]
        );
        assert_eq!(
            top_level_under(Path::new("/tmp/ws"), &mounts),
            vec![p("/tmp/ws")]
        );
        assert!(top_level_under(Path::new("/srv"), &mounts).is_empty());
    }

    /// The ancestors pinned for the protected configuration: each once,
    /// outermost first, never `/` and never a protected path itself.
    #[test]
    fn ancestors_are_deduplicated_outermost_first() {
        let paths = [
            p("/home/u/.config/agent-harbor"),
            p("/home/u/.local/share/agent-harbor/step-up-factors.json"),
            p("/home/u/.local/state/agent-harbor/step-up-factors.json"),
        ];
        assert_eq!(
            ancestors_outermost_first(&paths),
            vec![
                p("/home"),
                p("/home/u"),
                p("/home/u/.config"),
                p("/home/u/.local"),
                p("/home/u/.local/share"),
                p("/home/u/.local/state"),
                p("/home/u/.local/share/agent-harbor"),
                p("/home/u/.local/state/agent-harbor"),
            ]
        );
    }
}
