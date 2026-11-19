// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Creating and destroying a session's guest (Batch K2c-1,
//! `specs/Executor-Enrollment.md` §3.1.1, decisions D1, D2 and D10).
//!
//! A [`GuestProvisioner`] boots one guest per session from the session's
//! **starting point** ([`StartingPoint`], `specs/Session-Starting-Points.md`
//! "Per-Task Environments" and "Image-Backed Starting Point Layers"): a
//! per-session guest is a per-task VM, so it boots from a QCOW2 overlay on the
//! Layer 4 branch starting-point image (or the Layer 3 project image, or the
//! Layer 2 AH base image, when no newer layer exists). State that is
//! uncommitted, or newer than the image, arrives as a cross-environment delta
//! (VCS-tracked files only, computed and applied through `ah-repo` and
//! `ah-workspace-delta`) applied inside the guest. Nothing is mounted from the
//! host.
//!
//! Two provisioners exist:
//!
//! - the QEMU/KVM provisioner (`super::qemu`, Linux only, Batch K2c-2): a
//!   QCOW2 overlay on the starting point's image, the guest's host key
//!   pre-generated and injected through cloud-init, `pasta` networking per
//!   D7, no shared filesystem, no serial console, and suspend to disk;
//! - the test double [`FakeGuestProvisioner`], which materializes the
//!   starting point (a directory standing in for the image, then the delta)
//!   into the guest's own directory.
//!
//! Building the images is K2d.
//!
//! # The per-guest key (D2)
//!
//! Every guest gets an SSH key minted for it alone ([`GuestKeys::mint`]) and a
//! host key generated before it boots, whose public half the host pins. Both
//! live in the guest's VM directory on the host (controller data, mode 0700),
//! and tearing the guest down removes that directory: the key dies with the
//! guest and opens no other.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_executor_control_proto::PullRpcError;
use ah_executor_control_proto::guest::is_safe_session_component;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use super::transport::{
    GuestTransport, LocalGuestLayout, LocalProcessGuestTransport, SshGuestTransport,
};

/// Which reusable image layer a starting point boots from
/// (`specs/Session-Starting-Points.md`, "Image-Backed Starting Point Layers").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartingPointLayer {
    /// Layer 2: the AH base image.
    AhBase,
    /// Layer 3: the project dependency image.
    ProjectDependencies,
    /// Layer 4: the branch starting-point image (the normal case).
    BranchStartingPoint,
}

/// The image a guest boots from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartingPointImage {
    pub layer: StartingPointLayer,
    /// The image's reference: a QCOW2 path or an image id for a real
    /// provisioner; a directory standing in for the image for the fake.
    pub reference: String,
}

/// What a session's guest starts from (D10).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartingPoint {
    pub image: StartingPointImage,
    /// The session's workspace, as a path inside the guest.
    pub workspace_path: PathBuf,
    /// The cross-environment delta applied on top of the image, inside the
    /// guest: VCS-tracked files only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta: Option<ah_workspace_delta::WorkspaceDelta>,
}

/// One guest to create.
#[derive(Debug, Clone)]
pub struct GuestSpec {
    pub session_id: String,
    pub starting_point: StartingPoint,
    /// The session's hard deadline (Unix seconds); the guest never outlives it.
    pub deadline_unix: i64,
}

/// How the host reaches one guest over SSH.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshEndpoint {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub identity_file: PathBuf,
    pub known_hosts_file: PathBuf,
    pub host_key_alias: String,
    pub control_path: Option<PathBuf>,
    /// The guest's `ah`, when not the image's default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// The runner's root and state directory in the guest, when not its
    /// defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner_dirs: Option<(String, String)>,
}

impl SshEndpoint {
    /// The pinned target this endpoint names.
    pub fn target(&self) -> ah_remote_exec::PinnedSshTarget {
        ah_remote_exec::PinnedSshTarget {
            host: self.host.clone(),
            port: self.port,
            user: self.user.clone(),
            identity_file: self.identity_file.clone(),
            known_hosts_file: self.known_hosts_file.clone(),
            host_key_alias: self.host_key_alias.clone(),
            control_path: self.control_path.clone(),
            connect_timeout: std::time::Duration::from_secs(15),
        }
    }
}

