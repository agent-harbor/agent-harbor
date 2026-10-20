// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox provisioner trait and its implementations.
//!
//! - [`SandboxProvisioner`] is the contract the session manager
//!   depends on: provision a sandbox for a profile and a materialized
//!   workspace, re-admit (adopt) a handle a session row persisted, tear
//!   it down again.
//! - `LinuxSandboxProvisioner` (Linux only) is the production
//!   implementation, a thin adapter over sandbox-core's native session
//!   sandboxes for the Wave F profiles.
//! - [`StubSandboxProvisioner`] records calls without launching
//!   anything, for the state-machine tests.
//!
//! Why a separate trait rather than reaching into the sandbox
//! primitives directly:
//!
//! - The existing primitives (containers, VMs, restricted-local
//!   processes) span multiple crates and are not directly callable
//!   from a fresh crate without significant plumbing.
//! - Tests want to exercise the state machine without spinning up
//!   real sandboxes.
//! - The host-side production provisioner can implement the trait
//!   with whatever placement / capability-matching logic it needs.

use ah_delegated_agent_workspace::MaterializedWorkspace;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use thiserror::Error;

/// Errors from a [`SandboxProvisioner`].
#[derive(Debug, Error)]
#[error("sandbox provisioner: {message}")]
pub struct SandboxError {
    /// Human-readable detail.
    pub message: String,
}

impl SandboxError {
    /// Build a new error with the supplied message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

/// Opaque handle for a provisioned sandbox.  Round-tripped through
/// the persistence layer as serialized JSON bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxHandle {
    /// Provisioner-assigned identifier.
    pub id: String,
    /// Absolute path inside the sandbox where the workspace is
    /// mounted (typically the same as the materialized workspace
    /// root).
    pub workspace_path: PathBuf,
    /// Provisioner-specific kind tag.  The host's sandbox subsystem
    /// owns the format; downstream code treats it as opaque.
    pub kind: String,
}

/// Provision and tear down sandboxes for delegated-agent sessions.
#[async_trait]
pub trait SandboxProvisioner: Send + Sync {
    /// Provision a sandbox with the named profile and mount the
    /// supplied materialized workspace inside it.  Returns the
    /// opaque handle the session row will persist.
    async fn provision(
        &self,
        sandbox_profile_id: &str,
        workspace: &MaterializedWorkspace,
    ) -> Result<SandboxHandle, SandboxError>;

    /// Re-admit a handle that a session row persisted, before the
    /// session manager hands that row's handle out again.  The handle
    /// may have been issued by this provisioner instance (it is still
    /// live: adoption only verifies it) or by an earlier process whose
    /// in-memory state is gone (adoption re-derives the sandbox from
    /// the handle, so the session keeps working after a restart).
    ///
    /// The persisted row lives in the server's database and is
    /// therefore input, not authority: an implementation must never
    /// grant more than [`provision`](Self::provision) would have for
    /// the same request, and fails closed on anything it cannot verify.
    ///
    /// * `sandbox_profile_id` - the profile the owning agent is
    ///   configured with now; a handle issued for another profile is
    ///   refused (a profile change takes effect, and a tampered handle
    ///   cannot switch to a wider profile).
    /// * `workspace_root` - the directory the caller materializes each
    ///   session workspace in, as a direct child (the
    ///   [`Materializer`](ah_delegated_agent_workspace::Materializer)
    ///   layout); a handle naming a workspace anywhere else is refused.
    ///
    /// Adopting a handle that is already live, with the same fields,
    /// is `Ok(())`.  On `Ok(())` the handle can be used until it is
    /// torn down.
    ///
    /// Whether a session may still run is decided by its session row,
    /// not here: a provisioner need not remember the handles it tore
    /// down (that memory would grow with every session and would not
    /// survive a restart anyway), so the caller adopts only the handles
    /// of non-terminal rows and must not hand out an adopted handle
    /// whose row turned terminal meanwhile.
    async fn adopt(
        &self,
        handle: &SandboxHandle,
        sandbox_profile_id: &str,
        workspace_root: &Path,
    ) -> Result<(), SandboxError>;

    /// Tear down a previously-provisioned sandbox.  Implementations
    /// should be idempotent: re-tearing-down an already-torn-down
    /// handle returns `Ok(())`.
    async fn teardown(&self, handle: &SandboxHandle) -> Result<(), SandboxError>;
}

/// Refuse a session workspace that anyone but this process's effective
/// user (or root) could replace.
///
/// `sandbox` pins the workspace when it is validated, and every launch
/// mounts that very directory or fails closed (sandbox-core's
/// `PinnedDirectory`), so a path swapped after validation can no longer
/// redirect the sandbox's only writable bind.  What a principal able to
/// rename the workspace or one of its ancestors can still do is make
/// every later command of the session fail, so this check keeps such
/// principals to those that already hold the server's authority, in the
/// manner of OpenSSH's `StrictModes`: the pinned workspace must be owned
/// by the effective user, and every ancestor by that user or root and not
/// writable by group or others unless it is sticky (in a sticky directory
/// such as `/tmp` only an entry's owner can rename it; see
/// <https://man7.org/linux/man-pages/man2/rename.2.html>, `EPERM`).  ACLs
/// are not inspected.  The ancestors are inspected by path, so the
/// workspace path is verified to still reach the pinned directory
/// afterwards.
#[cfg(target_os = "linux")]
fn ensure_workspace_is_not_replaceable(
    sandbox: &sandbox_core::SessionSandbox,
) -> Result<(), SandboxError> {
    use std::os::unix::fs::MetadataExt as _;
    const GROUP_OR_OTHER_WRITE: u32 = 0o022;
    const STICKY: u32 = 0o1000;
    let canonical = &sandbox.config().writable_paths[0];
    let euid = nix::unistd::geteuid().as_raw();
    let metadata = |path: &Path| {
        std::fs::symlink_metadata(path).map_err(|e| {
            SandboxError::new(format!(
                "session workspace {}: cannot inspect {}: {e}",
                canonical.display(),
                path.display()
            ))
        })
    };
    // The validated directory itself, not whatever the path names now.
    let workspace = sandbox.pinned_writable_paths()[0].metadata().map_err(|e| {
        SandboxError::new(format!(
            "session workspace {}: cannot inspect it: {e}",
            canonical.display()
        ))
    })?;
    if workspace.uid() != euid {
        return Err(SandboxError::new(format!(
            "session workspace {} is owned by uid {}, not by this process's uid {euid}",
            canonical.display(),
            workspace.uid()
        )));
    }
    for ancestor in canonical.ancestors().skip(1) {
        let meta = metadata(ancestor)?;
        if meta.uid() != euid && meta.uid() != 0 {
            return Err(SandboxError::new(format!(
                "session workspace {}: its ancestor {} is owned by uid {}, so that user could \
                 replace the workspace",
                canonical.display(),
                ancestor.display(),
                meta.uid()
            )));
        }
        if meta.mode() & GROUP_OR_OTHER_WRITE != 0 && meta.mode() & STICKY == 0 {
            return Err(SandboxError::new(format!(
                "session workspace {}: its ancestor {} is writable by group or others (mode \
                 {:o}) without the sticky bit, so they could replace the workspace",
                canonical.display(),
                ancestor.display(),
                meta.mode() & 0o7777
            )));
        }
    }
    sandbox.verify_writable_paths().map_err(|e| {
        SandboxError::new(format!(
            "session workspace {} changed while it was being validated: {e}",
            canonical.display()
        ))
    })
}

/// The canonical form of a persisted session workspace, verified to be
/// an existing directory that is a direct child of the canonical
/// `workspace_root` (where the materializer creates every session
/// workspace).  Used by `adopt`, which then pins it and checks that only
/// this process's user can replace it (see
/// [`ensure_workspace_is_not_replaceable`]); symlinks and `..` are
/// resolved before the containment check, so neither can lead out of the
/// root.
#[cfg(target_os = "linux")]
fn persisted_workspace_under_root(
    workspace: &Path,
    workspace_root: &Path,
) -> Result<PathBuf, SandboxError> {
    let canonical = std::fs::canonicalize(workspace).map_err(|e| {
        SandboxError::new(format!(
            "persisted sandbox workspace {} cannot be resolved: {e}",
            workspace.display()
        ))
    })?;
    if !canonical.is_dir() {
        return Err(SandboxError::new(format!(
            "persisted sandbox workspace {} is not a directory",
            workspace.display()
        )));
    }
    let root = std::fs::canonicalize(workspace_root).map_err(|e| {
        SandboxError::new(format!(
            "session workspace root {} cannot be resolved: {e}",
            workspace_root.display()
        ))
    })?;
    // A root of `/` would make every top-level directory a "session
    // workspace".
    if root == Path::new("/") {
        return Err(SandboxError::new(
            "the session workspace root cannot be the filesystem root",
        ));
    }
    if canonical.parent() != Some(root.as_path()) {
        return Err(SandboxError::new(format!(
            "persisted sandbox workspace {} is not a session workspace directly under {}",
            workspace.display(),
            root.display()
        )));
    }
    Ok(canonical)
}

/// One recorded `provision` call.
#[derive(Debug, Clone)]
pub struct ProvisionCall {
    /// The `sandbox_profile_id` requested.
    pub sandbox_profile_id: String,
    /// Workspace root the sandbox was asked to expose.
    pub workspace_root: PathBuf,
}

/// One recorded `adopt` call.
#[derive(Debug, Clone)]
pub struct AdoptCall {
    /// Handle id that was adopted.
    pub handle_id: String,
    /// The `sandbox_profile_id` the caller expected.
    pub sandbox_profile_id: String,
    /// The workspace root the caller materializes workspaces in.
    pub workspace_root: PathBuf,
}

/// One recorded `teardown` call.
#[derive(Debug, Clone)]
pub struct TeardownCall {
    /// Handle id that was torn down.
    pub handle_id: String,
}

/// Test-only [`SandboxProvisioner`] that records calls without
/// actually spinning up sandboxes.  Production code uses a
/// real provisioner; this one is enough for the F.4 state-machine
/// tests + the integration test.
///
/// # NOT FOR PRODUCTION USE
///
/// The stub returns a fake handle id and never enforces tier /
/// network-egress / filesystem-visibility constraints.  See the
/// Phase F spec §"Sandbox profile" for what the production
/// provisioner must check before returning a handle.
#[derive(Default)]
pub struct StubSandboxProvisioner {
    provisions: Mutex<Vec<ProvisionCall>>,
    adoptions: Mutex<Vec<AdoptCall>>,
    teardowns: Mutex<Vec<TeardownCall>>,
}

