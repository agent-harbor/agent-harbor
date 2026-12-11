// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session sandboxes: the execution API delegated agent sessions run on.
//!
//! A [`SessionSandbox`] is the native replacement for the bubblewrap
//! provider (`BwrapSandboxProvider` with its `SandboxPolicy`) that the
//! delegated agent layer drove until Bwrap-Retirement M4 removed it. Its
//! configuration mirrors that policy one to one, so the provisioner built on
//! it is a thin adapter:
//!
//! | bubblewrap `SandboxPolicy`             | [`SessionSandboxConfig`]                      |
//! |----------------------------------------|-----------------------------------------------|
//! | `read_write_paths`                     | `writable_paths`                              |
//! | default `--ro-bind` set + `read_only_paths_extra` | `readable_paths`                   |
//! | `network_egress_allowlist: None`       | `network: SessionNetwork::Host`               |
//! | `network_egress_allowlist: Some(list)` | `network: SessionNetwork::Isolated { list }`  |
//! | `execute_in_sandbox(cmd, cwd, env)`    | [`SessionSandbox::run`] / [`SessionSandbox::spawn`] |
//!
//! Every command runs in a fresh sandbox built from the configuration:
//!
//! - **Filesystem.** The host tree is sealed read-only (static mode of
//!   `sandbox-fs`): a write anywhere but the writable paths fails with
//!   `EROFS`. Each writable path is bind-mounted onto itself read-write, so
//!   the workspace is shared with the host. Writable paths are pinned when
//!   the configuration is validated ([`PinnedDirectory`]): every launch
//!   mounts, re-opens and enters exactly the directories that were
//!   validated, and fails closed if a path no longer reaches its directory
//!   (renamed away, or swapped for a symlink or another directory), so a
//!   path swap between validation and launch cannot redirect the writable
//!   bind. Of the read-only tree, only the
//!   [`readable_paths`](SessionSandboxConfig::readable_paths) are visible;
//!   by default that is the set the bubblewrap provider bound
//!   ([`DEFAULT_SESSION_READABLE_PATHS`]), so `/home`, `/root`, `/var`,
//!   `/srv`, `/sys` and everything under `/run` except the system profile
//!   and the setuid wrappers are hidden. Read visibility is part of the
//!   boundary, not only confidentiality: a read-only mount does not stop a
//!   `connect(2)` to a Unix socket, so a visible `/run` would hand the
//!   workload the host's container and virtualization daemons
//!   (`/run/podman/podman.sock`, `/run/libvirt/libvirt-sock`, ...) and,
//!   through them, the host. `/tmp` and `/dev/shm` are private tmpfs
//!   mounts, `/proc` belongs to the sandbox's PID namespace, `/dev` is a
//!   minimal tree like bubblewrap's (`null`, `zero`, `full`, `random`,
//!   `urandom`, `tty`, a private pseudo-terminal instance; no host terminal
//!   or device such as `/dev/kvm` is reachable), credential directories
//!   (`~/.ssh`, ...) are hidden, and so are the host session IPC
//!   directories (`/run/user/<uid>`, the D-Bus system bus).
//! - **Network.** [`SessionNetwork::Isolated`] gives the sandbox a private
//!   network namespace with only loopback, and restricts name resolution to
//!   a synthesized `/etc/hosts` mapping the allowlisted names to loopback
//!   (see [`crate::process::hosts_only`]).
//! - **Identity.** An unprivileged user namespace that maps the caller's UID
//!   and GID to themselves, written directly to `/proc/<pid>/{uid,gid}_map`:
//!   no setuid helper (`newuidmap`, `bwrap`) is involved.
//! - **Privileges.** No capabilities, `NO_NEW_PRIVS`, and the same
//!   deny-risky syscall filter the bubblewrap provider installed. Like that
//!   provider, a session fails closed when the filter is unavailable (sandbox-core
//!   built without its `seccomp` feature).
//! - **Process.** PID, UTS and IPC namespaces; a new session (no controlling
//!   terminal); the sandbox dies with its supervisor; the environment is
//!   cleared and contains only the caller's variables, plus a default `PATH`
//!   when the caller does not set one.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::Result;
use crate::error::Error;
use crate::namespaces::NamespaceConfig;
use crate::process::{
    PinnedDirectory, ProcessConfig, ProcessEnvironmentPolicy, ProcessManager, SandboxOutput,
    SandboxedChild, hosts_only,
};