/// How the host reaches one guest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GuestEndpoint {
    /// Over SSH, with a pinned host key and the guest's own key.
    Ssh(SshEndpoint),
    /// A local fake guest (a test double; never configured).
    LocalProcess { ah_binary: PathBuf, layout: PathBuf },
}

/// A guest that exists: enough to reach it, find it again after a restart,
/// and destroy it. Persisted in the guest's VM directory (controller data).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GuestHandle {
    pub session_id: String,
    /// The guest's VM directory on the host: its disk overlay, its keys, its
    /// bounded console log. Never mounted into the guest.
    pub guest_dir: PathBuf,
    pub deadline_unix: i64,
    pub endpoint: GuestEndpoint,
    /// Whether the guest is suspended to disk (Batch K2c-2): stopped, its
    /// memory and disk kept in its VM directory, resumed on demand. A
    /// suspended guest does not count toward the host's `max-guests`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub suspended: bool,
}

impl GuestHandle {
    /// A transport to this guest.
    pub fn transport(&self) -> Arc<dyn GuestTransport> {
        match &self.endpoint {
            GuestEndpoint::Ssh(endpoint) => {
                let mut transport = SshGuestTransport::new(endpoint.target());
                if let Some(program) = endpoint.program.as_ref() {
                    transport = transport.with_program(program.clone());
                }
                if let Some((root, state)) = endpoint.runner_dirs.as_ref() {
                    transport = transport.with_runner_dirs(root.clone(), state.clone());
                }
                Arc::new(transport)
            }
            GuestEndpoint::LocalProcess { ah_binary, layout } => Arc::new(
                LocalProcessGuestTransport::new(ah_binary.clone(), LocalGuestLayout::new(layout)),
            ),
        }
    }
}

/// Creates and destroys session guests.
#[async_trait]
pub trait GuestProvisioner: Send + Sync {
    /// Whether this provisioner can create guests on this host now (its
    /// hypervisor, images and tools); `Err` says why not. A guest-mode host
    /// whose probe fails refuses every session and reports `bare`.
    async fn probe(&self) -> Result<(), String>;

    /// Create and boot one session's guest.
    async fn provision(&self, spec: &GuestSpec) -> Result<GuestHandle, PullRpcError>;

    /// Destroy a guest: stop it and remove its VM directory (its disk, its
    /// keys). Idempotent: an already-gone guest is no error.
    async fn teardown(&self, handle: &GuestHandle) -> Result<(), String>;

    /// The guests this provisioner finds on the host (after a restart).
    async fn list(&self) -> Vec<GuestHandle>;

    /// Suspend a running guest to disk (Batch K2c-2, a finished session's
    /// idle guest): stop it, keep its state in its VM directory, and answer
    /// its handle marked `suspended` (persisted). The default cannot.
    async fn suspend(&self, handle: &GuestHandle) -> Result<GuestHandle, String> {
        Err(format!(
            "this host's guest provisioner cannot suspend the guest of session '{}'",
            handle.session_id
        ))
    }

    /// Resume a suspended guest and answer its new handle (persisted), once it
    /// answers again. The default cannot.
    async fn resume(&self, handle: &GuestHandle) -> Result<GuestHandle, PullRpcError> {
        Err(PullRpcError::internal(format!(
            "this host's guest provisioner cannot resume the guest of session '{}'",
            handle.session_id
        )))
    }
}

/// The name a session's guest is known by (its VM directory, its host-key
/// alias), so it can be found again after a restart.
pub fn guest_name(session_id: &str) -> String {
    format!("ah-guest-{session_id}")
}

/// The file a guest's handle is persisted in, inside its VM directory.
pub const HANDLE_FILE: &str = "handle.json";

/// A guest's SSH keys (D2), in its VM directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuestKeys {
    /// The host's private key for this guest alone.
    pub identity_file: PathBuf,
    /// Its public half, which the guest authorizes.
    pub authorized_key: String,
    /// The known-hosts file pinning the guest's host key.
    pub known_hosts_file: PathBuf,
    /// The guest's host private key, generated before it boots and injected
    /// into it (cloud-init, K2c-2); `None` when the guest brings its own and
    /// the host pins it after boot.
    pub guest_host_key: Option<PathBuf>,
}