impl StubSandboxProvisioner {
    /// Construct a fresh stub provisioner.
    pub fn new() -> Self {
        Self::default()
    }

    /// Recorded `provision` calls, in order.
    pub fn provisions(&self) -> Vec<ProvisionCall> {
        self.provisions.lock().unwrap().clone()
    }

    /// Recorded `adopt` calls, in order.
    pub fn adoptions(&self) -> Vec<AdoptCall> {
        self.adoptions.lock().unwrap().clone()
    }

    /// Recorded `teardown` calls, in order.
    pub fn teardowns(&self) -> Vec<TeardownCall> {
        self.teardowns.lock().unwrap().clone()
    }
}

#[async_trait]
impl SandboxProvisioner for StubSandboxProvisioner {
    async fn provision(
        &self,
        sandbox_profile_id: &str,
        workspace: &MaterializedWorkspace,
    ) -> Result<SandboxHandle, SandboxError> {
        self.provisions.lock().unwrap().push(ProvisionCall {
            sandbox_profile_id: sandbox_profile_id.to_string(),
            workspace_root: workspace.root.clone(),
        });
        Ok(SandboxHandle {
            id: uuid::Uuid::now_v7().to_string(),
            workspace_path: workspace.root.clone(),
            kind: "stub".to_string(),
        })
    }

    /// Records the call and accepts any handle of its own `stub` kind
    /// (the stub enforces nothing, see the type documentation); a
    /// handle of another provisioner is refused, as a real provisioner
    /// would.
    async fn adopt(
        &self,
        handle: &SandboxHandle,
        sandbox_profile_id: &str,
        workspace_root: &Path,
    ) -> Result<(), SandboxError> {
        self.adoptions.lock().unwrap().push(AdoptCall {
            handle_id: handle.id.clone(),
            sandbox_profile_id: sandbox_profile_id.to_string(),
            workspace_root: workspace_root.to_path_buf(),
        });
        if handle.kind != "stub" {
            return Err(SandboxError::new(format!(
                "sandbox handle {} has kind {:?}, not one the stub provisioner issues",
                handle.id, handle.kind
            )));
        }
        Ok(())
    }

    async fn teardown(&self, handle: &SandboxHandle) -> Result<(), SandboxError> {
        self.teardowns.lock().unwrap().push(TeardownCall {
            handle_id: handle.id.clone(),
        });
        Ok(())
    }
}

/// Encode a [`SandboxHandle`] as JSON bytes for the
/// `sandbox_handle` BLOB column.
pub(crate) fn encode_handle(handle: &SandboxHandle) -> Result<Vec<u8>, SandboxError> {
    serde_json::to_vec(handle)
        .map_err(|e| SandboxError::new(format!("encode SandboxHandle as JSON: {e}")))
}

// ---------------------------------------------------------------------
// Wave F sandbox profiles (shared by the Linux provisioners).
// ---------------------------------------------------------------------

/// Wave F profile id: no network egress, the workspace is the only
/// writable path, everything else in the read-only view is read-only.
/// The default for a delegated agent without a curated egress
/// allowlist.
pub const DEFAULT_TIGHT_PROFILE: &str = "default-tight";

/// Wave F profile id: like [`DEFAULT_TIGHT_PROFILE`], but
/// `mastodon.social` resolves inside the sandbox.  Used by the
/// Mastodon-channel agents the Phase F integration suite ships.
pub const MASTODON_EGRESS_PROFILE: &str = "mastodon-egress";

/// The Wave F profiles as `(profile id, host names that resolve inside
/// the sandbox)`.  Both profiles isolate the network (a private network
/// namespace with only loopback); the names form the hosts-only
/// allowlist, each mapped to the loopback address through a synthesized
/// `/etc/hosts` (`getaddrinfo()` succeeds for exactly these names).
/// This is the structural allowlist Wave F verified with bubblewrap
/// (see `milestones/Delegated-Agent-Layer.milestones.org` F.13 point
/// 38), not packet-level egress filtering.
///
/// Every name must be a strict RFC 1123 host name
/// (<https://www.rfc-editor.org/rfc/rfc1123#page-13>); the native
/// provisioner re-validates them with sandbox-core's validator before
/// building a configuration.
///
/// Once the production sandbox-profile catalog (Phase F.1 §"Sandbox
/// profile") lands, a profile resolver replaces this table; the
/// [`SandboxProvisioner`] surface does not change.
#[cfg(target_os = "linux")]
const WAVE_F_PROFILES: &[(&str, &[&str])] = &[
    (DEFAULT_TIGHT_PROFILE, &[]),
    (MASTODON_EGRESS_PROFILE, &["mastodon.social"]),
];

/// The resolvable host names of a Wave F profile, or an actionable
/// error for an unknown profile id.
#[cfg(target_os = "linux")]
fn wave_f_profile_hosts(profile_id: &str) -> Result<&'static [&'static str], SandboxError> {
    WAVE_F_PROFILES
        .iter()
        .find(|(id, _)| *id == profile_id)
        .map(|(_, hosts)| *hosts)
        .ok_or_else(|| {
            SandboxError::new(format!(
                "unknown sandbox profile id: {profile_id:?} (Wave F supports \
                 {DEFAULT_TIGHT_PROFILE:?} + {MASTODON_EGRESS_PROFILE:?})"
            ))
        })
}

// ---------------------------------------------------------------------
// Production native provisioner (Linux only).
// ---------------------------------------------------------------------

/// The `kind` prefix of handles issued by [`LinuxSandboxProvisioner`];
/// the profile id follows the colon.
#[cfg(target_os = "linux")]
pub const LINUX_NATIVE_HANDLE_KIND_PREFIX: &str = "linux-native:";

/// Production [`SandboxProvisioner`] for Linux hosts, backed by
/// sandbox-core's native session sandboxes
/// ([`sandbox_core::SessionSandbox`]): unprivileged user, mount, PID,
/// UTS, IPC and network namespaces, a read-only host view with the
/// workspace as the only writable bind, a minimal `/dev`, no
/// capabilities, `NO_NEW_PRIVS` and the deny-risky seccomp filter.  No
/// setuid helper and no external binary (`bwrap`) is involved.
///
/// It is a thin adapter: a `sandbox_profile_id` maps to a
/// [`sandbox_core::SessionSandboxConfig`] ([`Self::config_for_profile`]),
/// [`provision`](SandboxProvisioner::provision) validates it into a
/// [`sandbox_core::SessionSandbox`] bound to the handle, and
/// [`Self::run`] runs one command in a fresh sandbox built from it (as
/// bubblewrap did, sandboxes are per command; the per-session state is
/// the workspace, owned by the
/// [`Materializer`](ah_delegated_agent_workspace::Materializer)).
///
/// Every profile keeps the read view at bubblewrap's set
/// ([`sandbox_core::DEFAULT_SESSION_READABLE_PATHS`] through
/// [`sandbox_core::SessionSandboxConfig::isolated`]); a delegated agent
/// never gets the whole host tree, whose `/run` would hand it the
/// host's container and virtualization daemon sockets.
///
/// # Handles after a restart
///
/// Handles live in memory, but a session row persists its handle and
/// outlives the process.  [`adopt`](SandboxProvisioner::adopt)
/// re-derives the configuration of such a handle from what it carries
/// (`kind` = `linux-native:<profile>` and the canonical
/// `workspace_path`), as strictly as [`provision`](SandboxProvisioner::provision)
/// derives it from a profile id and a workspace: the profile must be a
/// Wave F profile and the one the caller expects, the workspace an
/// existing canonical directory directly under the caller's workspace
/// root and not live under another handle, the id a UUID.  The adopted
/// handle then runs exactly the sandbox a fresh provision of that
/// profile and workspace would; a handle that fails any check is
/// refused and stays unusable.  Until a handle is adopted,
/// [`Self::run`] refuses it.
///
/// # Workspace trust
///
/// The workspace is pinned when [`provision`](SandboxProvisioner::provision)
/// or `adopt` validates it (sandbox-core's `PinnedDirectory`): every
/// launch mounts, re-opens writable and enters exactly that directory,
/// and fails closed when its path no longer reaches it (renamed away, or
/// swapped for a symlink or another directory), so the writable bind
/// cannot be redirected after validation.  Both also refuse a workspace
/// that a user other than the server's (or root) could replace, which
/// would let that user break the session's later commands (see
/// `ensure_workspace_is_not_replaceable`).
///
/// # Teardown
///
/// [`teardown`](SandboxProvisioner::teardown) retires the handle so no
/// further command starts in it, kills the sandbox of every command
/// still running in it (each such [`Self::run`] returns an error), and
/// returns only once every one of those runs has sent its sandbox
/// `SIGKILL` (a run still starting its sandbox finishes the launch
/// first, so no sandbox escapes the kill).  That holds for every
/// teardown call of the handle, including one racing the first: it
/// waits for the same kills.  The kill reaches the sandbox's
/// PID-namespace init and its process group; the kernel then takes
/// every process of the namespace down and sandbox-core's supervisor
/// thread reaps the sandbox asynchronously, so the processes are gone
/// moments after teardown returns rather than strictly before.  The
/// sandbox's mounts live only in its own mount namespace and nothing is
/// created on the host.  Teardown is idempotent, and a handle this
/// provisioner does not hold (never provisioned or adopted here) tears
/// down as `Ok(())`.  A handle whose id is live but whose other fields
/// differ is refused, so a forged handle cannot tear down another
/// session's sandbox.
///
/// Once its teardown completes, a handle is forgotten, so the
/// provisioner's memory is bounded by the live sessions rather than
/// growing with every session it ever served.  Whether a torn-down
/// session may be adopted again is the session row's decision (see
/// [`SandboxProvisioner::adopt`]); while a teardown is still running,
/// adoption of the handle is refused.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct LinuxSandboxProvisioner {
    /// The handles provisioned or adopted here whose teardown has not
    /// completed.
    handles: Mutex<std::collections::HashMap<String, HandleSlot>>,
}

/// What a [`LinuxSandboxProvisioner`] knows about one handle id.
#[cfg(target_os = "linux")]
enum HandleSlot {
    /// Provisioned or adopted, and not torn down: commands may run.
    Live(std::sync::Arc<NativeSession>),
    /// A teardown has started; commands may still be being killed.
    /// Every teardown of the handle waits on the session's `in_flight`
    /// lock, which is the shared completion signal of those kills; the
    /// first to be granted it removes the slot.
    Retiring(std::sync::Arc<NativeSession>),
}

