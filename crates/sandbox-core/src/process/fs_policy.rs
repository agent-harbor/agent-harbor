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

use std::os::fd::{AsFd as _, OwnedFd};
use std::path::{Path, PathBuf};

use nix::mount::{MsFlags, mount};
use sandbox_fs::mount_api;
use sandbox_fs::policy::{self, PolicyInputs, WritePlan};
use tracing::{debug, info, warn};

use super::whole_tree::{open_grant, refuse_whole_tree};
use super::{ChildEnv, ProcessManager};
use crate::Result;
use crate::error::Error;

/// What comes back at its path after a mount covered the folder around it.
pub(super) struct CarriedMount {
    target: PathBuf,
    /// Whether the mount point, or the link, is made as a file.
    is_file: bool,
    what: Carried,
}

enum Carried {
    /// A mount cloned out of the tree.
    Tree(OwnedFd),
    /// The link by which the launch was given a path, made again to the path
    /// it led to when it was checked ([`super::granted_paths`]).
    Link {
        real: PathBuf,
        /// The folder that is covered, which holds the link.
        covered: PathBuf,
    },
}

impl CarriedMount {
    /// The target, when the carried mount is a file's, or a link.
    pub(super) fn file_target(&self) -> Option<&Path> {
        self.is_file.then_some(self.target.as_path())
    }

    /// Where the carried mount goes.
    pub(super) fn target(&self) -> &Path {
        &self.target
    }
}

fn fs_err(context: &str, err: sandbox_fs::error::Error) -> Error {
    Error::Execution(format!("{context}: {err}"))
}

/// Make the link `name` to `real` again, unless the mount over `covered`, the
/// folder that holds it, still shows it, as a home layer does. It is not made
/// through another link below `covered`, which could lead out of that mount.
fn make_link(real: &Path, name: &Path, covered: &Path) -> Result<()> {
    if std::fs::symlink_metadata(name).is_ok()
        || name
            .ancestors()
            .skip(1)
            .take_while(|folder| *folder != covered)
            .any(Path::is_symlink)
    {
        return Ok(());
    }
    if let Some(folder) = name.parent() {
        std::fs::create_dir_all(folder)
            .map_err(|e| fs_err("make a granted link again", e.into()))?;
    }
    std::os::unix::fs::symlink(real, name)
        .map_err(|e| fs_err("make a granted link again", e.into()))?;
    debug!(name = %name.display(), target = %real.display(), "granted link made again");
    Ok(())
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

/// What stays visible when an empty mount covers a folder.
#[derive(Debug, Default, PartialEq, Eq)]
struct Kept {
    /// Cloned before the folder is covered and attached again at their paths.
    trees: Vec<PathBuf>,
    /// Links that are made again, each with the place it leads to.
    links: Vec<(PathBuf, PathBuf)>,
}

/// What of `carry` stays visible when `dir` is covered.
///
/// A name in `carry` that a link leads elsewhere is kept as a link. A clone of
/// the place it leads to, attached under that name, would be a second view of
/// that place without the covers that are laid on the first one afterwards.
/// So a name counts by the place it leads to as well: one that lies elsewhere
/// and leads below `dir` keeps that place.
fn kept_below(dir: &Path, carry: &[PathBuf]) -> Kept {
    let real_dir = resolved(dir);
    let mut names = carry.to_vec();
    for path in carry.iter().filter(|path| path.is_absolute()) {
        let place = resolved(path);
        if place != real_dir {
            names.extend(place.strip_prefix(&real_dir).ok().map(|rest| dir.join(rest)));
        }
    }
    let mut kept = Kept::default();
    for name in top_level_under(dir, &names) {
        if !name.exists() {
            continue;
        }
        let real = resolved(&name);
        let below = name.strip_prefix(dir).unwrap_or(Path::new(""));
        if real == real_dir.join(below) {
            kept.trees.push(name);
            continue;
        }
        if let Ok(rest) = real.strip_prefix(&real_dir) {
            // A link back to the covered folder itself keeps nothing of it.
            if !rest.as_os_str().is_empty() {
                kept.trees.push(dir.join(rest));
            }
        }
        kept.links.push((name, real));
    }
    kept.trees = top_level_under(dir, &kept.trees);
    kept
}

/// Open `target`, which [`kept_below`] found to lie in `dir` with no link below
/// it. A link that was put there since is not followed to another place.
fn open_kept(dir: &Path, target: &Path) -> Result<OwnedFd> {
    let opened = open_grant(target, true)?;
    let place = resolved(dir).join(target.strip_prefix(dir).unwrap_or(Path::new("")));
    let found = mount_api::place_of(opened.as_fd()).map_err(|e| fs_err("look at a mount", e))?;
    // The kernel names a file that was replaced below a mount this way.
    let mut replaced = place.clone().into_os_string();
    replaced.push(" (deleted)");
    if found != place && found.as_os_str() != replaced {
        return Err(Error::Execution(format!(
            "the sandbox is not started: {} was replaced while it was set up",
            target.display()
        )));
    }
    Ok(opened)
}

/// The first of `hidden` that a link leads `path` into: `path` does not lie at
/// or below it by its name, and the place it leads to does.
///
/// A cover carries such a place across (`kept_below`), which is right for a
/// mount the launch was given by that name. An ephemeral overlay and a host
/// mount that the AgentHarborFS overlay attaches again are no such grant: they
/// stay hidden with the path.
pub fn led_into<'a>(path: &Path, hidden: &'a [PathBuf]) -> Option<&'a PathBuf> {
    if hidden.is_empty() {
        return None;
    }
    let place = resolved(path);
    hidden
        .iter()
        .find(|hidden| !path.starts_with(hidden) && place.starts_with(resolved(hidden)))
}

/// What a launch hides from a path that nobody granted by its name.
struct HiddenFromUngranted {
    /// Hidden for what lies there.
    places: Vec<PathBuf>,
    /// Hidden only because the host view leaves them out.
    host_view: Vec<PathBuf>,
}

impl HiddenFromUngranted {
    /// The hidden path that a link leads `path` into ([`led_into`]).
    ///
    /// What the host view leaves out does not count for a path that lies in it
    /// by its own name: such a tool cache is shown (`~/.cargo`, kept as a link
    /// to another disk, with both outside the view).
    fn led_into(&self, path: &Path) -> Option<&PathBuf> {
        led_into(path, &self.places).or_else(|| {
            if self.host_view.iter().any(|left_out| path.starts_with(left_out)) {
                return None;
            }
            led_into(path, &self.host_view)
        })
    }
}