impl GuestKeys {
    /// Mint the host's key for the guest `alias` in `keys_dir`.
    ///
    /// # Errors
    ///
    /// `ssh-keygen` failed.
    pub async fn mint(keys_dir: &Path, alias: &str) -> Result<Self, String> {
        create_private_dir(keys_dir)?;
        let identity_file = keys_dir.join("id_ed25519");
        let authorized_key = ah_remote_exec::pinned::mint_ed25519_keypair(&identity_file, alias)
            .await
            .map_err(|error| format!("minting the guest's key: {error}"))?;
        Ok(Self {
            identity_file,
            authorized_key,
            known_hosts_file: keys_dir.join("known_hosts"),
            guest_host_key: None,
        })
    }

    /// Generate the guest's host key before it boots and pin its public half.
    ///
    /// # Errors
    ///
    /// `ssh-keygen` failed or the pin could not be written.
    pub async fn pregenerate_host_key(
        &mut self,
        keys_dir: &Path,
        alias: &str,
    ) -> Result<(), String> {
        let host_key = keys_dir.join("guest_host_ed25519_key");
        let public = ah_remote_exec::pinned::mint_ed25519_keypair(&host_key, alias)
            .await
            .map_err(|error| format!("generating the guest's host key: {error}"))?;
        self.pin_host_key(alias, &public)?;
        self.guest_host_key = Some(host_key);
        Ok(())
    }

    /// Pin `host_public_key` (an OpenSSH public key line) under `alias`.
    ///
    /// # Errors
    ///
    /// The pin could not be written.
    pub fn pin_host_key(&self, alias: &str, host_public_key: &str) -> Result<(), String> {
        ah_remote_exec::pinned::write_pinned_known_hosts(
            &self.known_hosts_file,
            alias,
            host_public_key,
        )
        .map_err(|error| error.to_string())
    }
}

/// Create `dir` readable by its owner only.
pub fn create_private_dir(dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|error| format!("creating {}: {error}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| format!("restricting {}: {error}", dir.display()))?;
    }
    Ok(())
}

/// Persist `handle` in its VM directory.
pub fn persist_handle(handle: &GuestHandle) -> Result<(), String> {
    let encoded = serde_json::to_vec_pretty(handle).map_err(|error| error.to_string())?;
    std::fs::write(handle.guest_dir.join(HANDLE_FILE), encoded)
        .map_err(|error| format!("persisting the guest handle: {error}"))
}

/// Read every persisted handle below `guests_dir`.
pub fn persisted_handles(guests_dir: &Path) -> Vec<GuestHandle> {
    let Ok(entries) = std::fs::read_dir(guests_dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read(entry.path().join(HANDLE_FILE)).ok())
        .filter_map(|raw| serde_json::from_slice::<GuestHandle>(&raw).ok())
        .collect()
}

/// Boots the SSH server of a fake guest: a test seam that stands in for the
/// hypervisor (a per-test loopback `sshd` authorized for the guest's minted
/// key).
pub trait FakeGuestBoot: Send + Sync {
    /// Boot the guest of `session_id`, authorizing exactly `authorized_key`;
    /// answer how to reach it and its host public key.
    fn boot(&self, session_id: &str, authorized_key: &str) -> Result<FakeBootedSsh, String>;
    /// Stop the guest of `session_id`.
    fn halt(&self, session_id: &str);
}

/// Where a fake guest's SSH server listens.
#[derive(Debug, Clone)]
pub struct FakeBootedSsh {
    pub host: String,
    pub port: u16,
    pub user: String,
    pub host_public_key: String,
    /// The guest's `ah` and runner directories, when not the defaults.
    pub program: Option<String>,
    pub runner_dirs: Option<(String, String)>,
}

/// The test double for a guest VM (see the module documentation). Each guest
/// is a directory `<guests_dir>/ah-guest-<session>/`: its keys, its handle,
/// and `fs/`, the "guest's own disk", into which the starting point is
/// materialized. With a [`FakeGuestBoot`] the guest is reached over SSH with
/// its minted key; without one, through a local runner process confined to
/// `fs/` ([`LocalProcessGuestTransport`]).
pub struct FakeGuestProvisioner {
    guests_dir: PathBuf,
    ah_binary: PathBuf,
    boot: Option<Arc<dyn FakeGuestBoot>>,
    available: Result<(), String>,
}