/// One provisioned handle.
#[cfg(target_os = "linux")]
struct NativeSession {
    /// The handle's `kind` (`linux-native:<profile>`).
    kind: String,
    /// The validated configuration every command of the handle runs in.
    sandbox: sandbox_core::SessionSandbox,
    /// Set once by `teardown`; running commands watch it.
    torn_down: tokio::sync::watch::Sender<bool>,
    /// Held shared by every running command and exclusively by each
    /// `teardown`, which therefore returns only after every command
    /// has released (killed) its sandbox.
    in_flight: tokio::sync::RwLock<()>,
}

#[cfg(target_os = "linux")]
impl NativeSession {
    fn new(kind: String, sandbox: sandbox_core::SessionSandbox) -> Self {
        let (torn_down, _) = tokio::sync::watch::channel(false);
        Self {
            kind,
            sandbox,
            torn_down,
            in_flight: tokio::sync::RwLock::new(()),
        }
    }

    /// The canonical workspace, the only writable path.
    fn workspace(&self) -> &std::path::Path {
        &self.sandbox.config().writable_paths[0]
    }

    /// Refuse `handle` unless its fields are the ones this session was
    /// issued with: a handle whose fields were altered must not run in,
    /// tear down or be adopted as another session's sandbox.
    fn check_matches(&self, handle: &SandboxHandle) -> Result<(), SandboxError> {
        if handle.kind != self.kind {
            return Err(SandboxError::new(format!(
                "sandbox handle {} has kind {:?}, but it was issued as {:?}",
                handle.id, handle.kind, self.kind
            )));
        }
        if handle.workspace_path != self.workspace() {
            return Err(SandboxError::new(format!(
                "sandbox handle {} names workspace {}, but it was provisioned for {}",
                handle.id,
                handle.workspace_path.display(),
                self.workspace().display()
            )));
        }
        Ok(())
    }
}

/// Wrap a sandbox-core error with what the provisioner was doing.
#[cfg(target_os = "linux")]
fn sandbox_core_error(
    context: impl std::fmt::Display,
    err: sandbox_core::error::Error,
) -> SandboxError {
    SandboxError::new(format!("{context}: {err}"))
}

#[cfg(target_os = "linux")]
impl LinuxSandboxProvisioner {
    /// Construct a provisioner with no live handles.
    pub fn new() -> Self {
        Self::default()
    }

    /// Resolve a `sandbox_profile_id` into the sandbox-core
    /// configuration for a workspace: the workspace as the only
    /// writable path, bubblewrap's read-only view, and an isolated
    /// network in which only the profile's host names resolve.  Public
    /// so callers and tests can inspect exactly what a profile grants.
    pub fn config_for_profile(
        profile_id: &str,
        workspace_root: &std::path::Path,
    ) -> Result<sandbox_core::SessionSandboxConfig, SandboxError> {
        let hosts = wave_f_profile_hosts(profile_id)?;
        for host in hosts {
            sandbox_core::process::hosts_only::validate_hostname(host).map_err(|e| {
                SandboxError::new(format!(
                    "sandbox profile {profile_id:?} lists an invalid host name {host:?}: {e}"
                ))
            })?;
        }
        Ok(sandbox_core::SessionSandboxConfig::isolated(
            workspace_root,
            hosts.iter().map(|host| (*host).to_string()).collect(),
        ))
    }

    /// Re-derive the sandbox of a persisted `handle` (see "Handles
    /// after a restart" on the type), refusing anything a fresh
    /// [`provision`](SandboxProvisioner::provision) of
    /// `sandbox_profile_id` for a workspace under `workspace_root`
    /// would not have issued.
    fn sandbox_for_persisted_handle(
        handle: &SandboxHandle,
        sandbox_profile_id: &str,
        workspace_root: &std::path::Path,
    ) -> Result<sandbox_core::SessionSandbox, SandboxError> {
        let refuse = |why: String| {
            SandboxError::new(format!(
                "refusing to adopt sandbox handle {:?}: {why}",
                handle.id
            ))
        };
        // Issued ids are hyphenated lower-case UUIDs.
        if uuid::Uuid::parse_str(&handle.id)
            .map_or(true, |id| id.hyphenated().to_string() != handle.id)
        {
            return Err(refuse(
                "its id is not a UUID this provisioner issues".into(),
            ));
        }
        let profile =
            handle.kind.strip_prefix(LINUX_NATIVE_HANDLE_KIND_PREFIX).ok_or_else(|| {
                refuse(format!(
                    "its kind {:?} is not {LINUX_NATIVE_HANDLE_KIND_PREFIX:?}<profile>",
                    handle.kind
                ))
            })?;
        if profile != sandbox_profile_id {
            return Err(refuse(format!(
                "it was issued for sandbox profile {profile:?}, but the session's agent is \
                 configured with {sandbox_profile_id:?}"
            )));
        }
        // An unknown profile is refused here with the actionable error.
        let config = Self::config_for_profile(profile, &handle.workspace_path)
            .map_err(|e| refuse(e.message))?;
        let workspace = persisted_workspace_under_root(&handle.workspace_path, workspace_root)
            .map_err(|e| refuse(e.message))?;
        // Handles carry the canonical path; anything else was not issued
        // by `provision`.
        if workspace != handle.workspace_path {
            return Err(refuse(format!(
                "its workspace {} is not canonical (it resolves to {})",
                handle.workspace_path.display(),
                workspace.display()
            )));
        }
        let sandbox = sandbox_core::SessionSandbox::new(config).map_err(|e| {
            sandbox_core_error(
                format_args!(
                    "refusing to adopt sandbox handle {:?}: sandbox profile {profile:?} for \
                     workspace {}",
                    handle.id,
                    handle.workspace_path.display()
                ),
                e,
            )
        })?;
        // `SessionSandbox::new` canonicalizes the workspace again; a
        // directory swapped for a symlink since the check above shows
        // up here.
        if sandbox.config().writable_paths[0] != handle.workspace_path {
            return Err(refuse(format!(
                "its workspace {} changed while it was being adopted",
                handle.workspace_path.display()
            )));
        }
        ensure_workspace_is_not_replaceable(&sandbox).map_err(|e| refuse(e.message))?;
        Ok(sandbox)
    }

    /// The validated configuration a live handle runs its commands in
    /// (workspace canonicalized).
    pub fn config(
        &self,
        handle: &SandboxHandle,
    ) -> Result<sandbox_core::SessionSandboxConfig, SandboxError> {
        Ok(self.live_session(handle)?.sandbox.config().clone())
    }

    /// Whether `handle` is live (provisioned or adopted here and not
    /// torn down).
    pub fn is_live(&self, handle: &SandboxHandle) -> bool {
        matches!(
            self.lock_handles().get(&handle.id),
            Some(HandleSlot::Live(_))
        )
    }

    /// Run `command` in a fresh sandbox of `handle` to completion and
    /// collect its exit status and output.  A non-zero exit, a signal
    /// death or an expired `timeout` (the sandbox is killed, and
    /// [`SandboxOutput::timed_out`](sandbox_core::SandboxOutput::timed_out)
    /// is set) are reported in the output; a sandbox that fails to
    /// start, a handle that is not live, and a teardown while the
    /// command runs (the sandbox is killed) are errors.
    pub async fn run(
        &self,
        handle: &SandboxHandle,
        command: &sandbox_core::SessionCommand,
        timeout: Option<std::time::Duration>,
    ) -> Result<sandbox_core::SandboxOutput, SandboxError> {
        let session = self.live_session(handle)?;
        // Declared before the child so it is released after the
        // sandbox has been dropped (killed).
        let _in_flight = session.in_flight.read().await;
        let mut torn_down = session.torn_down.subscribe();
        // A teardown that completed while this run waited for the lock.
        if *torn_down.borrow_and_update() {
            return Err(Self::torn_down_error(handle, command));
        }
        let child = session.sandbox.spawn(command).await.map_err(|e| {
            sandbox_core_error(
                format_args!("start {:?} in sandbox {}", command.argv, handle.id),
                e,
            )
        })?;
        let wait = async move {
            match timeout {
                Some(limit) => child.wait_with_output_timeout(limit).await,
                None => child.wait_with_output().await,
            }
        };
        tokio::select! {
            output = wait => output.map_err(|e| {
                sandbox_core_error(
                    format_args!("wait for {:?} in sandbox {}", command.argv, handle.id),
                    e,
                )
            }),
            // Dropping `wait` drops the `SandboxedChild`, which kills
            // the whole sandbox (sandbox-core's kill-on-drop; its
            // supervisor thread still reaps it).  `wait_for` checks the
            // current value first, so a teardown that started before
            // the subscription is not missed.  It errs only if the
            // sender is gone, which `session` rules out.
            _ = torn_down.wait_for(|torn_down| *torn_down) => {
                Err(Self::torn_down_error(handle, command))
            }
        }
    }

    fn torn_down_error(
        handle: &SandboxHandle,
        command: &sandbox_core::SessionCommand,
    ) -> SandboxError {
        SandboxError::new(format!(
            "sandbox {} was torn down; {:?} was not run to completion",
            handle.id, command.argv
        ))
    }

    /// The live session of `handle`, checked against the handle's
    /// other fields.
    fn live_session(
        &self,
        handle: &SandboxHandle,
    ) -> Result<std::sync::Arc<NativeSession>, SandboxError> {
        let session = match self.lock_handles().get(&handle.id) {
            Some(HandleSlot::Live(session)) => std::sync::Arc::clone(session),
            Some(HandleSlot::Retiring(_)) => {
                return Err(SandboxError::new(format!(
                    "sandbox handle {} is not live: it is being torn down",
                    handle.id
                )));
            }
            None => {
                return Err(SandboxError::new(format!(
                    "sandbox handle {} is not live in this provisioner (never provisioned \
                     or adopted here, torn down, or persisted by an earlier process and not \
                     adopted)",
                    handle.id
                )));
            }
        };
        session.check_matches(handle)?;
        Ok(session)
    }