/// The `PATH` a session command gets when its environment does not set one:
/// the NixOS system profile, then the classic locations. The same default the
/// bubblewrap provider used.
pub const DEFAULT_SESSION_PATH: &str = "/run/current-system/sw/bin:/usr/bin:/bin";

/// The host paths a session can read by default: exactly the read-only set
/// the bubblewrap provider bound (`/etc` included; bubblewrap swapped in a
/// synthesized `/etc` only to replace the resolver files, which
/// [`SessionNetwork::Isolated`] replaces in place).
pub const DEFAULT_SESSION_READABLE_PATHS: &[&str] = &[
    "/nix",
    "/run/current-system",
    "/run/wrappers",
    "/usr",
    "/lib",
    "/lib64",
    "/bin",
    "/sbin",
    "/etc",
];

/// Mount points the sandbox replaces with its own (`/proc` of its PID
/// namespace, a filtered `/dev`, the private `/tmp`), so they stay visible
/// whatever the readable paths are.
const SANDBOX_OWNED_PATHS: &[&str] = &["/proc", "/dev", "/tmp"];

/// The network a session sandbox sees.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionNetwork {
    /// Share the host's network namespace and name resolution (no network
    /// isolation at all).
    Host,
    /// A private network namespace with only a loopback interface, where
    /// names resolve only through a synthesized `/etc/hosts` that maps
    /// `localhost` and each of `resolvable_hosts` to the loopback address.
    /// An empty list means no name but `localhost` resolves.
    Isolated {
        /// Exact host names (no wildcards) that resolve inside the sandbox.
        resolvable_hosts: Vec<String>,
    },
}

/// What a session sandbox exposes. See the [module docs](self).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSandboxConfig {
    /// Host directories bind-mounted read-write at the same path; typically
    /// exactly one, the session workspace. At least one is required, and
    /// each must exist. Everything else is read-only.
    pub writable_paths: Vec<PathBuf>,
    /// The host paths the sandbox can read (absolute and normalized; a path
    /// absent on the host is skipped, like `bwrap --ro-bind-try`). Every
    /// other entry of each of their ancestor directories is hidden behind
    /// an empty mount, so only these paths, the writable paths and the
    /// sandbox's own `/proc`, `/dev` and `/tmp` remain. `["/"]` exposes the
    /// whole host tree read-only.
    ///
    /// A symlink among the filtered entries stays in place (it reveals only
    /// its target string; the target is visible only if it lies in a
    /// readable path), and so does a readable path that is itself a symlink:
    /// `/run/current-system` resolves into `/nix`, which must then be
    /// readable too. The filtered directories are listed on every launch,
    /// so a host entry created while a sandbox is being set up may stay
    /// visible to that sandbox until its next command.
    pub readable_paths: Vec<PathBuf>,
    /// Host paths hidden from the sandbox (an empty mount covers them),
    /// typically inside a readable path. A writable path below a hidden one
    /// stays reachable. A symlink is rejected: the mount would cover its
    /// target instead.
    pub hidden_paths: Vec<PathBuf>,
    /// Network isolation and name resolution.
    pub network: SessionNetwork,
}

impl SessionSandboxConfig {
    /// A configuration with `workspace` as the only writable path, the
    /// bubblewrap provider's read-only view
    /// ([`DEFAULT_SESSION_READABLE_PATHS`]), and an isolated network in which
    /// only `resolvable_hosts` resolve.
    pub fn isolated(workspace: impl Into<PathBuf>, resolvable_hosts: Vec<String>) -> Self {
        Self {
            writable_paths: vec![workspace.into()],
            readable_paths: default_readable_paths(),
            hidden_paths: Vec::new(),
            network: SessionNetwork::Isolated { resolvable_hosts },
        }
    }
}

/// [`DEFAULT_SESSION_READABLE_PATHS`] as owned paths.
pub fn default_readable_paths() -> Vec<PathBuf> {
    DEFAULT_SESSION_READABLE_PATHS.iter().map(PathBuf::from).collect()
}