impl FakeGuestProvisioner {
    /// Fake guests below `guests_dir`, reached as local processes running
    /// `ah_binary`'s runner.
    pub fn local(guests_dir: impl Into<PathBuf>, ah_binary: impl Into<PathBuf>) -> Self {
        Self {
            guests_dir: guests_dir.into(),
            ah_binary: ah_binary.into(),
            boot: None,
            available: Ok(()),
        }
    }

    /// Fake guests booted by `boot` and reached over SSH.
    pub fn with_ssh_boot(mut self, boot: Arc<dyn FakeGuestBoot>) -> Self {
        self.boot = Some(boot);
        self
    }

    /// A provisioner whose probe fails with `reason` (no runtime).
    pub fn unavailable(mut self, reason: impl Into<String>) -> Self {
        self.available = Err(reason.into());
        self
    }

    /// The VM directory of `session_id`'s guest.
    pub fn guest_dir(&self, session_id: &str) -> PathBuf {
        self.guests_dir.join(guest_name(session_id))
    }

    /// The guest filesystem layout of `session_id`'s guest.
    pub fn layout(&self, session_id: &str) -> LocalGuestLayout {
        LocalGuestLayout::new(self.guest_dir(session_id).join("fs"))
    }

    fn materialize(
        &self,
        layout: &LocalGuestLayout,
        point: &StartingPoint,
    ) -> Result<(), PullRpcError> {
        if !point.workspace_path.starts_with(&layout.base) {
            return Err(PullRpcError::bad_request(format!(
                "the fake guest's workspace '{}' is not on its own disk '{}'",
                point.workspace_path.display(),
                layout.base.display()
            )));
        }
        let image = Path::new(&point.image.reference);
        if image.is_dir() {
            copy_tree(image, &point.workspace_path).map_err(|error| {
                PullRpcError::internal(format!("materializing the starting point: {error}"))
            })?;
        } else {
            std::fs::create_dir_all(&point.workspace_path).map_err(|error| {
                PullRpcError::internal(format!("creating the guest's workspace: {error}"))
            })?;
        }
        if let Some(delta) = point.delta.as_ref() {
            let repo = ah_repo::VcsRepo::new(&point.workspace_path).map_err(|error| {
                PullRpcError::internal(format!("the starting point is not a repository: {error}"))
            })?;
            let applied = ah_workspace_delta::apply_delta(&repo, delta)
                .map_err(|error| PullRpcError::internal(format!("applying the delta: {error}")))?;
            if !applied.success {
                return Err(PullRpcError::internal("the delta did not apply cleanly"));
            }
        }
        Ok(())
    }
}

/// Copy the tree at `from` into `to`, never following a symbolic link.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let target = to.join(entry.file_name());
        if kind.is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[async_trait]
impl GuestProvisioner for FakeGuestProvisioner {
    async fn probe(&self) -> Result<(), String> {
        self.available.clone()
    }

    async fn provision(&self, spec: &GuestSpec) -> Result<GuestHandle, PullRpcError> {
        self.available
            .clone()
            .map_err(ah_executor_control_proto::guest::guest_runtime_unavailable)?;
        if !is_safe_session_component(&spec.session_id) {
            return Err(PullRpcError::bad_request(format!(
                "session id '{}' cannot name a guest",
                spec.session_id
            )));
        }
        let name = guest_name(&spec.session_id);
        let guest_dir = self.guest_dir(&spec.session_id);
        create_private_dir(&guest_dir).map_err(PullRpcError::internal)?;
        let layout = self.layout(&spec.session_id);
        layout
            .create()
            .map_err(|error| PullRpcError::internal(format!("creating the guest: {error}")))?;
        self.materialize(&layout, &spec.starting_point)?;
        let endpoint = match self.boot.as_ref() {
            None => GuestEndpoint::LocalProcess {
                ah_binary: self.ah_binary.clone(),
                layout: layout.base.clone(),
            },
            Some(boot) => {
                let keys_dir = guest_dir.join("keys");
                let keys =
                    GuestKeys::mint(&keys_dir, &name).await.map_err(PullRpcError::internal)?;
                let booted = boot
                    .boot(&spec.session_id, &keys.authorized_key)
                    .map_err(PullRpcError::internal)?;
                keys.pin_host_key(&name, &booted.host_public_key)
                    .map_err(PullRpcError::internal)?;
                GuestEndpoint::Ssh(SshEndpoint {
                    host: booted.host,
                    port: booted.port,
                    user: booted.user,
                    identity_file: keys.identity_file,
                    known_hosts_file: keys.known_hosts_file,
                    host_key_alias: name,
                    control_path: Some(guest_dir.join("cm.sock")),
                    program: booted.program,
                    runner_dirs: booted.runner_dirs,
                })
            }
        };
        let handle = GuestHandle {
            session_id: spec.session_id.clone(),
            guest_dir,
            deadline_unix: spec.deadline_unix,
            endpoint,
            suspended: false,
        };
        persist_handle(&handle).map_err(PullRpcError::internal)?;
        Ok(handle)
    }