    fn lock_handles(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, HandleSlot>> {
        // A poisoned lock only means another thread panicked while
        // holding it; the map itself is always consistent (single
        // insert/replace operations).
        self.handles.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(target_os = "linux")]
#[async_trait]
impl SandboxProvisioner for LinuxSandboxProvisioner {
    async fn provision(
        &self,
        sandbox_profile_id: &str,
        workspace: &MaterializedWorkspace,
    ) -> Result<SandboxHandle, SandboxError> {
        let config = Self::config_for_profile(sandbox_profile_id, &workspace.root)?;
        // Validates the whole configuration (the workspace must be an
        // existing directory) before a handle exists, so a bad profile
        // or workspace fails here rather than on the first command.
        let sandbox = sandbox_core::SessionSandbox::new(config).map_err(|e| {
            sandbox_core_error(
                format_args!(
                    "sandbox profile {sandbox_profile_id:?} for workspace {}",
                    workspace.root.display()
                ),
                e,
            )
        })?;
        ensure_workspace_is_not_replaceable(&sandbox)?;
        let handle = SandboxHandle {
            id: uuid::Uuid::now_v7().to_string(),
            // The workspace is bind-mounted at its canonical path, which
            // is where commands inside the sandbox find it.
            workspace_path: sandbox.config().writable_paths[0].clone(),
            kind: format!("{LINUX_NATIVE_HANDLE_KIND_PREFIX}{sandbox_profile_id}"),
        };
        self.lock_handles().insert(
            handle.id.clone(),
            HandleSlot::Live(std::sync::Arc::new(NativeSession::new(
                handle.kind.clone(),
                sandbox,
            ))),
        );
        tracing::debug!(handle = %handle.id, profile = sandbox_profile_id, "native sandbox provisioned");
        Ok(handle)
    }

    async fn adopt(
        &self,
        handle: &SandboxHandle,
        sandbox_profile_id: &str,
        workspace_root: &Path,
    ) -> Result<(), SandboxError> {
        // Validate in full even for a live handle, so adoption of a live
        // handle refuses exactly what adoption after a restart refuses.
        let sandbox =
            Self::sandbox_for_persisted_handle(handle, sandbox_profile_id, workspace_root)?;
        let mut handles = self.lock_handles();
        match handles.get(&handle.id) {
            Some(HandleSlot::Live(session)) => session.check_matches(handle),
            Some(HandleSlot::Retiring(_)) => Err(SandboxError::new(format!(
                "refusing to adopt sandbox handle {:?}: it is being torn down",
                handle.id
            ))),
            None => {
                // Two handles must never share a workspace (each session
                // owns its own); only a tampered row could ask for it.
                let workspace = &sandbox.config().writable_paths[0];
                if let Some((other, _)) = handles.iter().find(|(_, slot)| {
                    let (HandleSlot::Live(session) | HandleSlot::Retiring(session)) = slot;
                    session.workspace() == workspace
                }) {
                    return Err(SandboxError::new(format!(
                        "refusing to adopt sandbox handle {:?}: its workspace {} is in use by \
                         sandbox handle {other:?}",
                        handle.id,
                        workspace.display()
                    )));
                }
                handles.insert(
                    handle.id.clone(),
                    HandleSlot::Live(std::sync::Arc::new(NativeSession::new(
                        handle.kind.clone(),
                        sandbox,
                    ))),
                );
                tracing::debug!(handle = %handle.id, kind = %handle.kind, "native sandbox handle adopted");
                Ok(())
            }
        }
    }

    async fn teardown(&self, handle: &SandboxHandle) -> Result<(), SandboxError> {
        let session = {
            let mut handles = self.lock_handles();
            match handles.get(&handle.id) {
                None => return Ok(()),
                // Another teardown is killing the runs; wait for the
                // same kills below.
                Some(HandleSlot::Retiring(session)) => std::sync::Arc::clone(session),
                Some(HandleSlot::Live(session)) => {
                    session.check_matches(handle)?;
                    let session = std::sync::Arc::clone(session);
                    // Retiring first stops new commands from finding it.
                    handles.insert(
                        handle.id.clone(),
                        HandleSlot::Retiring(std::sync::Arc::clone(&session)),
                    );
                    session.torn_down.send_replace(true);
                    session
                }
            }
        };
        // Running commands observe the flag, drop (kill) their sandbox
        // and release their shared hold; a command between lookup and
        // spawn finds the flag set once it holds the lock.  The write
        // lock is granted once every hold is released, to each teardown
        // of the handle in turn.
        let _drained = session.in_flight.write().await;
        // Whichever teardown gets here first forgets the handle (the one
        // that started the kills may have been cancelled meanwhile).
        // Only this session's slot is removed: once it is gone, the id
        // may have been adopted again, as a new session.
        let mut handles = self.lock_handles();
        if matches!(
            handles.get(&handle.id),
            Some(HandleSlot::Retiring(retiring)) if std::sync::Arc::ptr_eq(retiring, &session)
        ) {
            handles.remove(&handle.id);
        }
        drop(handles);
        tracing::debug!(handle = %handle.id, "native sandbox torn down");
        Ok(())
    }
}

/// Decode a [`SandboxHandle`] from JSON bytes (the inverse of
/// [`encode_handle`]).
pub(crate) fn decode_handle(bytes: &[u8]) -> Result<SandboxHandle, SandboxError> {
    serde_json::from_slice(bytes)
        .map_err(|e| SandboxError::new(format!("decode SandboxHandle from JSON: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_delegated_agent_workspace::MaterializedWorkspace;

    fn fake_workspace() -> MaterializedWorkspace {
        MaterializedWorkspace {
            root: PathBuf::from("/tmp/ws-stub"),
            ..MaterializedWorkspace::default()
        }
    }

    #[tokio::test]
    async fn stub_provisioner_records_provision_calls() {
        let p = StubSandboxProvisioner::new();
        let ws = fake_workspace();
        let h = p.provision("vm-default", &ws).await.unwrap();
        assert_eq!(h.workspace_path, ws.root);
        assert_eq!(h.kind, "stub");

        let calls = p.provisions();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].sandbox_profile_id, "vm-default");
        assert_eq!(calls[0].workspace_root, ws.root);
    }

    #[tokio::test]
    async fn stub_provisioner_records_teardown_calls() {
        let p = StubSandboxProvisioner::new();
        let ws = fake_workspace();
        let h = p.provision("vm-default", &ws).await.unwrap();
        p.teardown(&h).await.unwrap();

        let td = p.teardowns();
        assert_eq!(td.len(), 1);
        assert_eq!(td[0].handle_id, h.id);
    }

    #[test]
    fn handle_round_trips_through_json() {
        let h = SandboxHandle {
            id: "h-1".into(),
            workspace_path: PathBuf::from("/ws/h-1"),
            kind: "stub".into(),
        };
        let bytes = encode_handle(&h).unwrap();
        let back = decode_handle(&bytes).unwrap();
        assert_eq!(back, h);
    }
}

/// Tests of the native [`LinuxSandboxProvisioner`] (Bwrap-Retirement
/// M2).  Nothing is mocked: every session test provisions real
/// sandbox-core sandboxes (unprivileged namespaces, real mounts, the
/// seccomp filter), runs real commands in them and inspects the real
/// host afterwards.
///
/// The host must allow unprivileged user namespaces.  As in
/// `tests/sandbox_boundary_integration.rs`, that is a hard requirement
/// rather than a skip: these tests verify the production provisioner,
/// and a host that cannot run it fails them with sandbox-core's
/// diagnostic in the test log.
///
/// Each test writes its full output to a unique log under
/// `target/test-logs/ah-delegated-agent-session/` and names it on
/// failure.
#[cfg(all(test, target_os = "linux"))]
mod linux_native_tests {
    use super::*;
    use sandbox_core::{
        SandboxOutput, SessionCommand, SessionNetwork, SessionSandboxConfig, default_readable_paths,
    };
    use std::future::Future as _;
    use std::io::Write as _;
    use std::path::Path;
    use std::sync::Arc;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    /// A per-test log file; assertion failures name it instead of
    /// dumping sandbox output.
    struct TestLog {
        file: std::fs::File,
        path: PathBuf,
    }

    impl TestLog {
        fn new(test_name: &str) -> Self {
            let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/ah-delegated-agent-session");
            std::fs::create_dir_all(&directory).expect("create test log directory");
            let path = directory.join(format!("{test_name}-{}.log", unique_token()));
            let file = std::fs::File::options()
                .write(true)
                .create_new(true)
                .open(&path)
                .expect("create unique test log");
            Self { file, path }
        }

        fn note(&mut self, text: impl AsRef<str>) {
            writeln!(self.file, "{}", text.as_ref()).expect("write test log");
            self.file.flush().expect("flush test log");
        }

        fn record(&mut self, label: &str, output: &SandboxOutput) {
            self.note(format!(
                "== {label}\nstatus={:?} timed_out={}\n-- stdout\n{}\n-- stderr\n{}",
                output.status,
                output.timed_out,
                output.stdout_lossy(),
                output.stderr_lossy()
            ));
        }

        fn hint(&self) -> String {
            let size = std::fs::metadata(&self.path).map_or(0, |m| m.len());
            format!("full output in {} ({size} bytes)", self.path.display())
        }
    }

    /// Assert, pointing at the test log on failure.
    macro_rules! check {
        ($log:expr, $cond:expr, $($fmt:tt)+) => {
            if !$cond {
                panic!("{}; {}", format!($($fmt)+), $log.hint());
            }
        };
    }

    fn unique_token() -> String {
        format!(
            "{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos())
        )
    }

    fn workspace_of(tmp: &tempfile::TempDir) -> MaterializedWorkspace {
        MaterializedWorkspace {
            root: tmp.path().to_path_buf(),
            ..MaterializedWorkspace::default()
        }
    }

    /// A shell script run with the caller's `PATH`, so the same tools
    /// (`sh`, `getent`, `sleep`) resolve inside the read-only host view
    /// (on NixOS they live under the visible `/nix/store`).
    fn sh(script: &str) -> SessionCommand {
        SessionCommand::new(["sh", "-c", script])
            .env("PATH", std::env::var("PATH").expect("PATH is set"))
    }

    /// Host processes whose command line contains `token`.
    fn host_processes_with(token: &str) -> Vec<String> {
        let Ok(entries) = std::fs::read_dir("/proc") else {
            return Vec::new();
        };
        entries
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().bytes().all(|b| b.is_ascii_digit()))
            .filter_map(|e| {
                let cmdline = std::fs::read(e.path().join("cmdline")).ok()?;
                let cmdline = String::from_utf8_lossy(&cmdline).replace('\0', " ");
                cmdline
                    .contains(token)
                    .then(|| format!("{}: {cmdline}", e.file_name().to_string_lossy()))
            })
            .collect()
    }

    /// Host processes whose command line contains `token` and that are
    /// neither dead (zombie) nor about to die: no `SIGKILL` is pending
    /// for them.  Right after a teardown that killed their sandbox this
    /// is empty, while the processes themselves may still be listed
    /// until the kernel has finished them.  The fields are described in
    /// proc_pid_status(5):
    /// <https://man7.org/linux/man-pages/man5/proc_pid_status.5.html>.
    fn host_processes_not_killed(token: &str) -> Vec<String> {
        const SIGKILL_BIT: u64 = 1 << (9 - 1);
        host_processes_with(token)
            .into_iter()
            .filter(|line| {
                let pid = line.split(':').next().unwrap_or_default();
                // Gone since it was listed: dead.
                let Ok(status) = std::fs::read_to_string(format!("/proc/{pid}/status")) else {
                    return false;
                };
                let field = |name: &str| {
                    status
                        .lines()
                        .find_map(|l| l.strip_prefix(name))
                        .map(str::trim)
                        .unwrap_or_default()
                        .to_string()
                };
                let state = field("State:");
                let pending = ["SigPnd:", "ShdPnd:"].iter().any(|name| {
                    u64::from_str_radix(&field(name), 16).is_ok_and(|m| m & SIGKILL_BIT != 0)
                });
                !(state.starts_with('Z') || state.starts_with('X') || pending)
            })
            .collect()
    }

    /// Poll `condition` until it holds or `limit` passes.
    async fn eventually(limit: Duration, mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            if condition() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// The test process's own mount table.  Sandbox mounts live in the
    /// sandbox's mount namespace; none may appear here.  (nextest runs
    /// every test in its own process, so no other test mounts here.)
    fn own_mount_table() -> String {
        std::fs::read_to_string("/proc/self/mountinfo").expect("read own mountinfo")
    }

    /// Names of the entries of `dir`, sorted.
    fn entries_of(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("list workspace")
            .map(|e| e.expect("workspace entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// A host file outside bubblewrap's read view (`/var` is hidden)
    /// that a sandbox exposing the whole host tree would show.  Not under
    /// `/tmp`, which every sandbox replaces with a private tmpfs whatever
    /// its read view.
    fn host_marker_outside_read_view() -> tempfile::NamedTempFile {
        tempfile::Builder::new()
            .prefix("ah-das-host-marker-")
            .tempfile_in("/var/tmp")
            .expect("create a host marker under /var/tmp")
    }

    /// The probe every session test runs: workspace write, write into
    /// `/nix`, visibility of a host file outside the read view, network
    /// interfaces, and resolution of the two names the Wave F profiles
    /// care about.  One marker line per fact.
    fn boundary_probe(token: &str, host_marker: &Path) -> String {
        let host_marker = host_marker.display();
        format!(
            r#"
            echo ok > probe.txt && echo WS_WROTE
            if [ -e '{host_marker}' ]; then echo HOST_VISIBLE; else echo HOST_HIDDEN; fi
            if [ -e /etc/passwd ]; then echo ETC_VISIBLE; fi
            if (echo evil > /nix/escape-marker-{token}) 2>/dev/null; then echo NIX_WROTE; else echo NIX_DENIED; fi
            # /proc/net/dev lists the interfaces of the reader's network
            # namespace; its two header lines carry no colon.
            while IFS=: read -r name rest; do
                [ -n "$rest" ] && echo "IFACE $(echo $name)"
            done < /proc/net/dev
            for host in mastodon.social example.com; do
                if line=$(getent hosts "$host"); then echo "RESOLVED $host $line"; else echo "UNRESOLVED $host"; fi
            done
            "#
        )
    }

    /// Profile → configuration mapping: both Wave F profiles are the
    /// workspace as the only writable path, bubblewrap's read view
    /// (never the whole host tree), and an isolated network;
    /// `default-tight` resolves no name, `mastodon-egress` only
    /// `mastodon.social`.  Unknown profiles are actionable errors.
    #[test]
    fn native_profiles_map_to_isolated_configs_with_the_bwrap_read_view() {
        let ws = PathBuf::from("/srv/ws-profile-mapping");
        for (profile, hosts) in [
            (DEFAULT_TIGHT_PROFILE, Vec::<String>::new()),
            (MASTODON_EGRESS_PROFILE, vec!["mastodon.social".to_string()]),
        ] {
            let config = LinuxSandboxProvisioner::config_for_profile(profile, &ws)
                .unwrap_or_else(|e| panic!("{profile}: {e}"));
            assert_eq!(
                config,
                SessionSandboxConfig {
                    writable_paths: vec![ws.clone()],
                    readable_paths: default_readable_paths(),
                    hidden_paths: Vec::new(),
                    network: SessionNetwork::Isolated {
                        resolvable_hosts: hosts,
                    },
                },
                "{profile}"
            );
            assert!(
                !config.readable_paths.contains(&PathBuf::from("/")),
                "{profile} must not expose the whole host tree"
            );
        }

        let err = LinuxSandboxProvisioner::config_for_profile("does-not-exist", &ws).unwrap_err();
        assert!(
            err.message.contains("unknown sandbox profile")
                && err.message.contains("does-not-exist"),
            "{err}"
        );
    }

    /// Every profile host name is a strict RFC 1123 name, as
    /// sandbox-core's hosts-only validator (the one
    /// `config_for_profile` applies) defines it; the validator is
    /// strict, not a pass-through.
    #[test]
    fn native_profile_host_names_are_strict_rfc1123() {
        use sandbox_core::process::hosts_only::validate_hostname;
        for (profile, hosts) in WAVE_F_PROFILES {
            for host in *hosts {
                validate_hostname(host).unwrap_or_else(|e| panic!("{profile}: {host:?}: {e}"));
            }
        }
        for bad in [
            "*.mastodon.social",
            "mastodon_social",
            "-mastodon.social",
            "a..b",
            "a b",
        ] {
            assert!(validate_hostname(bad).is_err(), "{bad:?} must be rejected");
        }
    }

    /// Whether this host lets the sandbox RUN a command, not merely be
    /// provisioned. `provision` only records a handle; the private mount tree
    /// is built on first `run`, and that is where a host without the needed
    /// privilege fails:
    ///
    /// ```text
    /// Failed to establish the sandbox's private mount tree:
    /// Failed to mount /proc: EPERM: Operation not permitted
    /// ```
    ///
    /// The dedicated `Sandbox isolation` job asks for
    /// `[self-hosted, linux, x64, ephemeral]` -- a fresh guest, for cgroup
    /// delegation -- while the unit shard runs on a persistent runner that
    /// need not have any of it. So probe with the real provisioner and let
    /// the caller record a tracked skip, the way `agent_launch_developer_
    /// caches`, `wa5_confined_fetch_e2e`, `wa2_materializer_e2e` and
    /// `workspace_feed_commits` already skip when `ah sandbox` cannot start.
    async fn sandbox_run_available() -> Result<(), String> {
        let tmp = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(error) => return Err(format!("no temporary workspace: {error}")),
        };
        let ws = match std::fs::canonicalize(tmp.path()) {
            // `provision` takes a materialized workspace, as `workspace_of`
            // builds one for the tests below.
            Ok(root) => MaterializedWorkspace {
                root,
                ..MaterializedWorkspace::default()
            },
            Err(error) => return Err(format!("workspace is not canonical: {error}")),
        };
        let provisioner = LinuxSandboxProvisioner::new();
        let handle = match provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await {
            Ok(handle) => handle,
            Err(error) => return Err(format!("provision: {error}")),
        };
        let probe = provisioner.run(&handle, &sh("true"), Some(Duration::from_secs(30))).await;
        let _ = provisioner.teardown(&handle).await;
        match probe {
            Ok(output) if output.success() => Ok(()),
            Ok(output) => Err(output
                .stderr_lossy()
                .lines()
                .last()
                .unwrap_or("the sandbox could not run a command")
                .to_string()),
            Err(error) => Err(format!("run: {error}")),
        }
    }

    /// `default-tight` end to end: the workspace is writable and shared
    /// with the host, `/nix` is not, the only interface is loopback, and
    /// no name resolves.  Teardown retires the handle (idempotently) and
    /// leaves no process, mount or stray file behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_default_tight_session_runs_isolated_and_tears_down_cleanly() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log =
            TestLog::new("native_default_tight_session_runs_isolated_and_tears_down_cleanly");
        let mounts_before = own_mount_table();
        let tmp = tempfile::TempDir::new().expect("workspace");
        let ws = workspace_of(&tmp);
        let token = unique_token();
        let host_marker = host_marker_outside_read_view();
        let provisioner = LinuxSandboxProvisioner::new();

        let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");
        log.note(format!("handle: {handle:?}"));
        assert_eq!(handle.kind, "linux-native:default-tight");
        assert_eq!(
            handle.workspace_path,
            std::fs::canonicalize(tmp.path()).unwrap()
        );
        assert!(provisioner.is_live(&handle));
        assert_eq!(
            provisioner.config(&handle).expect("config").network,
            SessionNetwork::Isolated {
                resolvable_hosts: Vec::new()
            }
        );

        let output = provisioner
            .run(
                &handle,
                &sh(&boundary_probe(&token, host_marker.path())).env("TOKEN", &token),
                Some(Duration::from_secs(60)),
            )
            .await
            .expect("run probe");
        log.record("boundary probe", &output);
        let stdout = output.stdout_lossy();
        check!(log, output.success(), "the probe must succeed");
        check!(
            log,
            stdout.contains("WS_WROTE"),
            "the workspace must be writable"
        );
        check!(
            log,
            std::fs::read_to_string(tmp.path().join("probe.txt")).is_ok_and(|s| s == "ok\n"),
            "the workspace write must reach the host"
        );
        check!(log, stdout.contains("NIX_DENIED"), "/nix must be read-only");
        check!(
            log,
            stdout.contains("ETC_VISIBLE") && stdout.contains("HOST_HIDDEN"),
            "only bubblewrap's read view may be visible, not {}",
            host_marker.path().display()
        );
        check!(
            log,
            !Path::new(&format!("/nix/escape-marker-{token}")).exists(),
            "the /nix write leaked to the host"
        );
        let ifaces: Vec<&str> = stdout.lines().filter(|l| l.starts_with("IFACE ")).collect();
        check!(
            log,
            ifaces == ["IFACE lo"],
            "default-tight has only loopback: {ifaces:?}"
        );
        for host in ["mastodon.social", "example.com"] {
            check!(
                log,
                stdout.contains(&format!("UNRESOLVED {host}")),
                "{host} must not resolve in default-tight"
            );
        }

        provisioner.teardown(&handle).await.expect("teardown");
        assert!(!provisioner.is_live(&handle));
        let err = provisioner.run(&handle, &sh("true"), None).await.unwrap_err();
        check!(
            log,
            err.message.contains("not live"),
            "a torn-down handle must not run: {err}"
        );
        provisioner.teardown(&handle).await.expect("repeat teardown is Ok");

        check!(
            log,
            host_processes_with(&token).is_empty(),
            "no sandbox process may outlive teardown: {:?}",
            host_processes_with(&token)
        );
        check!(
            log,
            own_mount_table() == mounts_before,
            "the supervisor's mount table changed"
        );
        check!(
            log,
            entries_of(tmp.path()) == ["probe.txt"],
            "the workspace holds only what the command wrote: {:?}",
            entries_of(tmp.path())
        );
    }

    /// `mastodon-egress` end to end: still only loopback, and exactly
    /// `mastodon.social` resolves (to the loopback address) through the
    /// hosts-only allowlist; `example.com` does not.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_mastodon_egress_session_resolves_only_mastodon_social() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log = TestLog::new("native_mastodon_egress_session_resolves_only_mastodon_social");
        let tmp = tempfile::TempDir::new().expect("workspace");
        let ws = workspace_of(&tmp);
        let token = unique_token();
        let host_marker = host_marker_outside_read_view();
        let provisioner = LinuxSandboxProvisioner::new();

        let handle = provisioner.provision(MASTODON_EGRESS_PROFILE, &ws).await.expect("provision");
        assert_eq!(handle.kind, "linux-native:mastodon-egress");
        assert_eq!(
            provisioner.config(&handle).expect("config").network,
            SessionNetwork::Isolated {
                resolvable_hosts: vec!["mastodon.social".to_string()]
            }
        );

        let output = provisioner
            .run(
                &handle,
                &sh(&boundary_probe(&token, host_marker.path())),
                Some(Duration::from_secs(60)),
            )
            .await
            .expect("run probe");
        log.record("boundary probe", &output);
        let stdout = output.stdout_lossy();
        check!(log, output.success(), "the probe must succeed");
        let ifaces: Vec<&str> = stdout.lines().filter(|l| l.starts_with("IFACE ")).collect();
        check!(
            log,
            ifaces == ["IFACE lo"],
            "mastodon-egress has only loopback: {ifaces:?}"
        );
        check!(
            log,
            stdout.lines().any(|l| l.starts_with("RESOLVED mastodon.social 127.0.0.1")),
            "mastodon.social must resolve to the loopback address"
        );
        check!(
            log,
            stdout.contains("UNRESOLVED example.com"),
            "example.com must not resolve"
        );
        check!(log, stdout.contains("NIX_DENIED"), "/nix must be read-only");
        check!(
            log,
            stdout.contains("ETC_VISIBLE") && stdout.contains("HOST_HIDDEN"),
            "only bubblewrap's read view may be visible, not {}",
            host_marker.path().display()
        );

        provisioner.teardown(&handle).await.expect("teardown");
        assert!(!provisioner.is_live(&handle));
        check!(
            log,
            host_processes_with(&token).is_empty(),
            "no sandbox process may outlive teardown"
        );
    }

    /// Teardown while a command runs kills its whole sandbox (a
    /// background process included), makes that `run` fail, and
    /// returns only after the run has killed its sandbox: when it
    /// returns, every process of the command is dead or has `SIGKILL`
    /// pending, and soon none is left.
    ///
    /// A current-thread runtime makes the "only after" observable: the
    /// interrupted `run` task cannot progress while the test's own task
    /// runs, so a teardown that returned before that run had dropped
    /// its sandbox would leave the sleeping processes unsignalled.
    #[tokio::test(flavor = "current_thread")]
    async fn native_teardown_kills_running_commands() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log = TestLog::new("native_teardown_kills_running_commands");
        let tmp = tempfile::TempDir::new().expect("workspace");
        let ws = workspace_of(&tmp);
        let token = unique_token();
        let provisioner = Arc::new(LinuxSandboxProvisioner::new());
        let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");

        // Both the foreground shell and the background one carry the
        // token on their command lines.
        let script = format!("sh -c 'sleep 600; : {token}' & sleep 600; : {token}");
        let running = {
            let provisioner = Arc::clone(&provisioner);
            let handle = handle.clone();
            tokio::spawn(async move { provisioner.run(&handle, &sh(&script), None).await })
        };
        let started = eventually(Duration::from_secs(30), || {
            host_processes_with(&token).len() >= 2
        })
        .await;
        log.note(format!("running: {:?}", host_processes_with(&token)));
        check!(log, started, "the sandboxed processes must start");

        tokio::time::timeout(Duration::from_secs(30), provisioner.teardown(&handle))
            .await
            .expect("teardown must not hang")
            .expect("teardown");
        let not_killed = host_processes_not_killed(&token);
        log.note(format!("not killed when teardown returned: {not_killed:?}"));
        check!(
            log,
            not_killed.is_empty(),
            "teardown returned before the sandbox was killed: {not_killed:?}"
        );
        let result = tokio::time::timeout(Duration::from_secs(30), running)
            .await
            .expect("the run must end after teardown")
            .expect("run task");
        log.note(format!("run result: {result:?}"));
        let err = result.expect_err("a run interrupted by teardown is an error");
        check!(
            log,
            err.message.contains("torn down"),
            "unexpected error: {err}"
        );

        let gone = eventually(Duration::from_secs(10), || {
            host_processes_with(&token).is_empty()
        })
        .await;
        log.note(format!("left behind: {:?}", host_processes_with(&token)));
        check!(log, gone, "no sandbox process may outlive teardown");
    }

    /// A run that exceeds its timeout is killed and reported as timed
    /// out (an output, not an error); its processes are gone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_run_timeout_kills_the_sandbox() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log = TestLog::new("native_run_timeout_kills_the_sandbox");
        let tmp = tempfile::TempDir::new().expect("workspace");
        let token = unique_token();
        let provisioner = LinuxSandboxProvisioner::new();
        let handle = provisioner
            .provision(DEFAULT_TIGHT_PROFILE, &workspace_of(&tmp))
            .await
            .expect("provision");

        let output = tokio::time::timeout(
            Duration::from_secs(30),
            provisioner.run(
                &handle,
                &sh(&format!("sleep 600; : {token}")),
                Some(Duration::from_secs(1)),
            ),
        )
        .await
        .expect("the timeout must end the run")
        .expect("a timed-out run is an output");
        log.record("timed-out run", &output);
        check!(
            log,
            output.timed_out && !output.success(),
            "the run must time out"
        );
        let gone = eventually(Duration::from_secs(10), || {
            host_processes_with(&token).is_empty()
        })
        .await;
        check!(log, gone, "the timed-out sandbox must be gone");
        provisioner.teardown(&handle).await.expect("teardown");
    }

    /// Invalid input is rejected with context before any handle exists:
    /// an unknown profile, a missing workspace, a handle this
    /// provisioner never issued, and an issued handle whose workspace
    /// was altered.  Tearing down a foreign handle is `Ok`.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_provisioner_rejects_invalid_profiles_workspaces_and_handles() {
        let tmp = tempfile::TempDir::new().expect("workspace");
        let ws = workspace_of(&tmp);
        let provisioner = LinuxSandboxProvisioner::new();

        let err = provisioner.provision("does-not-exist", &ws).await.unwrap_err();
        assert!(err.message.contains("unknown sandbox profile"), "{err}");

        let missing = MaterializedWorkspace {
            root: tmp.path().join("absent"),
            ..MaterializedWorkspace::default()
        };
        let err = provisioner.provision(DEFAULT_TIGHT_PROFILE, &missing).await.unwrap_err();
        assert!(
            err.message.contains("default-tight") && err.message.contains("absent"),
            "the error must name the profile and the workspace: {err}"
        );

        let foreign = SandboxHandle {
            id: "never-issued".into(),
            workspace_path: tmp.path().to_path_buf(),
            kind: "linux-native:default-tight".into(),
        };
        let err = provisioner.run(&foreign, &sh("true"), None).await.unwrap_err();
        assert!(err.message.contains("not live"), "{err}");
        provisioner.teardown(&foreign).await.expect("foreign teardown is Ok");

        let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");
        let other = tempfile::TempDir::new().expect("other workspace");
        let altered = SandboxHandle {
            workspace_path: other.path().to_path_buf(),
            ..handle.clone()
        };
        let err = provisioner.run(&altered, &sh("true"), None).await.unwrap_err();
        assert!(err.message.contains("provisioned for"), "{err}");
        provisioner.teardown(&handle).await.expect("teardown");
    }