/// `path` with every symbolic link resolved when it exists, else as given.
///
/// The whole-root hiding compares state roots with the paths it carries
/// across them, and mounts over the root; the kernel resolves links on both
/// (a mount lands on the link's target). A root reached through a link
/// (`~/.agent-harbor` pointing to `/data/ah`) and a grant given in the
/// resolved form (`/data/ah/agents/claude`), or the other way round, must
/// compare as the same place, so both sides are resolved the same way. A
/// path that does not exist has nothing to resolve and keeps its text.
pub(crate) fn resolved(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Why the Agent Harbor state root `root` cannot be hidden whole (see
/// [`ProcessManager::hide_state_roots_whole`]), or `None` when it can.
/// `grants` are the paths the launch itself makes reachable (its mounts and
/// overlays, its read-only and writable areas, its working directory), not
/// counting the endpoint directories; `user_home` is the `HOME` the roots
/// were resolved from (the launcher's), and `workload_home` the one the
/// workload runs with. Every path is compared as given, so the caller
/// passes them all [`resolved`].
///
/// - `/` is never a root to hide: it would take the whole tree with it.
/// - A root the launch grants itself (a `--mount-rw` of `$AH_HOME`) is the
///   caller's explicit decision to expose it: it cannot be both covered and
///   granted.
/// - A root that is the user's `HOME` or an ancestor of it would hide the
///   user's files, not only Agent Harbor's.
/// - A root that is the workload's `HOME` would take the home with it
///   (`AH_HOME` set to `HOME`). A workload home strictly inside a root (an
///   agent's managed home under `$AH_HOME/agents/`) is carried instead.
///
/// Such a root keeps the entry-by-entry hiding, which covers only what
/// exists when the sandbox starts. An endpoint directory that is the root
/// (the transition path `$AH_HOME/task-manager.sock`) is no reason: its one
/// socket is carried on its own.
pub(crate) fn whole_root_hiding_blocker(
    root: &Path,
    grants: &[PathBuf],
    user_home: Option<&Path>,
    workload_home: Option<&Path>,
) -> Option<&'static str> {
    if root.parent().is_none() {
        return Some("the root is `/`");
    }
    if grants.iter().any(|path| path == root) {
        return Some("the launch grants the root itself");
    }
    if user_home.is_some_and(|home| home.starts_with(root)) {
        return Some("the root is the user's HOME or contains it");
    }
    if workload_home == Some(root) {
        return Some("the root is the workload's HOME");
    }
    None
}

/// The transition sockets of the endpoint directories `plan` does not carry
/// (a daemon with an `AH_HOME` too long for its leaf binds
/// `$AH_HOME/task-manager.sock`, and `$AH_HOME` holds the managed homes): the
/// one path of such a directory the workload is handed.
pub(super) fn transition_sockets(plan: &WritePlan) -> Vec<PathBuf> {
    use std::os::unix::fs::FileTypeExt as _;
    plan.skipped_ipc_endpoint_dirs
        .iter()
        .map(|dir| {
            resolved(dir)
                .join(ah_domain_types::agent_harbor_state::TASK_MANAGER_TRANSITION_SOCKET_FILE_NAME)
        })
        .filter(|socket| {
            std::fs::symlink_metadata(socket).is_ok_and(|meta| meta.file_type().is_socket())
        })
        .collect()
}

impl ProcessManager {
    /// Hide each existing Agent Harbor state root whole, behind an empty
    /// tmpfs, carrying across it only what the launch hands the workload
    /// inside it (SDS1, note of 2026-11-25; `Local-Sandboxing-on-Linux.md`
    /// §5.4.1). Returns the roots hidden and the endpoint files carried
    /// across them on their own, which [`Self::apply_sealing`] seals again
    /// last.
    ///
    /// A mount can only cover a path that exists, so covering each sensitive
    /// entry (what [`Self::hide_agent_harbor_state`] does for the rest of
    /// the set) leaves visible an entry created after the sandbox started:
    /// the daemon's `daemon.sock`, `acp.sock` and `server.pid`, bound or
    /// written by a daemon that starts during the session, and the same
    /// entries after a restart, because unlinking or renaming over a mount
    /// point from another mount namespace detaches that namespace's mount
    /// (Linux 3.18 and later). A read-only mount does not stop `connect(2)`
    /// to a pathname socket, so even a read-only view of the root would hand
    /// the workload the control socket. A tmpfs over the root itself covers
    /// whatever the daemon creates in it later, at any time. The launcher
    /// created the missing roots before it forked
    /// (`ah_domain_types::agent_harbor_state::ensure_state_roots_exist`), so
    /// each has something to cover.
    ///
    /// What a workload legitimately uses inside a state root is carried, as
    /// [`Self::hide_carrying`] carries any sandbox mount:
    ///
    /// - the sandbox's own mounts and overlays (the AH-managed agent home
    ///   `$AH_HOME/agents/<agent>`, the session's
    ///   `recordings/<session>/artifacts`, the safety preflight's scratch
    ///   directory, any `--mount-rw`/`--mount-ro` path);
    /// - the Agent Harbor endpoint directories (`run/task-manager/`,
    ///   `Auto-Daemonization.md` AD-AREQ10) and preserved endpoints, which
    ///   [`Self::apply_sealing`] then seals read-only as before. When an
    ///   endpoint directory is the root itself (an `AH_HOME` too long for the
    ///   leaf's socket path, whose launch hands the workload the transition
    ///   path `$AH_HOME/task-manager.sock`), only that socket is carried, as
    ///   a bind of the one path, read-only. A bind is of the socket's inode:
    ///   a daemon that unlinks and binds it again during the session detaches
    ///   the bind, and the new socket is not reachable from this sandbox;
    /// - the planned read-only and writable areas, the working directory and
    ///   the workload's `HOME` when it lies inside a root;
    /// - the user configuration files under the root (`$AH_HOME/config.toml`),
    ///   which [`Self::protect_agent_harbor_config`] then seals read-only as
    ///   before. One that is a link stays a link: the file it leads to is
    ///   sealed, the link itself is in the sandbox's own empty mount.
    ///
    /// Everything else in a root is the daemon's or the launcher's and is
    /// not the workload's to read: databases, keys, recordings, the
    /// endpoints, PID and lock files, logs and caches. A root that
    /// [`whole_root_hiding_blocker`] refuses keeps the entry-by-entry
    /// hiding. Roots, grants and carried paths are compared [`resolved`], so
    /// a root reached through a symbolic link is covered at its target and
    /// a path given in either form is carried. A carried path that holds a
    /// daemon directory (`daemon_state_dir_at_or_below`) is logged. The tmpfs is `0755` so that a carried path stays reachable
    /// when the mount is made as namespace root (subordinate ID maps); it is
    /// empty, so the mode reveals nothing. Fails closed.
    pub(super) fn hide_state_roots_whole(
        &self,
        roots: &[PathBuf],
        user_home: Option<&Path>,
        workload_home: Option<&Path>,
        plan: &WritePlan,
        protected: &ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig,
        mounted_overlays: &[PathBuf],
    ) -> Result<(Vec<PathBuf>, Vec<PathBuf>)> {
        use ah_domain_types::agent_harbor_state::{
            TASK_MANAGER_TRANSITION_SOCKET_FILE_NAME, daemon_state_dir_at_or_below,
        };
        let mut given_grants = self.sandbox_mount_targets();
        given_grants.extend(mounted_overlays.iter().cloned());
        given_grants.extend(plan.readonly_paths.iter().cloned());
        given_grants.extend(plan.writable.iter().cloned());
        if let Some(fs) = self.filesystem_config.as_ref() {
            given_grants.extend(fs.working_dir.iter().map(PathBuf::from));
        }
        given_grants.extend(self.config.working_dir.iter().map(PathBuf::from));
        given_grants.retain(|path| path.is_absolute());
        // Every comparison below is between resolved paths (see [`resolved`]).
        let absolute_resolved =
            |path: Option<&Path>| path.filter(|p| p.is_absolute()).map(resolved);
        let grants: Vec<PathBuf> = given_grants.iter().map(|path| resolved(path)).collect();
        let user_home = absolute_resolved(user_home);
        let workload_home = absolute_resolved(workload_home);
        // Every endpoint directory the launch asked for, carried by the write
        // plan or not: one that is a root is reachable through the root only.
        let endpoint_dirs: Vec<PathBuf> = plan
            .ipc_endpoint_dirs
            .iter()
            .chain(&plan.skipped_ipc_endpoint_dirs)
            .map(|dir| resolved(dir))
            .collect();
        // What is carried, in both forms: the resolved one is what lies under
        // a resolved root, and the given one keeps a carried path that is
        // itself a link reachable at its own path, as any covering mount in
        // this module carries it.
        let mut carry: Vec<PathBuf> = Vec::new();
        for path in given_grants
            .iter()
            .chain(&plan.ipc_endpoint_dirs)
            .chain(&plan.preserved_ipc_paths)
            .chain(&protected.config_files)
            .chain(workload_home.as_ref())
            .filter(|path| path.is_absolute())
        {
            for form in [path.clone(), resolved(path)] {
                if !carry.contains(&form) {
                    carry.push(form);
                }
            }
        }

        // Outermost first: a root inside one already hidden no longer exists
        // in this view (unless it is carried) and is skipped. Two roots that
        // resolve to the same directory are one.
        let mut roots: Vec<PathBuf> =
            roots.iter().filter(|r| r.is_absolute()).map(|r| resolved(r)).collect();
        roots.sort_by(|a, b| {
            (a.components().count(), a.as_path()).cmp(&(b.components().count(), b.as_path()))
        });
        roots.dedup();
        let mut hidden = Vec::new();
        let mut carried_endpoints = Vec::new();
        for root in roots {
            if !root.is_dir() {
                debug!(root = %root.display(), "state root absent from the view; nothing to hide whole");
                continue;
            }
            if let Some(reason) = whole_root_hiding_blocker(
                &root,
                &grants,
                user_home.as_deref(),
                workload_home.as_deref(),
            ) {
                warn!(
                    root = %root.display(),
                    reason,
                    "Agent Harbor state root not hidden whole: only the sensitive entries that \
                     exist now are hidden, and an endpoint the daemon binds later is visible"
                );
                continue;
            }
            // A carried directory comes with everything below it. One that
            // holds a daemon's state (another worktree's daemon directory as
            // the working directory) hands the workload that daemon's
            // endpoints, which hiding the root was meant to cover; the
            // caller chose the path, so this is a warning, not a refusal.
            for path in grants
                .iter()
                .chain(workload_home.as_ref())
                .filter(|path| path.starts_with(&root) && **path != root)
            {
                if let Some(daemon_dir) = daemon_state_dir_at_or_below(path) {
                    warn!(
                        root = %root.display(),
                        carried = %path.display(),
                        daemon_dir = %daemon_dir.display(),
                        "a path carried across a hidden Agent Harbor state root holds a \
                         daemon's directory: that daemon's endpoints there stay reachable"
                    );
                }
            }
            // The root itself is never carried across its own cover (it is
            // here as an endpoint directory, the launch did not grant it);
            // the transition socket in it is carried instead, on its own.
            let mut root_carry: Vec<PathBuf> =
                carry.iter().filter(|path| **path != root).cloned().collect();
            let mut transition = None;
            if endpoint_dirs.contains(&root) {
                let socket = root.join(TASK_MANAGER_TRANSITION_SOCKET_FILE_NAME);
                if std::fs::symlink_metadata(&socket).is_ok() {
                    root_carry.push(socket.clone());
                    transition = Some(socket);
                } else {
                    warn!(
                        root = %root.display(),
                        "the launch's task-manager socket directory is a state root without \
                         a transition socket in it; nothing in the root is carried"
                    );
                }
            }
            self.hide_carrying(&root, "0755", &root_carry).map_err(|e| {
                Error::Execution(format!(
                    "failed to hide the Agent Harbor state root {}: {e}",
                    root.display()
                ))
            })?;
            if let Some(socket) = transition {
                // A mount point: the workload cannot unlink, rename or bind
                // over it; read-only, it cannot change its mode either.
                mount_api::set_readonly_recursive(&socket, true)
                    .map_err(|e| fs_err("seal the carried transition socket read-only", e))?;
                debug!(socket = %socket.display(), "transition socket carried across its root");
                carried_endpoints.push(socket);
            }
            debug!(root = %root.display(), "Agent Harbor state root hidden whole");
            hidden.push(root);
        }
        Ok((hidden, carried_endpoints))
    }

    /// Whether this launch mounts a private `/tmp` (disabled by `tmpfs_size = "0"`).
    pub(super) fn private_tmp_enabled(&self) -> bool {
        let size = self.config.tmpfs_size.as_deref().unwrap_or("256m");
        !(size.is_empty() || size == "0") && Path::new("/tmp").exists()
    }

    /// The sandbox's own mounts, which must stay visible at their paths when
    /// something covers one of their ancestors.
    pub(super) fn sandbox_mount_targets(&self) -> Vec<PathBuf> {
        self.mount_targets_beside(&[])
    }

    /// [`Self::sandbox_mount_targets`] without the host mounts that a link
    /// leads into one of `ipc_dirs`, as into the paths the configuration hides.
    fn mount_targets_beside(&self, ipc_dirs: &[PathBuf]) -> Vec<PathBuf> {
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
            let hidden = self.hidden_from_ungranted(ipc_dirs);
            targets.extend(
                overlay
                    .carried_host_paths
                    .iter()
                    .map(PathBuf::from)
                    .filter(|path| hidden.led_into(path).is_none()),
            );
        }
        targets.retain(|t| t.is_absolute());
        targets
    }

    /// What this launch hides: `ipc_dirs`, the paths its configuration hides in
    /// every posture and, in static mode, the blacklist.
    fn hidden_from_ungranted(&self, ipc_dirs: &[PathBuf]) -> HiddenFromUngranted {
        let mut places = ipc_dirs.to_vec();
        let host_view = self.launch_options.host_view_hidden.clone();
        if let Some(fs) = &self.filesystem_config {
            let hidden = fs.hidden_paths.iter().map(PathBuf::from);
            places.extend(hidden.filter(|path| !host_view.contains(path)));
            let blacklist = fs.blacklist_paths.iter().filter(|_| fs.static_mode);
            places.extend(blacklist.map(PathBuf::from));
        }
        HiddenFromUngranted { places, host_view }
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
        home_layer: Option<&super::home_layer::PreparedHomeLayer>,
    ) -> Result<WritePlan> {
        let Some(fs) = self.filesystem_config.as_ref() else {
            return Ok(WritePlan::default());
        };
        let home_layer_homes = home_layer.map(|layer| layer.homes.clone()).unwrap_or_default();
        // A linked worktree's metadata whose commits come back from the
        // layer is left out of the seal (§5.4.3, "A linked Git worktree").
        let released = home_layer.map(|layer| layer.released.as_slice()).unwrap_or_default();
        let xdg = xdg_runtime_dir.and_then(std::ffi::OsStr::to_str);
        let session_runtime_dirs = policy::session_runtime_dirs(host_uid, xdg);
        let hidden = self.hidden_from_ungranted(&policy::hidden_ipc_dirs(&session_runtime_dirs));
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
                .filter(|overlay| {
                    // A default tool cache can be a link (`~/.cargo` kept on
                    // another disk).
                    let hidden = hidden.led_into(overlay);
                    if let Some(hidden) = hidden {
                        warn!(
                            overlay = %overlay.display(),
                            hidden = %hidden.display(),
                            "no overlay: a link leads it into a hidden path"
                        );
                    }
                    hidden.is_none()
                })
                .collect(),
            readonly_paths: fs
                .readonly_paths
                .iter()
                .map(PathBuf::from)
                .filter(|path| !released.contains(path))
                .collect(),
            blacklist_paths: fs.blacklist_paths.iter().map(PathBuf::from).collect(),
            private_tmp: self.private_tmp_enabled(),
            session_runtime_dirs,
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
            home_layer_homes,
        };
        policy::plan_write_policy(&inputs)
            .map_err(|e| Error::Execution(format!("invalid sandbox filesystem policy: {e}")))
    }

    /// Clone every existing path in `carry` that lies under `dir`, and note
    /// the links under it by which the launch was given a path
    /// ([`kept_below`]). A path to write to was resolved when it was checked,
    /// and its link leads there again, wherever the name leads by now. A link
    /// that lies in something carried is not noted: it is there, or its folder
    /// on the host no longer holds it.
    pub(super) fn clone_mounts_under(
        &self,
        dir: &Path,
        carry: &[PathBuf],
    ) -> Result<Vec<CarriedMount>> {
        let Kept {
            trees,
            links: found,
        } = kept_below(dir, carry);
        let mut carried = trees
            .into_iter()
            .map(|target| {
                let is_file = !target.is_dir();
                let tree =
                    mount_api::clone_opened(open_kept(dir, &target)?.as_fd()).map_err(|e| {
                        fs_err(
                            &format!("carry {} across a covering mount", target.display()),
                            e,
                        )
                    })?;
                Ok(CarriedMount {
                    target,
                    is_file,
                    what: Carried::Tree(tree),
                })
            })
            .collect::<Result<Vec<CarriedMount>>>()?;
        let checked = self.launch_options.granted_paths.links();
        let found: Vec<(&Path, &Path)> = found
            .iter()
            .map(|(name, real)| (name.as_path(), real.as_path()))
            .filter(|(name, _)| !checked.iter().any(|(known, _)| known == name))
            .collect();
        let mut links: Vec<(&Path, &Path)> = checked
            .into_iter()
            .filter(|(name, real)| *name != dir && name.starts_with(dir) && real.exists())
            .chain(found)
            .collect();
        // Outermost first: a link is not made below another one.
        links.sort_by_key(|(name, _)| name.components().count());
        for (name, real) in links {
            if carried.iter().any(|other| name.starts_with(&other.target)) {
                continue;
            }
            carried.push(CarriedMount {
                target: name.to_path_buf(),
                is_file: true,
                what: Carried::Link {
                    real: real.to_path_buf(),
                    covered: dir.to_path_buf(),
                },
            });
        }
        Ok(carried)
    }

    /// Put what [`Self::clone_mounts_under`] took back in place, in the mount
    /// that covers the folder now.
    pub(super) fn reattach(carried: Vec<CarriedMount>) -> Result<()> {
        for m in carried {
            let tree = match &m.what {
                Carried::Tree(tree) => tree,
                Carried::Link { real, covered } => {
                    make_link(real, &m.target, covered)?;
                    continue;
                }
            };
            mount_api::ensure_mountpoint(&m.target, m.is_file)
                .and_then(|()| mount_api::attach_tree(tree, &m.target))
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

    /// Point the workload's temporary directory at a private one when the one
    /// it inherits takes no writes in the sandbox (a `TMPDIR` outside every
    /// writable area, such as `/scratch/me`, or in a hidden directory). A
    /// program that finds its `TMPDIR` read-only fails at its first temporary
    /// file. The inherited directory itself stays as the policy left it.
    ///
    /// Runs last, on the finished mount tree and environment. `/tmp` is
    /// the private tmpfs; `/var/tmp` is the private one beside the home
    /// layers, for a sandbox without a private `/tmp` (`--tmpfs-size 0`).
    /// Where neither takes writes (static mode without a private `/tmp`), the
    /// variables stay as they are.
    pub(super) fn keep_temp_dir_writable(child_env: &mut ChildEnv) {
        let Some(private) = ["/tmp", "/var/tmp"].into_iter().find(|d| takes_writes(Path::new(d)))
        else {
            debug!("no writable temporary directory in the sandbox; TMPDIR stays");
            return;
        };
        for key in ["TMPDIR", "TMP", "TEMP"] {
            let inherited = match child_env.get(key) {
                Some(dir) => PathBuf::from(dir),
                // Without a `TMPDIR` programs use `/tmp`.
                None if key == "TMPDIR" => PathBuf::from("/tmp"),
                None => continue,
            };
            if inherited.is_absolute() && !takes_writes(&inherited) {
                debug!(key, inherited = %inherited.display(), private, "the inherited temporary directory takes no writes in the sandbox");
                child_env.set(key, private);
            }
        }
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
        refuse_whole_tree(&plan.overlays)?;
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
            let place = match open_grant(overlay, true) {
                Ok(place) => place,
                Err(refusal @ Error::Config(_)) => return Err(refusal),
                Err(e) => {
                    warn!(path = %overlay.display(), error = %e, "overlay not reachable; skipped");
                    continue;
                }
            };
            match mount_api::mount_ephemeral_overlay(place.as_fd(), overlay, &scratch, index) {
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

    /// In each of `roots` that is not in `hidden_roots` (one that
    /// [`whole_root_hiding_blocker`] refused), hide the directories that hold
    /// other agents' and other sessions' data
    /// (`ah_domain_types::agent_harbor_state::MANAGED_AGENT_DIR_NAMES`),
    /// carrying across what the launch grants inside them and the user's and
    /// the workload's `homes`. Fails closed.
    pub(super) fn hide_agent_dirs_of_visible_roots(
        &self,
        roots: &[PathBuf],
        hidden_roots: &[PathBuf],
        homes: [Option<&Path>; 2],
        plan: &WritePlan,
        mounted_overlays: &[PathBuf],
    ) -> Result<()> {
        let mut carry: Vec<PathBuf> = Vec::new();
        for path in self
            .sandbox_mount_targets()
            .iter()
            .chain(mounted_overlays)
            .chain(&plan.readonly_paths)
            .chain(&plan.writable)
            .map(PathBuf::as_path)
            .chain(self.config.working_dir.as_deref().map(Path::new))
            .chain(
                self.filesystem_config
                    .iter()
                    .filter_map(|fs| fs.working_dir.as_deref().map(Path::new)),
            )
            .chain(homes.into_iter().flatten())
            .filter(|path| path.is_absolute())
        {
            for form in [path.to_path_buf(), resolved(path)] {
                if !carry.contains(&form) {
                    carry.push(form);
                }
            }
        }
        for root in roots.iter().filter(|root| root.is_absolute()).map(|root| resolved(root)) {
            if hidden_roots.contains(&root) {
                continue;
            }
            for name in ah_domain_types::agent_harbor_state::MANAGED_AGENT_DIR_NAMES {
                let dir = resolved(&root.join(name));
                if !dir.is_dir() {
                    continue;
                }
                warn!(
                    dir = %dir.display(),
                    "hidden in an Agent Harbor state root that is not hidden whole; what the \
                     launch does not grant there is unreadable, and writes to it are discarded"
                );
                self.hide_carrying(&dir, "0755", &carry).map_err(|e| {
                    Error::Execution(format!("failed to hide {}: {e}", dir.display()))
                })?;
            }
        }
        Ok(())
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
        let mut carry = self.mount_targets_beside(&plan.hidden_ipc_dirs);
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
    ///
    /// `carried_endpoints` are the endpoint files carried across a hidden
    /// state root on their own ([`Self::hide_state_roots_whole`]): sealed
    /// read-only again here, after the writable areas are re-opened, for the
    /// same reason as the endpoint directories.
    ///
    /// Each directory above an endpoint in a home with a layer is pinned: the
    /// workload may write there, and must not move the endpoint's directory
    /// away and put its own at that path (§5.4.3).
    pub(super) fn apply_sealing(
        &self,
        plan: &WritePlan,
        mounted_overlays: &[PathBuf],
        private_areas: &[PathBuf],
        carried_endpoints: &[PathBuf],
    ) -> Result<()> {
        self.seal_tree(plan, mounted_overlays, private_areas)?;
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
        for socket in carried_endpoints {
            mount_api::set_readonly_recursive(socket, true).map_err(|e| {
                fs_err(
                    &format!("seal the carried endpoint {} read-only", socket.display()),
                    e,
                )
            })?;
        }
        // What the home layers carried on their own (`mount_home_layers`).
        let in_a_layer =
            |path: &PathBuf| plan.home_layers.iter().any(|home| path.starts_with(home));
        let mut endpoints: Vec<PathBuf> =
            transition_sockets(plan).into_iter().filter(in_a_layer).collect();
        for socket in &endpoints {
            mount_api::bind_readonly(socket, socket).map_err(|e| {
                fs_err(
                    &format!("seal the endpoint {} read-only", socket.display()),
                    e,
                )
            })?;
        }
        endpoints.extend(
            plan.ipc_endpoint_dirs
                .iter()
                .filter(|dir| dir.is_dir())
                .map(|dir| resolved(dir))
                .filter(in_a_layer),
        );
        pin_renamable_ancestors(&endpoints)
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
        // forked (`AgentHarborProtectedConfig::ensure_exist_for_launch`),
        // before the workload existed, except one under the account's passwd
        // home it could not write, where the workload cannot create it
        // either. One that is absent here is absent from this sandbox's VIEW
        // (a session sandbox replaces the home directory) or is such a
        // skipped path: what the workload creates at that path cannot reach
        // the host one.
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

    pub(super) fn seal_tree(
        &self,
        plan: &WritePlan,
        mounted_overlays: &[PathBuf],
        private_areas: &[PathBuf],
    ) -> Result<()> {
        if plan.seal_root {
            let writable = plan.writable_after_overlays(mounted_overlays, private_areas);
            refuse_whole_tree(&writable)?;
            mount_api::set_readonly_recursive(Path::new("/"), true)
                .map_err(|e| fs_err("seal the sandbox mount tree read-only", e))?;
            for writable in &writable {
                // A pinned directory is re-opened through a descriptor
                // verified to be the validated directory, so a path swapped
                // during the setup cannot make anything else writable.
                if let Some(bind) = self.pinned_bind_for(writable) {
                    bind.bind_onto_itself(Some(true))?;
                    continue;
                }
                // Opened here and not before the loop: an area below another
                // one lies on the mount that the outer one has just got.
                let area = match open_grant(writable, true) {
                    Ok(area) => area,
                    Err(refusal @ Error::Config(_)) => return Err(refusal),
                    Err(e) => {
                        debug!(path = %writable.display(), error = %e, "writable area absent; nothing to re-open");
                        continue;
                    }
                };
                // Mounts that arrived read-only and locked from an enclosing
                // sandbox (a nested launcher's hidden state inside the
                // workspace it hands on, §31.2) stay read-only; everything
                // else in the area becomes writable.
                let kept_read_only = mount_api::bind_opened(area.as_fd(), area.as_fd())
                    .and_then(|mount| mount_api::reopen_writable(mount.as_fd()))
                    .map_err(|e| {
                        fs_err(
                            &format!("re-open the writable area {}", writable.display()),
                            e,
                        )
                    })?;
                if !kept_read_only.is_empty() {
                    info!(
                        area = %writable.display(),
                        ?kept_read_only,
                        "mounts locked read-only by an enclosing sandbox stay read-only in a writable area"
                    );
                }
            }
            // Dynamic mode's read-only paths (§5.4.3): one inside a re-opened
            // area, or equal to one, was just made writable with it, so it is
            // sealed again, and the areas inside it are re-opened after. One
            // outside every area is read-only by the root seal already.
            // Outermost first: re-opening an area inside a path would undo
            // the seal of a path inside that area made before it. Fail
            // closed.
            // Resolved, as the mount below resolves it: a path named through
            // a link is compared and ordered where it really lies.
            let mut readonly_paths: Vec<PathBuf> =
                plan.readonly_paths.iter().map(|path| resolved(path)).collect();
            readonly_paths.sort_by_key(|path| path.components().count());
            // Each area as named and resolved.
            let areas: Vec<(&PathBuf, PathBuf)> =
                writable.iter().map(|area| (area, resolved(area))).collect();
            let holds = |area: &(&PathBuf, PathBuf), path: &Path| {
                path.starts_with(area.0) || path.starts_with(&area.1)
            };
            for path in &readonly_paths {
                if !path.exists() || !areas.iter().any(|area| holds(area, path)) {
                    continue;
                }
                mount_api::bind_onto_itself(path)
                    .and_then(|()| mount_api::set_readonly_recursive(path, true))
                    .map_err(|e| fs_err(&format!("seal {} read-only", path.display()), e))?;
                debug!(path = %path.display(), "read-only path inside a writable area sealed");
                // Inside by where the area really lies, and re-opened there from
                // a descriptor: a link put on that path since is not followed.
                let inside = areas
                    .iter()
                    .filter(|(_, real)| real.starts_with(path) && real != path)
                    .map(|(_, real)| real);
                for inner in inside {
                    let area = open_kept(path, inner)?;
                    mount_api::reopen_writable(area.as_fd()).map_err(|e| {
                        fs_err("re-open a writable area inside a read-only path", e)
                    })?;
                }
            }
            info!(?writable, "sandbox mount tree sealed read-only");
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
///
/// `passwd_home`, the account's own home (its password-database entry,
/// `ah_domain_types::agent_harbor_state::account_home_for_launch`), adds the
/// account's own configuration under it, whatever the environment says
/// (Direct-Sandbox-Launch.md § The launcher's environment).
pub(super) fn host_protected_config(
    daemon_dir: Option<&Path>,
    passwd_home: Option<&Path>,
) -> ah_domain_types::agent_harbor_state::AgentHarborProtectedConfig {
    use ah_domain_types::agent_harbor_state::{
        STEP_UP_FACTORS_FILE_NAME, StatePlatform, agent_harbor_protected_config_with_account,
    };
    // The system file `config_core::paths::system_config_path` reads on
    // Linux. Unreadable or without the key: no redirection to protect.
    let system_key = std::fs::read_to_string("/etc/agent-harbor/config.toml")
        .ok()
        .and_then(|text| text.parse::<toml::Table>().ok())
        .and_then(|table| table.get("user-config-location")?.as_str().map(str::to_owned));
    let worktree_suffix = ah_domain_types::workspace::get_worktree_suffix();
    let mut protected = agent_harbor_protected_config_with_account(
        StatePlatform::Linux,
        &|key| std::env::var_os(key),
        system_key.as_deref(),
        worktree_suffix.as_deref(),
        passwd_home,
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
                    "a renamable ancestor of Agent Harbor's configuration or endpoints is a \
                     symbolic link: the sandbox cannot stop the workload from replacing it"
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

/// Whether `dir` is a directory on a mount that is not read-only.
fn takes_writes(dir: &Path) -> bool {
    use nix::sys::statvfs::{FsFlags, statvfs};
    dir.is_dir() && statvfs(dir).is_ok_and(|fs| !fs.flags().contains(FsFlags::ST_RDONLY))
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

    /// The link by which the launch was given a path to write to is made again
    /// to the place that was checked, though it leads elsewhere by the time its
    /// folder is covered. Any other link is made again to where it leads.
    /// Nothing but links is carried here, which needs no rights to mount.
    ///
    /// Falsifying mutation: leave out the filter of `found`, and chain `found`
    /// before the checked links.
    #[test]
    fn a_covered_link_is_made_again_to_the_place_that_was_checked() {
        use super::super::ProcessConfig;
        use super::super::granted_paths::GrantedPaths;
        use std::os::unix::fs::symlink;

        let scratch = tempfile::tempdir().unwrap();
        let base = scratch.path().canonicalize().unwrap();
        let [covered, checked, other] = ["covered", "checked", "other"].map(|name| base.join(name));
        for dir in [&covered, &checked, &other] {
            std::fs::create_dir(dir).unwrap();
        }
        let (written, read) = (covered.join("written"), covered.join("read"));
        symlink(&checked, &written).unwrap();
        symlink(&other, &read).unwrap();
        let manager = ProcessManager::with_config(ProcessConfig::default())
            .with_granted_paths(GrantedPaths::resolve([written.clone()]));
        std::fs::remove_file(&written).unwrap();
        symlink(&other, &written).unwrap();

        let carried = manager
            .clone_mounts_under(&covered, &[written.clone(), read.clone()])
            .expect("only links");
        // The empty folder that a cover shows.
        std::fs::rename(&covered, base.join("aside")).unwrap();
        std::fs::create_dir(&covered).unwrap();
        ProcessManager::reattach(carried).expect("the links are made again");

        assert_eq!(std::fs::read_link(&written).unwrap(), checked, "as checked");
        assert_eq!(std::fs::read_link(&read).unwrap(), other, "as found");
    }

    /// A granted link is not turned into a second view of the place it leads
    /// to: it stays a link, and that place is cloned only where it lies in the
    /// covered folder itself.
    #[test]
    fn a_granted_link_below_a_covered_folder_stays_a_link() {
        let scratch = tempfile::tempdir().unwrap();
        let base = scratch.path().canonicalize().unwrap();
        let (covered, elsewhere) = (base.join("covered"), base.join("elsewhere"));
        for dir in [
            covered.join("own/sub"),
            covered.join("named"),
            elsewhere.join("sub"),
        ] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let link = |name: &str, target: &Path| {
            let link = covered.join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            link
        };
        let out = link("out", &elsewhere);
        let inside = link("inside", &covered.join("own/sub"));
        let back = link("back", &covered);
        let around = base.join("around");
        std::os::unix::fs::symlink(&covered, &around).unwrap();

        // (granted, cloned, links). A folder covered under a link's name is
        // no link below it.
        let cases = [
            (
                vec![out.clone()],
                vec![],
                vec![(out.clone(), elsewhere.clone())],
            ),
            (
                vec![out.join("sub")],
                vec![],
                vec![(out.join("sub"), elsewhere.join("sub"))],
            ),
            (
                vec![
                    inside.clone(),
                    covered.join("named"),
                    covered.join("missing"),
                ],
                vec![covered.join("named"), covered.join("own/sub")],
                vec![(inside.clone(), covered.join("own/sub"))],
            ),
            // Not the covered folder itself: it would lie over its own cover.
            (
                vec![back.clone()],
                vec![],
                vec![(back.clone(), covered.clone())],
            ),
        ];
        for (granted, trees, links) in cases {
            let mut kept = kept_below(&covered, &granted);
            kept.trees.sort();
            assert_eq!(kept, Kept { trees, links }, "granted: {granted:?}");
        }
        assert_eq!(
            kept_below(&around, &[around.join("named")]),
            Kept {
                trees: vec![around.join("named")],
                links: Vec::new()
            },
        );
        // A name elsewhere that leads into the covered folder keeps the place
        // it leads to, and one that leads to the folder itself keeps nothing.
        let into = base.join("into");
        std::os::unix::fs::symlink(covered.join("own"), &into).unwrap();
        assert_eq!(
            kept_below(&covered, &[into.join("sub"), around.clone()]),
            Kept {
                trees: vec![covered.join("own/sub")],
                links: Vec::new()
            },
        );

        // What was found is opened, and not another place behind a new link.
        open_kept(&covered, &covered.join("own/sub")).expect("as it was found");
        std::fs::rename(covered.join("own"), base.join("moved")).unwrap();
        link("own", &elsewhere);
        let said = open_kept(&covered, &covered.join("own/sub")).expect_err("another place");
        assert!(said.to_string().contains("was replaced"), "{said}");
    }

    /// What nobody granted does not come back through a link: an ephemeral
    /// overlay (a default tool cache) and a host mount that the AgentHarborFS
    /// overlay attaches again are left out when a link leads them, or the
    /// hidden path itself, to a place at or below a hidden path. It holds for
    /// a path hidden in every posture and for a blacklisted one. Controls: one
    /// that a link leads beside the hidden path is kept, and so is everything
    /// when nothing is hidden.
    #[test]
    fn an_overlay_or_a_host_mount_led_into_a_hidden_path_is_left_out() {
        let scratch = tempfile::tempdir().unwrap();
        let base = scratch.path().canonicalize().unwrap();
        let (hidden, beside, work) = (base.join("hidden"), base.join("beside"), base.join("work"));
        for dir in [&hidden.join("cargo"), &beside.join("npm"), &work] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let link = |name: &str, target: &Path| {
            let link = base.join(name);
            std::os::unix::fs::symlink(target, &link).unwrap();
            link
        };
        let into = link("into", &hidden.join("cargo"));
        let onto = link("onto", &hidden);
        let past = link("past", &beside.join("npm"));
        let by_link = link("hidden-by-link", &hidden);
        let text = |paths: &[&PathBuf]| -> Vec<String> {
            paths.iter().map(|path| path.to_str().unwrap().to_string()).collect()
        };
        // (hidden, given, left)
        let real = hidden.join("cargo");
        let cases = [
            (vec![], vec![&into, &onto, &past], vec![&into, &onto, &past]),
            (vec![&hidden], vec![&into, &onto, &past], vec![&past]),
            (vec![&by_link], vec![&into, &real, &past], vec![&past]),
        ];
        for (hidden, given, left) in cases {
            for listed_in_every_posture in [true, false] {
                let (hidden_paths, blacklist_paths) = if listed_in_every_posture {
                    (text(&hidden), Vec::new())
                } else {
                    (Vec::new(), text(&hidden))
                };
                let manager = ProcessManager::with_config(super::super::ProcessConfig {
                    command: vec!["true".to_string()],
                    working_dir: Some(work.to_str().unwrap().to_string()),
                    agentharborfs_overlay: Some(super::super::AgentHarborFsOverlayConfig {
                        fuse_mount_path: "/srv/clone".to_string(),
                        branch_view_path: "/srv/clone".to_string(),
                        branch_id: None,
                        bind_target: None,
                        carried_host_paths: text(&given),
                    }),
                    ..super::super::ProcessConfig::default()
                })
                .with_filesystem_config(sandbox_fs::FilesystemConfig {
                    static_mode: true,
                    overlay_paths: text(&given),
                    hidden_paths,
                    blacklist_paths,
                    ..sandbox_fs::FilesystemConfig::default()
                });
                let case = format!("{hidden:?}, in every posture: {listed_in_every_posture}");
                let plan = manager.write_plan(1000, None, None).expect("a plan");
                let left: Vec<PathBuf> = left.iter().map(|path| (*path).clone()).collect();
                assert_eq!(plan.overlays, left, "overlays, hidden: {case}");
                assert!(plan.skipped_overlays.is_empty(), "skipped, hidden: {case}");
                let mut mounts = manager.sandbox_mount_targets();
                assert_eq!(mounts.remove(0), work, "the working directory");
                assert_eq!(mounts, left, "mounts, hidden: {case}");
            }
        }
    }

    /// The same for the host's IPC folders, `/run` and the session's runtime
    /// folder, and the one exception: what only the host view leaves out does
    /// not count for a cache that lies outside the view by its own name. A
    /// folder that is hidden for what lies there still does.
    #[test]
    fn a_link_into_host_ipc_is_left_out_and_one_within_the_host_views_gaps_is_not() {
        let scratch = tempfile::tempdir().unwrap();
        let base = scratch.path().canonicalize().unwrap();
        let (home, disk, runtime) = (base.join("home"), base.join("disk"), base.join("runtime"));
        for dir in [&home, &disk.join("cargo"), &runtime.join("cache")] {
            std::fs::create_dir_all(dir).unwrap();
        }
        let link = |at: PathBuf, target: &Path| {
            std::os::unix::fs::symlink(target, &at).unwrap();
            at
        };
        let to_runtime = link(home.join("to-runtime"), &runtime.join("cache"));
        let to_run = link(home.join("to-run"), Path::new("/run"));
        let cargo = link(home.join(".cargo"), &disk.join("cargo"));
        let outside = link(base.join("outside"), &disk.join("cargo"));
        let given = [&to_runtime, &to_run, &cargo, &outside];
        let text = |paths: &[&PathBuf]| -> Vec<String> {
            paths.iter().map(|path| path.to_str().unwrap().to_string()).collect()
        };
        // (hidden in every posture, of these the host view's, blacklisted, left)
        let cases = [
            (vec![], vec![], vec![], vec![&cargo, &outside]),
            (vec![&home, &disk], vec![&home, &disk], vec![], vec![&cargo]),
            (vec![&home, &disk], vec![&home], vec![], vec![]),
            (vec![&home], vec![&home], vec![&disk], vec![]),
        ];
        for (hidden, host_view, blacklist, left) in cases {
            let case = format!("{hidden:?}, host view {host_view:?}, blacklist {blacklist:?}");
            let manager = ProcessManager::with_config(super::super::ProcessConfig {
                command: vec!["true".to_string()],
                agentharborfs_overlay: Some(super::super::AgentHarborFsOverlayConfig {
                    fuse_mount_path: "/srv/clone".to_string(),
                    branch_view_path: "/srv/clone".to_string(),
                    branch_id: None,
                    bind_target: None,
                    carried_host_paths: text(&given),
                }),
                ..super::super::ProcessConfig::default()
            })
            .with_filesystem_config(sandbox_fs::FilesystemConfig {
                static_mode: true,
                overlay_paths: text(&given),
                hidden_paths: text(&hidden),
                blacklist_paths: text(&blacklist),
                ..sandbox_fs::FilesystemConfig::default()
            })
            .with_host_view_hidden(host_view.into_iter().cloned().collect());
            let plan = manager.write_plan(1000, Some(runtime.as_os_str()), None).expect("a plan");
            let left: std::collections::BTreeSet<PathBuf> =
                left.iter().map(|path| (*path).clone()).collect();
            let overlays = plan.overlays.iter().cloned().collect();
            assert_eq!(left, overlays, "overlays, hidden: {case}");
            let mounts = manager.mount_targets_beside(&plan.hidden_ipc_dirs);
            assert_eq!(left, mounts.into_iter().collect(), "mounts, hidden: {case}");
        }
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

    /// A state root is hidden whole unless it is `/`, the launch grants the
    /// root itself, it is the user's `HOME` or an ancestor of it, or it is
    /// the workload's `HOME`; grants inside it, grants that contain it and a
    /// workload home inside it do not block it.
    #[test]
    fn whole_root_hiding_is_blocked_only_by_the_listed_cases() {
        let root = Path::new("/home/u/.ah");
        let user_home = Some(Path::new("/home/u"));
        let managed_home = p("/home/u/.ah/agents/claude");
        let grants = vec![managed_home.clone(), p("/home/u/work/repo")];
        assert_eq!(
            whole_root_hiding_blocker(root, &grants, user_home, Some(&managed_home)),
            None
        );
        assert_eq!(
            whole_root_hiding_blocker(root, &grants, user_home, user_home),
            None
        );
        assert_eq!(whole_root_hiding_blocker(root, &grants, None, None), None);
        // A workload home inside the root that the launch does not mount is
        // carried.
        assert_eq!(
            whole_root_hiding_blocker(root, &[], user_home, Some(Path::new("/home/u/.ah/h"))),
            None
        );
        // A grant that contains the root (a workspace at `$HOME`) is no blocker.
        assert_eq!(
            whole_root_hiding_blocker(root, &[p("/home/u")], user_home, None),
            None
        );
        // The root granted itself, or `AH_HOME` at the workload's home.
        assert!(whole_root_hiding_blocker(root, &[p("/home/u/.ah")], user_home, None).is_some());
        assert!(whole_root_hiding_blocker(root, &grants, user_home, Some(root)).is_some());
        // The user's HOME, an ancestor of it, and `/` (a daemon directory
        // `AH_DAEMON_DB_PATH` put there), even with the workload's HOME
        // elsewhere.
        for refused in ["/home/u", "/home", "/"] {
            assert!(
                whole_root_hiding_blocker(
                    Path::new(refused),
                    &grants,
                    user_home,
                    Some(&managed_home)
                )
                .is_some(),
                "{refused}"
            );
        }
        assert!(whole_root_hiding_blocker(Path::new("/"), &[], None, None).is_some());
        // A sibling of the user's HOME is not its ancestor.
        assert_eq!(
            whole_root_hiding_blocker(Path::new("/home/u2"), &[], user_home, None),
            None
        );
    }

    /// [`resolved`] follows a symbolic link anywhere in an existing path and
    /// keeps a missing path's text, so a root reached through a link and a
    /// path below its target compare as nested.
    #[test]
    fn resolved_follows_links_and_keeps_missing_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonical");
        let target = base.join("data").join("ah");
        std::fs::create_dir_all(target.join("agents").join("claude")).expect("dirs");
        let link = base.join(".agent-harbor");
        std::os::unix::fs::symlink(&target, &link).expect("symlink");
        assert_eq!(resolved(&link), target);
        assert_eq!(
            resolved(&link.join("agents/claude")),
            target.join("agents/claude")
        );
        assert!(resolved(&link.join("agents/claude")).starts_with(resolved(&link)));
        assert_eq!(resolved(&base.join("missing/x")), base.join("missing/x"));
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