/// The host entries to hide so that only `readable` (plus the sandbox-owned
/// mount points) stays visible: every entry of every strict ancestor of a
/// readable path that is neither readable, nor sandbox-owned, nor itself an
/// ancestor of one of those, nor a symlink. `readable` containing `/` hides
/// nothing.
///
/// Writable paths need no special treatment: a writable path inside a hidden
/// entry is carried across the covering mount by the launcher. A launcher
/// whose hidden paths are covered without that carrying (the
/// `sandbox_fs::FilesystemConfig::hidden_paths` of a [`crate::Sandbox`])
/// lists its writable paths among `readable`, which keeps them and their
/// ancestors uncovered.
///
/// # Errors
///
/// A directory on the way to a readable path cannot be listed.
pub fn hidden_outside_readable(readable: &[PathBuf]) -> Result<Vec<PathBuf>> {
    if readable.iter().any(|p| p == Path::new("/")) {
        return Ok(Vec::new());
    }
    let keep: Vec<PathBuf> = readable
        .iter()
        .cloned()
        .chain(SANDBOX_OWNED_PATHS.iter().map(PathBuf::from))
        .collect();
    let filtered_dirs: std::collections::BTreeSet<&Path> =
        keep.iter().flat_map(|p| p.ancestors().skip(1)).collect();

    let mut hidden = Vec::new();
    for dir in filtered_dirs {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            // A readable path below a directory the host lacks: nothing to
            // filter (and nothing to show) there.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(Error::Config(format!(
                    "cannot list {} to hide what is not readable: {e}",
                    dir.display()
                )));
            }
        };
        for entry in entries {
            let entry =
                entry.map_err(|e| Error::Config(format!("cannot list {}: {e}", dir.display())))?;
            let path = dir.join(entry.file_name());
            // Readable, sandbox-owned, or on the way to one of those.
            if keep.iter().any(|k| k.starts_with(&path)) {
                continue;
            }
            let file_type = entry
                .file_type()
                .map_err(|e| Error::Config(format!("cannot inspect {}: {e}", path.display())))?;
            if file_type.is_symlink() {
                continue;
            }
            hidden.push(path);
        }
    }
    Ok(hidden)
}

/// One command to run in a session sandbox.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionCommand {
    /// Program and arguments. The program is looked up on the command's
    /// `PATH` (the sandbox environment's, not the caller's).
    pub argv: Vec<String>,
    /// Absolute directory the command starts in. It does not have to be
    /// writable. `None` starts it in the first writable path (the
    /// workspace); it never inherits the caller's current directory, which
    /// would keep the workload anchored in the host directory even where the
    /// sandbox hides it (relative paths resolve from the inherited directory,
    /// past the covering mount).
    pub working_dir: Option<PathBuf>,
    /// The command's complete environment (the caller's is not inherited).
    pub env: Vec<(String, String)>,
}

impl SessionCommand {
    /// A command with the given argv, no working directory and an empty
    /// environment.
    pub fn new<I, S>(argv: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            argv: argv.into_iter().map(Into::into).collect(),
            ..Self::default()
        }
    }

    /// Set the working directory.
    pub fn current_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.working_dir = Some(dir.into());
        self
    }

    /// Add an environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((key.into(), value.into()));
        self
    }
}

/// A validated session sandbox configuration that runs commands.
///
/// Holds no processes itself and is cheap to share: every
/// [`spawn`](Self::spawn) or [`run`](Self::run) builds a fresh sandbox, which
/// is torn down when its command exits, is killed, or its [`SandboxedChild`]
/// is dropped. It holds a descriptor of each writable directory (see
/// [`pinned_writable_paths`](Self::pinned_writable_paths)), closed when the
/// last clone is dropped.
#[derive(Debug, Clone)]
pub struct SessionSandbox {
    config: SessionSandboxConfig,
    /// One per writable path, in the same order.
    pinned: Vec<PinnedDirectory>,
    /// Host directories holding endpoints (Unix sockets) the workload
    /// connects to; see [`SessionSandbox::with_endpoint_dirs`].
    endpoint_dirs: Vec<PathBuf>,
}