    async fn teardown(&self, handle: &GuestHandle) -> Result<(), String> {
        if let GuestEndpoint::Ssh(endpoint) = &handle.endpoint {
            endpoint.target().stop_control_master().await;
        }
        if let Some(boot) = self.boot.as_ref() {
            boot.halt(&handle.session_id);
        }
        // A runner the host could not stop is stopped with its guest.
        let layout = LocalGuestLayout::new(handle.guest_dir.join("fs"));
        stop_runner_by_pid_file(&layout.root().join(crate::server::guest_runner::PID_FILE));
        match std::fs::remove_dir_all(&handle.guest_dir) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("removing {}: {error}", handle.guest_dir.display())),
        }
    }

    async fn list(&self) -> Vec<GuestHandle> {
        persisted_handles(&self.guests_dir)
    }

    /// A fake guest "suspends" by stopping: its SSH server and its runner are
    /// stopped, its disk (`fs/`) is kept. Its runner's memory is lost, as a
    /// cold boot would lose it; the router re-primes a resumed guest whose
    /// runner does not serve.
    async fn suspend(&self, handle: &GuestHandle) -> Result<GuestHandle, String> {
        if let GuestEndpoint::Ssh(endpoint) = &handle.endpoint {
            endpoint.target().stop_control_master().await;
        }
        if let Some(boot) = self.boot.as_ref() {
            boot.halt(&handle.session_id);
        }
        let layout = LocalGuestLayout::new(handle.guest_dir.join("fs"));
        stop_runner_by_pid_file(&layout.root().join(crate::server::guest_runner::PID_FILE));
        let _ = std::fs::remove_file(layout.root().join(crate::server::guest_runner::SOCKET_FILE));
        let suspended = GuestHandle {
            suspended: true,
            ..handle.clone()
        };
        persist_handle(&suspended)?;
        Ok(suspended)
    }

    async fn resume(&self, handle: &GuestHandle) -> Result<GuestHandle, PullRpcError> {
        let mut resumed = GuestHandle {
            suspended: false,
            ..handle.clone()
        };
        if let (Some(boot), GuestEndpoint::Ssh(endpoint)) =
            (self.boot.as_ref(), &mut resumed.endpoint)
        {
            let keys = GuestKeys {
                identity_file: endpoint.identity_file.clone(),
                authorized_key: std::fs::read_to_string(
                    endpoint.identity_file.with_extension("pub"),
                )
                .map_err(|error| {
                    PullRpcError::internal(format!("reading the guest's key: {error}"))
                })?,
                known_hosts_file: endpoint.known_hosts_file.clone(),
                guest_host_key: None,
            };
            let booted = boot
                .boot(&handle.session_id, keys.authorized_key.trim())
                .map_err(PullRpcError::internal)?;
            keys.pin_host_key(&endpoint.host_key_alias, &booted.host_public_key)
                .map_err(PullRpcError::internal)?;
            endpoint.host = booted.host;
            endpoint.port = booted.port;
        }
        persist_handle(&resumed).map_err(PullRpcError::internal)?;
        Ok(resumed)
    }
}

/// Stop the process a runner's pid file names (a fake guest's runner, which
/// runs on the host).
fn stop_runner_by_pid_file(pid_file: &Path) {
    #[cfg(unix)]
    if let Some(pid) = std::fs::read_to_string(pid_file)
        .ok()
        .and_then(|raw| raw.trim().parse::<i32>().ok())
        .filter(|pid| *pid > 1)
    {
        let _ = std::process::Command::new("kill")
            .args(["-KILL", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(not(unix))]
    let _ = pid_file;
}