    /// A session workspace the way the materializer lays it out: a
    /// fresh directory directly under `root`.
    fn session_workspace(root: &Path) -> MaterializedWorkspace {
        let dir = root.join(uuid::Uuid::now_v7().to_string());
        std::fs::create_dir(&dir).expect("create session workspace");
        MaterializedWorkspace {
            root: dir,
            ..MaterializedWorkspace::default()
        }
    }

    /// The boundary facts a probe reported (its marker lines), for
    /// comparing two runs.
    fn probe_facts(stdout: &str) -> Vec<String> {
        stdout
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// A handle persisted by one provisioner instance is served by a
    /// fresh instance (a process restart) once adopted, with exactly
    /// the boundary it had: the same configuration, and a probe that
    /// reports the same facts (workspace writable and shared with the
    /// host, `/nix` read-only, the host file outside the read view
    /// hidden, only loopback, and the profile's resolution rules).
    /// Before adoption the fresh instance refuses the handle; adoption
    /// is idempotent; a handle torn down after adoption is forgotten
    /// (not live, refused by `run`), and whether it may be adopted
    /// again is left to its session row.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_persisted_handle_is_adopted_after_restart_with_an_identical_boundary() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log = TestLog::new(
            "native_persisted_handle_is_adopted_after_restart_with_an_identical_boundary",
        );
        let root = tempfile::TempDir::new().expect("workspace root");
        let host_marker = host_marker_outside_read_view();
        for (profile, resolved) in [
            (DEFAULT_TIGHT_PROFILE, None),
            (MASTODON_EGRESS_PROFILE, Some("mastodon.social")),
        ] {
            let token = unique_token();
            let probe = sh(&boundary_probe(&token, host_marker.path()));
            let ws = session_workspace(root.path());

            // The first "process": provision, run, persist the handle.
            let first = LinuxSandboxProvisioner::new();
            let issued = first.provision(profile, &ws).await.expect("provision");
            let issued_config = first.config(&issued).expect("config");
            let before = first
                .run(&issued, &probe, Some(Duration::from_secs(60)))
                .await
                .expect("run probe before the restart");
            log.record(&format!("{profile} before restart"), &before);
            let persisted = encode_handle(&issued).expect("encode handle");
            drop(first);

            // The second "process" knows only the persisted bytes.
            let second = LinuxSandboxProvisioner::new();
            let handle = decode_handle(&persisted).expect("decode handle");
            assert_eq!(handle, issued);
            let err = second.run(&handle, &probe, None).await.unwrap_err();
            check!(
                log,
                err.message.contains("not adopted"),
                "{profile}: a fresh provisioner must refuse an unadopted handle: {err}"
            );
            second.adopt(&handle, profile, root.path()).await.expect("adopt after restart");
            check!(
                log,
                second.is_live(&handle),
                "{profile}: adopted handle is live"
            );
            second
                .adopt(&handle, profile, root.path())
                .await
                .expect("adoption is idempotent");
            check!(
                log,
                second.config(&handle).expect("config") == issued_config,
                "{profile}: the adopted configuration differs from the provisioned one"
            );

            let after = second
                .run(&handle, &probe, Some(Duration::from_secs(60)))
                .await
                .expect("run probe after the restart");
            log.record(&format!("{profile} after restart"), &after);
            let stdout = after.stdout_lossy();
            check!(log, after.success(), "{profile}: the probe must succeed");
            check!(
                log,
                probe_facts(&stdout) == probe_facts(&before.stdout_lossy()),
                "{profile}: the boundary changed across the restart"
            );
            check!(
                log,
                stdout.contains("WS_WROTE"),
                "{profile}: workspace writable"
            );
            check!(
                log,
                stdout.contains("NIX_DENIED"),
                "{profile}: /nix read-only"
            );
            check!(
                log,
                stdout.contains("ETC_VISIBLE") && stdout.contains("HOST_HIDDEN"),
                "{profile}: only bubblewrap's read view may be visible"
            );
            let ifaces: Vec<&str> = stdout.lines().filter(|l| l.starts_with("IFACE ")).collect();
            check!(
                log,
                ifaces == ["IFACE lo"],
                "{profile}: only loopback: {ifaces:?}"
            );
            for host in ["mastodon.social", "example.com"] {
                let expect_resolved = resolved == Some(host);
                check!(
                    log,
                    stdout.lines().any(|l| l.starts_with(&format!("RESOLVED {host} 127.0.0.1")))
                        == expect_resolved
                        && stdout.contains(&format!("UNRESOLVED {host}")) != expect_resolved,
                    "{profile}: {host} must {}resolve",
                    if expect_resolved { "" } else { "not " }
                );
            }
            check!(
                log,
                std::fs::read_to_string(ws.root.join("probe.txt")).is_ok_and(|s| s == "ok\n"),
                "{profile}: the workspace write must reach the host"
            );

            second.teardown(&handle).await.expect("teardown");
            let err = second.run(&handle, &probe, None).await.unwrap_err();
            check!(
                log,
                err.message.contains("not live") && !second.is_live(&handle),
                "{profile}: a torn-down handle must not run: {err}"
            );
            check!(
                log,
                second.lock_handles().is_empty(),
                "{profile}: a torn-down handle must be forgotten"
            );
            check!(
                log,
                host_processes_with(&token).is_empty(),
                "{profile}: no sandbox process may outlive teardown"
            );
        }
    }

    /// Adoption fails closed on every persisted handle a fresh
    /// `provision` would not have issued for the expected profile and
    /// a workspace directly under the workspace root, and a refused
    /// handle stays unusable.  An id that is live cannot be adopted,
    /// run or torn down with different fields (a forged handle cannot
    /// reach another session's sandbox).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_adopt_refuses_tampered_handles() {
        let root = tempfile::TempDir::new().expect("workspace root");
        let root_path = std::fs::canonicalize(root.path()).expect("canonical root");
        let outside = tempfile::TempDir::new().expect("directory outside the root");
        let ws = session_workspace(&root_path);
        let other_ws = session_workspace(&root_path);
        let handle = LinuxSandboxProvisioner::new()
            .provision(DEFAULT_TIGHT_PROFILE, &ws)
            .await
            .expect("provision");

        let nested = root_path.join("nested").join("ws");
        std::fs::create_dir_all(&nested).expect("nested workspace");
        let file = root_path.join("a-file");
        std::fs::write(&file, "x").expect("file under the root");
        let link_inside = root_path.join("link-inside");
        std::os::unix::fs::symlink(&handle.workspace_path, &link_inside).expect("symlink");
        let link_outside = root_path.join("link-outside");
        std::os::unix::fs::symlink(outside.path(), &link_outside).expect("symlink");
        let ws_name = handle.workspace_path.file_name().expect("workspace name").to_owned();
        let dotted = handle.workspace_path.join("..").join(&ws_name);

        // The same id in other spellings `Uuid::parse_str` accepts.
        let parsed_id = uuid::Uuid::parse_str(&handle.id).expect("issued id is a UUID");
        let simple_id = parsed_id.simple().to_string();
        let urn_id = parsed_id.urn().to_string();
        let with_kind = |kind: &str| SandboxHandle {
            kind: kind.to_string(),
            ..handle.clone()
        };
        let with_workspace = |path: &Path| SandboxHandle {
            workspace_path: path.to_path_buf(),
            ..handle.clone()
        };
        let with_id = |id: &str| SandboxHandle {
            id: id.to_string(),
            ..handle.clone()
        };
        // Handles a fresh provision would not have issued, adopted for
        // the profile and root the genuine handle was issued for.
        let not_native = "is not \"linux-native:\"<profile>";
        let other_profile = "issued for sandbox profile";
        let not_under = "directly under";
        let not_canonical = "not canonical";
        let not_uuid = "not a UUID";
        let tampered: Vec<(&str, SandboxHandle, &str)> = vec![
            (
                "bwrap kind",
                with_kind("linux-bwrap:default-tight"),
                not_native,
            ),
            (
                "prefix case",
                with_kind("Linux-Native:default-tight"),
                not_native,
            ),
            ("empty profile", with_kind("linux-native:"), other_profile),
            (
                "widened profile",
                with_kind("linux-native:mastodon-egress"),
                other_profile,
            ),
            (
                "padded profile",
                with_kind("linux-native:default-tight "),
                other_profile,
            ),
            (
                "outside the root",
                with_workspace(outside.path()),
                not_under,
            ),
            ("the root itself", with_workspace(&root_path), not_under),
            ("nested under the root", with_workspace(&nested), not_under),
            (
                "missing",
                with_workspace(&root_path.join("absent")),
                "cannot be resolved",
            ),
            ("a file", with_workspace(&file), "not a directory"),
            (
                "symlink to the workspace",
                with_workspace(&link_inside),
                not_canonical,
            ),
            (
                "symlink out of the root",
                with_workspace(&link_outside),
                not_under,
            ),
            ("dot-dot path", with_workspace(&dotted), not_canonical),
            (
                "relative path",
                with_workspace(Path::new(&ws_name)),
                "cannot be resolved",
            ),
            ("id not a UUID", with_id("never-issued"), not_uuid),
            ("simple-form UUID", with_id(&simple_id), not_uuid),
            ("URN-form UUID", with_id(&urn_id), not_uuid),
        ];
        let mut cases: Vec<(&str, SandboxHandle, &str, PathBuf, &str)> = tampered
            .into_iter()
            .map(|(case, h, expected)| {
                (case, h, DEFAULT_TIGHT_PROFILE, root_path.clone(), expected)
            })
            .collect();
        // The genuine handle, adopted with a request it does not fit.
        cases.extend([
            (
                "other root",
                handle.clone(),
                DEFAULT_TIGHT_PROFILE,
                outside.path().to_path_buf(),
                not_under,
            ),
            (
                "filesystem root as the workspace root",
                with_workspace(Path::new("/tmp")),
                DEFAULT_TIGHT_PROFILE,
                PathBuf::from("/"),
                "cannot be the filesystem root",
            ),
            (
                "missing root",
                handle.clone(),
                DEFAULT_TIGHT_PROFILE,
                root_path.join("none"),
                "session workspace root",
            ),
            (
                "profile changed",
                handle.clone(),
                MASTODON_EGRESS_PROFILE,
                root_path.clone(),
                "configured with \"mastodon-egress\"",
            ),
            (
                "unknown profile",
                with_kind("linux-native:nope"),
                "nope",
                root_path.clone(),
                "unknown sandbox profile",
            ),
        ]);

        let provisioner = LinuxSandboxProvisioner::new();

        for (case, tampered, profile, workspace_root, expected) in &cases {
            let err = provisioner
                .adopt(tampered, profile, workspace_root)
                .await
                .expect_err(&format!("{case}: adoption must be refused"));
            assert!(
                err.message.contains("refusing to adopt") && err.message.contains(expected),
                "{case}: expected an error mentioning {expected:?}: {err}"
            );
            assert!(
                !provisioner.is_live(tampered),
                "{case}: refused handle is live"
            );
            let err = provisioner.run(tampered, &sh("true"), None).await.unwrap_err();
            assert!(
                err.message.contains("not live"),
                "{case}: refused handle runs: {err}"
            );
        }

        // The genuine handle is still adoptable after every refusal.
        provisioner
            .adopt(&handle, DEFAULT_TIGHT_PROFILE, &root_path)
            .await
            .expect("adopt the genuine handle");

        // Its workspace is in use now: another id naming it is refused,
        // even though everything else about that handle is valid.
        let same_workspace = with_id(&uuid::Uuid::now_v7().to_string());
        let err = provisioner
            .adopt(&same_workspace, DEFAULT_TIGHT_PROFILE, &root_path)
            .await
            .unwrap_err();
        assert!(err.message.contains("is in use by sandbox handle"), "{err}");
        assert!(!provisioner.is_live(&same_workspace));

        // Its id is live now: other fields under that id are refused,
        // whether adopted, run or torn down.
        let other_workspace = with_workspace(&other_ws.root);
        let err = provisioner
            .adopt(&other_workspace, DEFAULT_TIGHT_PROFILE, &root_path)
            .await
            .unwrap_err();
        assert!(err.message.contains("provisioned for"), "{err}");
        let other_profile = with_kind("linux-native:mastodon-egress");
        let err = provisioner
            .adopt(&other_profile, MASTODON_EGRESS_PROFILE, &root_path)
            .await
            .unwrap_err();
        assert!(err.message.contains("issued as"), "{err}");
        let err = provisioner.run(&other_profile, &sh("true"), None).await.unwrap_err();
        assert!(err.message.contains("issued as"), "{err}");
        let err = provisioner.teardown(&other_workspace).await.unwrap_err();
        assert!(err.message.contains("provisioned for"), "{err}");
        assert!(
            provisioner.is_live(&handle),
            "a forged teardown must not retire the handle"
        );
        assert_eq!(
            provisioner.config(&handle).expect("config"),
            LinuxSandboxProvisioner::config_for_profile(
                DEFAULT_TIGHT_PROFILE,
                &handle.workspace_path
            )
            .expect("profile config")
        );
        provisioner.teardown(&handle).await.expect("teardown");
    }

    /// A workspace whose ancestor another user could write (and so
    /// rename the workspace and swap in a symlink, failing every later
    /// launch of the session) is refused by both `provision` and
    /// `adopt`; the sticky bit, which stops others renaming entries they
    /// do not own, makes the same mode acceptable.  The tempdir is the
    /// only ancestor whose mode the test changes; it is created by this
    /// process's user, as the materializer's root is.
    #[tokio::test]
    async fn native_workspace_replaceable_by_other_users_is_refused() {
        use std::os::unix::fs::PermissionsExt as _;
        let root = tempfile::TempDir::new().expect("workspace root");
        let root_path = std::fs::canonicalize(root.path()).expect("canonical root");
        let set_mode = |mode: u32| {
            std::fs::set_permissions(&root_path, std::fs::Permissions::from_mode(mode))
                .expect("chmod workspace root");
        };
        let ws = session_workspace(&root_path);
        let handle = LinuxSandboxProvisioner::new()
            .provision(DEFAULT_TIGHT_PROFILE, &ws)
            .await
            .expect("provision under a private root");

        for mode in [0o777, 0o770, 0o757] {
            set_mode(mode);
            let err = LinuxSandboxProvisioner::new()
                .provision(DEFAULT_TIGHT_PROFILE, &session_workspace(&root_path))
                .await
                .expect_err(&format!("mode {mode:o}: provision must be refused"));
            assert!(
                err.message.contains("writable by group or others"),
                "mode {mode:o}: {err}"
            );
            let provisioner = LinuxSandboxProvisioner::new();
            let err = provisioner
                .adopt(&handle, DEFAULT_TIGHT_PROFILE, &root_path)
                .await
                .expect_err(&format!("mode {mode:o}: adoption must be refused"));
            assert!(
                err.message.contains("refusing to adopt")
                    && err.message.contains("writable by group or others"),
                "mode {mode:o}: {err}"
            );
            assert!(!provisioner.is_live(&handle), "mode {mode:o}");
        }

        set_mode(0o1777);
        let provisioner = LinuxSandboxProvisioner::new();
        provisioner
            .adopt(&handle, DEFAULT_TIGHT_PROFILE, &root_path)
            .await
            .expect("a sticky root is accepted");
        provisioner
            .provision(DEFAULT_TIGHT_PROFILE, &session_workspace(&root_path))
            .await
            .expect("provision under a sticky root");
        set_mode(0o700);
    }

    /// A provisioned workspace that is renamed away and replaced before
    /// the next command (by a symlink to another directory, then by that
    /// directory itself) is never written: the command fails to start
    /// (closed) and the swap target stays empty, whether the command
    /// writes relative to its default working directory or by the
    /// workspace's absolute path.  With the original back in place the
    /// same handle works again, and the writes land in it.  Before
    /// sandbox-core pinned the workspace, the launch bound whatever the
    /// path named and the writes landed in the swap target.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_workspace_swapped_after_provisioning_is_never_written() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log = TestLog::new("native_workspace_swapped_after_provisioning_is_never_written");
        let root = tempfile::TempDir::new().expect("workspace root");
        let root_path = std::fs::canonicalize(root.path()).expect("canonical root");
        let ws = session_workspace(&root_path);
        let provisioner = LinuxSandboxProvisioner::new();
        let handle = provisioner.provision(DEFAULT_TIGHT_PROFILE, &ws).await.expect("provision");
        let path = handle.workspace_path.clone();
        let moved = root_path.join("validated-moved-away");
        let target = tempfile::TempDir::new().expect("swap target");
        let target_path = std::fs::canonicalize(target.path()).expect("canonical target");
        let script = format!(
            "echo relative > marker-relative; echo absolute > '{}/marker-absolute'; echo RAN",
            path.display()
        );

        std::fs::rename(&path, &moved).expect("rename the workspace away");
        std::os::unix::fs::symlink(&target_path, &path).expect("symlink in its place");
        let output = provisioner.run(&handle, &sh(&script), None).await;
        log.note(format!("symlink swap: {output:?}"));
        check!(
            log,
            entries_of(&target_path).is_empty(),
            "symlink swap: the sandbox wrote into the swap target: {:?}",
            entries_of(&target_path)
        );
        let refused = |output: &Result<SandboxOutput, SandboxError>| match output {
            Ok(output) => {
                !output.success()
                    && !output.stdout_lossy().contains("RAN")
                    && output.stderr_lossy().contains("no longer the directory that was validated")
            }
            Err(_) => true,
        };
        check!(
            log,
            refused(&output),
            "symlink swap: the command must fail closed"
        );

        std::fs::remove_file(&path).expect("remove the symlink");
        let other = root_path.join("other");
        std::fs::create_dir(&other).expect("create another directory");
        std::fs::rename(&other, &path).expect("move another directory in");
        let output = provisioner.run(&handle, &sh(&script), None).await;
        log.note(format!("directory swap: {output:?}"));
        check!(
            log,
            entries_of(&path).is_empty(),
            "directory swap: the sandbox wrote into the replacement: {:?}",
            entries_of(&path)
        );
        check!(
            log,
            refused(&output),
            "directory swap: the command must fail closed"
        );
        check!(
            log,
            entries_of(&moved).is_empty(),
            "nothing ran, so the validated workspace holds nothing: {:?}",
            entries_of(&moved)
        );

        std::fs::remove_dir(&path).expect("remove the replacement");
        std::fs::rename(&moved, &path).expect("move the workspace back");
        let output = provisioner.run(&handle, &sh(&script), None).await.expect("run");
        log.record("restored", &output);
        check!(log, output.success(), "the restored workspace must work");
        let mut written = entries_of(&path);
        written.sort();
        check!(
            log,
            written == ["marker-absolute", "marker-relative"],
            "the writes must land in the validated workspace: {written:?}"
        );
        provisioner.teardown(&handle).await.expect("teardown");
    }

    /// Every teardown of a handle waits for the kills, not only the
    /// first: a second teardown that starts while the first is still
    /// waiting for a running command returns only once that command has
    /// killed its sandbox.
    ///
    /// The interleaving is made deterministic on a current-thread
    /// runtime: the first teardown is polled once by hand (it retires
    /// the handle, signals the run and waits), then spawned; the second
    /// runs on the test task.  Until the test task yields, nothing else
    /// runs, so a second teardown that returned without waiting would
    /// leave the sleeping processes unsignalled.
    #[tokio::test(flavor = "current_thread")]
    async fn native_concurrent_teardowns_each_wait_for_the_kills() {
        // This host may not be able to give the sandbox its own mount tree;
        // see `sandbox_run_available`.
        if let Err(reason) = sandbox_run_available().await {
            ci_skip_tracker::skip_void!(
                format!(
                    "the sandbox cannot run a command on this host ({reason}). Needs a Linux \
                     host that permits a private mount tree, as the ephemeral `Sandbox \
                     isolation` runner does."
                )
                .as_str()
            );
        }
        let mut log = TestLog::new("native_concurrent_teardowns_each_wait_for_the_kills");
        let tmp = tempfile::TempDir::new().expect("workspace");
        let token = unique_token();
        let provisioner = Arc::new(LinuxSandboxProvisioner::new());
        let handle = provisioner
            .provision(DEFAULT_TIGHT_PROFILE, &workspace_of(&tmp))
            .await
            .expect("provision");

        let script = format!("sh -c 'sleep 600; : {token}' & sleep 600; : {token}");
        let running = {
            let provisioner = Arc::clone(&provisioner);
            let handle = handle.clone();
            tokio::spawn(async move { provisioner.run(&handle, &sh(&script), None).await })
        };
        let started = eventually(Duration::from_secs(30), || {
            host_processes_with(&token).len() >= 2
        })
        .await;
        log.note(format!("running: {:?}", host_processes_with(&token)));
        check!(log, started, "the sandboxed processes must start");

        let mut first = {
            let provisioner = Arc::clone(&provisioner);
            let handle = handle.clone();
            Box::pin(async move { provisioner.teardown(&handle).await })
        };
        let first_poll =
            std::future::poll_fn(|cx| std::task::Poll::Ready(first.as_mut().poll(cx).is_ready()))
                .await;
        check!(
            log,
            !first_poll,
            "the first teardown must wait for the running command"
        );
        check!(
            log,
            !provisioner.is_live(&handle),
            "the first teardown retired the handle"
        );
        let err = provisioner
            .adopt(
                &handle,
                DEFAULT_TIGHT_PROFILE,
                tmp.path().parent().expect("parent"),
            )
            .await
            .expect_err("a handle being torn down must not be adopted");
        check!(
            log,
            err.message.contains("being torn down"),
            "unexpected adoption error: {err}"
        );
        let first = tokio::spawn(first);

        tokio::time::timeout(Duration::from_secs(30), provisioner.teardown(&handle))
            .await
            .expect("the second teardown must not hang")
            .expect("second teardown");
        let not_killed = host_processes_not_killed(&token);
        log.note(format!(
            "not killed when the second teardown returned: {not_killed:?}"
        ));
        check!(
            log,
            not_killed.is_empty(),
            "the second teardown returned before the sandbox was killed: {not_killed:?}"
        );

        tokio::time::timeout(Duration::from_secs(30), first)
            .await
            .expect("the first teardown must end")
            .expect("first teardown task")
            .expect("first teardown");
        let result = tokio::time::timeout(Duration::from_secs(30), running)
            .await
            .expect("the run must end after teardown")
            .expect("run task");
        let err = result.expect_err("a run interrupted by teardown is an error");
        check!(
            log,
            err.message.contains("torn down"),
            "unexpected error: {err}"
        );
        // A third teardown, after the kills, returns at once.
        provisioner.teardown(&handle).await.expect("repeat teardown is Ok");
        let gone = eventually(Duration::from_secs(10), || {
            host_processes_with(&token).is_empty()
        })
        .await;
        check!(log, gone, "no sandbox process may outlive teardown");
    }
}