impl SessionSandbox {
    /// Validate `config`. The writable paths are canonicalized (so they must
    /// exist) and pinned (opened, so every launch uses these very
    /// directories), every path must be absolute, readable paths must be real
    /// locations outside the writable paths, hidden paths must not be
    /// symlinks, and host names must be valid exact names.
    pub fn new(mut config: SessionSandboxConfig) -> Result<Self> {
        if config.writable_paths.is_empty() {
            return Err(Error::Config(
                "a session sandbox needs at least one writable path (its workspace)".to_string(),
            ));
        }
        for path in &mut config.writable_paths {
            let canonical = std::fs::canonicalize(&*path).map_err(|e| {
                Error::Config(format!(
                    "writable path {} is not accessible: {e}",
                    path.display()
                ))
            })?;
            if !canonical.is_dir() {
                return Err(Error::Config(format!(
                    "writable path {} is not a directory",
                    canonical.display()
                )));
            }
            if canonical == Path::new("/") {
                return Err(Error::Config(
                    "the filesystem root cannot be a writable session path".to_string(),
                ));
            }
            *path = canonical;
        }
        // Opened by the canonical path, which has no symlink in it: a swap
        // since it was resolved fails here rather than pinning the swap.
        let pinned = config
            .writable_paths
            .iter()
            .map(|path| PinnedDirectory::open(path))
            .collect::<Result<Vec<_>>>()?;
        for path in &config.hidden_paths {
            if !sandbox_fs::policy::is_normalized_absolute(path) {
                return Err(Error::Config(format!(
                    "hidden path {} must be absolute and normalized",
                    path.display()
                )));
            }
            // Mounting over a symlink covers whatever it points to, which is
            // not what hiding the path means.
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(Error::Config(format!(
                    "hidden path {} is a symlink; hide its target instead",
                    path.display()
                )));
            }
        }
        if config.readable_paths.is_empty() {
            return Err(Error::Config(
                "a session sandbox needs readable paths (for example \
                 DEFAULT_SESSION_READABLE_PATHS) to find its programs"
                    .to_string(),
            ));
        }
        for path in &config.readable_paths {
            if !sandbox_fs::policy::is_normalized_absolute(path) {
                return Err(Error::Config(format!(
                    "readable path {} must be absolute and normalized",
                    path.display()
                )));
            }
            // The filtering lists the readable paths' ancestors; through a
            // symlinked ancestor it would hide entries of the link's target.
            if let Some(parent) = path.parent() {
                if std::fs::canonicalize(parent).is_ok_and(|real| real != parent) {
                    return Err(Error::Config(format!(
                        "readable path {} lies below a symlink; name its real location",
                        path.display()
                    )));
                }
            }
            // Filtering inside a workspace would cover its own files.
            if config.writable_paths.iter().any(|w| path.starts_with(w) && path != w) {
                return Err(Error::Config(format!(
                    "readable path {} lies inside a writable path, which is readable as a whole",
                    path.display()
                )));
            }
        }
        if let SessionNetwork::Isolated { resolvable_hosts } = &config.network {
            hosts_only::render_hosts_file(resolvable_hosts)
                .map_err(|e| Error::Config(format!("invalid resolvable host: {e}")))?;
        }
        Ok(Self {
            config,
            pinned,
            endpoint_dirs: Vec::new(),
        })
    }

    /// Make `dirs` — host directories holding Unix sockets the workload
    /// connects to, such as a credential broker's — reachable in the
    /// sandbox. They are carried across the private `/tmp` and the hidden
    /// paths and sealed read-only, like the sandbox's Agent Harbor endpoint
    /// directories: the workload can `connect(2)` to a socket in them but
    /// cannot bind, replace or unlink one. A directory inside a hidden path
    /// is not carried (`sandbox_fs::policy::plan_write_policy`), so it must
    /// not lie below a path the readable-path filtering hides (`/tmp` and
    /// readable paths are fine). Each must be absolute and normalized.
    pub fn with_endpoint_dirs(mut self, dirs: Vec<PathBuf>) -> Result<Self> {
        for dir in &dirs {
            if !sandbox_fs::policy::is_normalized_absolute(dir) {
                return Err(Error::Config(format!(
                    "endpoint directory {} must be absolute and normalized",
                    dir.display()
                )));
            }
        }
        self.endpoint_dirs = dirs;
        Ok(self)
    }

    /// The validated configuration (writable paths canonicalized).
    pub fn config(&self) -> &SessionSandboxConfig {
        &self.config
    }

    /// The writable directories as pinned by [`new`](Self::new), in the
    /// order of the configuration's `writable_paths`. Their metadata is that
    /// of the validated directories, whatever their paths name now.
    pub fn pinned_writable_paths(&self) -> &[PinnedDirectory] {
        &self.pinned
    }

    /// Check that every writable path still reaches, without a symlink, the
    /// directory pinned for it. Launches check this themselves (and fail
    /// closed); a caller that validates the paths further (ownership, say)
    /// calls it afterwards to know that it validated the pinned directories.
    pub fn verify_writable_paths(&self) -> Result<()> {
        self.pinned.iter().try_for_each(PinnedDirectory::verify_path)
    }

    /// The [`ProcessManager`] that runs `command` in this sandbox. Exposed so
    /// callers can inspect or extend it; [`spawn`](Self::spawn) and
    /// [`run`](Self::run) are the usual entry points.
    pub fn process_manager(&self, command: &SessionCommand) -> Result<ProcessManager> {
        if command.argv.is_empty() {
            return Err(Error::Config("empty command".to_string()));
        }
        let working_dir = match &command.working_dir {
            Some(dir) if !dir.is_absolute() => {
                return Err(Error::Config(format!(
                    "working directory {} must be absolute",
                    dir.display()
                )));
            }
            Some(dir) => path_to_string(dir)?,
            // `new` guarantees at least one writable path.
            None => path_to_string(&self.config.writable_paths[0])?,
        };

        let isolated = matches!(self.config.network, SessionNetwork::Isolated { .. });
        let mut env = Vec::with_capacity(command.env.len() + 1);
        if !command.env.iter().any(|(key, _)| key == "PATH") {
            env.push(("PATH".to_string(), DEFAULT_SESSION_PATH.to_string()));
        }
        env.extend(command.env.iter().cloned());

        let process_config = ProcessConfig {
            command: command.argv.clone(),
            working_dir: Some(working_dir),
            env,
            net_isolation: isolated,
            allow_internet: false,
            ..ProcessConfig::default()
        };

        let writable = self
            .config
            .writable_paths
            .iter()
            .map(|p| path_to_string(p))
            .collect::<Result<Vec<_>>>()?;
        let filesystem_config = sandbox_fs::FilesystemConfig {
            readonly_paths: Vec::new(),
            bind_mounts: writable.iter().map(|p| (p.clone(), p.clone())).collect(),
            // The write plan treats the filesystem working directory as
            // writable. Pin it to the workspace so a command started in a
            // read-only directory does not make that directory writable.
            working_dir: writable.first().cloned(),
            overlay_paths: Vec::new(),
            // Listed per launch (see `readable_paths`), then the caller's
            // own hidden paths.
            blacklist_paths: hidden_outside_readable(&self.config.readable_paths)?
                .iter()
                .chain(&self.config.hidden_paths)
                .map(|p| path_to_string(p))
                .collect::<Result<Vec<_>>>()?,
            session_state_dir: None,
            static_mode: true,
            ipc_endpoint_dirs: self
                .endpoint_dirs
                .iter()
                .map(|p| path_to_string(p))
                .collect::<Result<Vec<_>>>()?,
            readonly_bind_mounts: Vec::new(),
            hidden_paths: Vec::new(),
        };

        // Identity map written directly by the parent: no setuid helper.
        let uid = nix::unistd::getuid().as_raw();
        let gid = nix::unistd::getgid().as_raw();
        let namespace_config = NamespaceConfig {
            user_ns: true,
            mount_ns: true,
            pid_ns: true,
            uts_ns: true,
            ipc_ns: true,
            net_ns: isolated,
            time_ns: false,
            uid_map: Some(format!("{uid} {uid} 1")),
            gid_map: Some(format!("{gid} {gid} 1")),
        };

        let mut manager = ProcessManager::with_config(process_config)
            .with_namespace_config(namespace_config)
            .with_filesystem_config(filesystem_config)
            .with_environment_policy(ProcessEnvironmentPolicy::Clear)
            .with_minimal_dev();
        if let SessionNetwork::Isolated { resolvable_hosts } = &self.config.network {
            manager = manager.with_hosts_only_resolution(resolvable_hosts.clone());
        }
        // Unconditional: without the `seccomp` feature the launch then fails
        // closed rather than running the session unfiltered.
        manager = manager.with_risky_syscalls_denied(true);
        // Each writable bind is made from its pinned directory, never by
        // resolving the path again (see `PinnedDirectory`).
        for pinned in &self.pinned {
            manager = manager.with_pinned_bind(pinned);
        }
        Ok(manager)
    }

    /// Start `command` in a fresh sandbox and return without waiting for it.
    /// See [`ProcessManager::spawn_captured`].
    pub async fn spawn(&self, command: &SessionCommand) -> Result<SandboxedChild> {
        self.process_manager(command)?.spawn_captured().await
    }

    /// Run `command` in a fresh sandbox to completion and collect its exit
    /// status and output. With a `timeout`, the sandbox is killed when it
    /// expires and the output reports [`SandboxOutput::timed_out`].
    pub async fn run(
        &self,
        command: &SessionCommand,
        timeout: Option<Duration>,
    ) -> Result<SandboxOutput> {
        let child = self.spawn(command).await?;
        Self::collect(child, timeout).await
    }

    /// [`run`](Self::run) with the command's stdin read from `stdin` (opened
    /// by the caller, outside the sandbox) instead of `/dev/null`. See
    /// [`ProcessManager::spawn_captured_with_stdin`].
    pub async fn run_with_stdin(
        &self,
        command: &SessionCommand,
        stdin: std::fs::File,
        timeout: Option<Duration>,
    ) -> Result<SandboxOutput> {
        let child = self.process_manager(command)?.spawn_captured_with_stdin(stdin).await?;
        Self::collect(child, timeout).await
    }

    async fn collect(child: SandboxedChild, timeout: Option<Duration>) -> Result<SandboxOutput> {
        match timeout {
            Some(limit) => child.wait_with_output_timeout(limit).await,
            None => child.wait_with_output().await,
        }
    }
}

/// The sandbox configuration types carry paths as UTF-8 strings.
fn path_to_string(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_string)
        .ok_or_else(|| Error::Config(format!("path is not valid UTF-8: {}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn workspace() -> tempfile::TempDir {
        tempfile::tempdir().expect("create workspace")
    }

    /// A session needs a workspace, and every writable path must exist and
    /// be a directory other than `/`.
    #[test]
    fn config_requires_existing_writable_directories() {
        let missing = SessionSandboxConfig {
            writable_paths: Vec::new(),
            readable_paths: default_readable_paths(),
            hidden_paths: Vec::new(),
            network: SessionNetwork::Host,
        };
        assert!(matches!(
            SessionSandbox::new(missing),
            Err(Error::Config(_))
        ));

        let ws = workspace();
        let file = ws.path().join("file");
        std::fs::write(&file, "x").unwrap();
        for bad in [ws.path().join("absent"), file, PathBuf::from("/")] {
            let config = SessionSandboxConfig::isolated(bad.clone(), Vec::new());
            assert!(
                matches!(SessionSandbox::new(config), Err(Error::Config(_))),
                "{} must be rejected",
                bad.display()
            );
        }
    }

    /// Writable paths are canonicalized, so a path spelled with `..` or a
    /// symlink names the directory it resolves to.
    #[test]
    fn writable_paths_are_canonicalized() {
        let ws = workspace();
        std::fs::create_dir(ws.path().join("sub")).unwrap();
        let spelled = ws.path().join("sub").join("..");
        let sandbox = SessionSandbox::new(SessionSandboxConfig::isolated(spelled, Vec::new()))
            .expect("valid config");
        assert_eq!(
            sandbox.config().writable_paths,
            vec![std::fs::canonicalize(ws.path()).unwrap()]
        );
    }

    /// Invalid or wildcard host names and relative hidden paths are
    /// configuration errors, reported before anything is launched.
    #[test]
    fn invalid_hosts_and_hidden_paths_are_rejected() {
        let ws = workspace();
        for host in ["", "bad host", "*.example.com", "a\n127.0.0.1 evil"] {
            let config = SessionSandboxConfig::isolated(ws.path(), vec![host.to_string()]);
            assert!(
                matches!(SessionSandbox::new(config), Err(Error::Config(_))),
                "{host:?} must be rejected"
            );
        }
        let mut config = SessionSandboxConfig::isolated(ws.path(), Vec::new());
        config.hidden_paths = vec![PathBuf::from("relative/path")];
        assert!(matches!(SessionSandbox::new(config), Err(Error::Config(_))));

        // A hidden symlink would cover its target.
        let target = ws.path().join("target");
        std::fs::create_dir(&target).unwrap();
        let link = ws.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut config = SessionSandboxConfig::isolated(ws.path(), Vec::new());
        config.hidden_paths = vec![link];
        assert!(matches!(SessionSandbox::new(config), Err(Error::Config(_))));
    }

    /// Readable paths must be absolute, normalized, real (no symlinked
    /// ancestor) and outside the writable paths, and there must be some.
    #[test]
    fn invalid_readable_paths_are_rejected() {
        let ws = workspace();
        let real = std::fs::canonicalize(ws.path()).unwrap();
        std::fs::create_dir(real.join("dir")).unwrap();
        std::fs::create_dir(real.join("dir/inner")).unwrap();
        std::os::unix::fs::symlink(real.join("dir"), real.join("link")).unwrap();
        let other = workspace();
        let with_readable = |readable: Vec<PathBuf>| {
            let mut config = SessionSandboxConfig::isolated(other.path(), Vec::new());
            config.readable_paths = readable;
            SessionSandbox::new(config)
        };
        for bad in [
            vec![],
            vec![PathBuf::from("relative")],
            vec![PathBuf::from("/usr/../etc")],
            vec![real.join("link/inner")],
        ] {
            assert!(
                matches!(with_readable(bad.clone()), Err(Error::Config(_))),
                "{bad:?} must be rejected"
            );
        }
        // The real location of the same directory is fine.
        assert!(with_readable(vec![real.join("dir/inner")]).is_ok());

        // Inside the workspace: rejected; the workspace itself: fine.
        let mut config = SessionSandboxConfig::isolated(&real, Vec::new());
        config.readable_paths = vec![real.join("dir")];
        assert!(matches!(SessionSandbox::new(config), Err(Error::Config(_))));
        let mut config = SessionSandboxConfig::isolated(&real, Vec::new());
        config.readable_paths = vec![real.clone()];
        assert!(SessionSandbox::new(config).is_ok());
    }

    /// Only the readable paths, the sandbox-owned mount points and the
    /// directories leading to them survive; siblings along the way are
    /// hidden, symlinks are left alone, and `/` hides nothing.
    #[test]
    fn hidden_outside_readable_keeps_exactly_the_readable_view() {
        let root = workspace();
        let root = std::fs::canonicalize(root.path()).unwrap();
        for dir in ["a/keep", "a/drop", "a/keep/inside", "b"] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
        }
        std::fs::write(root.join("a/file"), "x").unwrap();
        std::os::unix::fs::symlink("/nowhere", root.join("a/link")).unwrap();

        let hidden = hidden_outside_readable(&[root.join("a/keep")]).unwrap();
        // Inside the test root: siblings of `keep` in `a`, and `b` next to
        // `a`; never `keep`, its contents, `a` itself or the symlink.
        let under_root: Vec<&PathBuf> = hidden.iter().filter(|p| p.starts_with(&root)).collect();
        let mut expected = vec![root.join("a/drop"), root.join("a/file"), root.join("b")];
        expected.sort();
        let mut got: Vec<PathBuf> = under_root.into_iter().cloned().collect();
        got.sort();
        assert_eq!(got, expected);
        // Above the test root, the same rule applies all the way up: the
        // sandbox-owned mount points are kept, other top-level entries go.
        for owned in SANDBOX_OWNED_PATHS {
            assert!(!hidden.contains(&PathBuf::from(owned)), "{owned} must stay");
        }
        if Path::new("/sys").exists() && !root.starts_with("/sys") {
            assert!(hidden.contains(&PathBuf::from("/sys")));
        }

        assert!(hidden_outside_readable(&[PathBuf::from("/")]).unwrap().is_empty());
        // A readable path below a directory the host lacks is skipped.
        assert!(
            hidden_outside_readable(&[root.join("missing/deeper")])
                .unwrap()
                .iter()
                .all(|p| !p.starts_with(root.join("missing")))
        );
    }

    /// The process manager carries the command side of the session
    /// contract: the argv and working directory as given, the caller's
    /// environment with a default PATH unless it sets one, and no internet.
    /// Malformed commands are configuration errors. (The namespace and
    /// filesystem side is asserted end to end in `tests/session_sandbox_e2e.rs`.)
    #[test]
    fn process_manager_encodes_the_session_contract() {
        let ws = workspace();
        let sandbox =
            SessionSandbox::new(SessionSandboxConfig::isolated(ws.path(), Vec::new())).unwrap();
        let command = SessionCommand::new(["sh", "-c", "true"]).current_dir("/").env("A", "1");
        let manager = sandbox.process_manager(&command).expect("manager");
        let config = manager.config();
        assert_eq!(config.command, vec!["sh", "-c", "true"]);
        assert_eq!(config.working_dir.as_deref(), Some("/"));
        // Without one, the command starts in the workspace, never in the
        // caller's directory.
        let manager = sandbox.process_manager(&SessionCommand::new(["true"])).unwrap();
        assert_eq!(
            manager.config().working_dir.as_deref().map(Path::new),
            Some(sandbox.config().writable_paths[0].as_path())
        );
        assert_eq!(
            config.env,
            vec![
                ("PATH".to_string(), DEFAULT_SESSION_PATH.to_string()),
                ("A".to_string(), "1".to_string())
            ]
        );
        assert!(!config.allow_internet);

        // A caller-provided PATH replaces the default instead of adding to it.
        let with_path = SessionCommand::new(["true"]).env("PATH", "/custom");
        let manager = sandbox.process_manager(&with_path).unwrap();
        assert_eq!(
            manager.config().env,
            vec![("PATH".to_string(), "/custom".to_string())]
        );

        assert!(matches!(
            sandbox.process_manager(&SessionCommand::default()),
            Err(Error::Config(_))
        ));
        assert!(matches!(
            sandbox.process_manager(&SessionCommand::new(["true"]).current_dir("relative")),
            Err(Error::Config(_))
        ));
    }

    /// A directory on the way to a readable path that cannot be listed is an
    /// error (here a regular file stands where the directory should be); only
    /// a missing one means there is nothing to hide below it.
    #[test]
    fn an_unlistable_directory_on_the_way_to_a_readable_path_is_an_error() {
        let scratch = workspace();
        let file = scratch.path().join("not-a-directory");
        std::fs::write(&file, "x").unwrap();
        let error = hidden_outside_readable(&[file.join("inner")])
            .expect_err("a file on the way cannot be listed");
        assert!(error.to_string().contains("cannot list"), "{error}");

        let absent = scratch.path().join("absent");
        let hidden = hidden_outside_readable(&[absent.join("inner")])
            .expect("a missing directory is no error");
        assert!(
            hidden.iter().all(|path| !path.starts_with(&absent)),
            "{hidden:?}"
        );
    }

    /// Endpoint directories must be absolute and normalized; such a list is
    /// accepted.
    #[test]
    fn endpoint_directories_must_be_absolute_and_normalized() {
        let ws = workspace();
        let sandbox =
            || SessionSandbox::new(SessionSandboxConfig::isolated(ws.path(), Vec::new())).unwrap();
        for bad in ["relative/broker", "/run/../etc/broker"] {
            assert!(
                matches!(
                    sandbox().with_endpoint_dirs(vec![PathBuf::from(bad)]),
                    Err(Error::Config(_))
                ),
                "{bad} was accepted"
            );
        }
        assert!(
            sandbox()
                .with_endpoint_dirs(vec![PathBuf::from("/run/user/1000/broker")])
                .is_ok()
        );
    }
}
