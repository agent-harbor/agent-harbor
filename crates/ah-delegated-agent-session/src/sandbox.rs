// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox provisioner trait and its implementations.
//!
//! - [`SandboxProvisioner`] is the contract the session manager
//!   depends on: provision a sandbox for a profile and a materialized
//!   workspace, tear it down again.
//! - `LinuxSandboxProvisioner` (Linux only) is the production
//!   implementation, a thin adapter over sandbox-core's native session
//!   sandboxes for the Wave F profiles.
//! - `LinuxBwrapSandboxProvisioner` (Linux only) is its deprecated
//!   bubblewrap predecessor, removed in Bwrap-Retirement M4.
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
use std::path::PathBuf;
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

    /// Tear down a previously-provisioned sandbox.  Implementations
    /// should be idempotent: re-tearing-down an already-torn-down
    /// handle returns `Ok(())`.
    async fn teardown(&self, handle: &SandboxHandle) -> Result<(), SandboxError>;
}

/// One recorded `provision` call.
#[derive(Debug, Clone)]
pub struct ProvisionCall {
    /// The `sandbox_profile_id` requested.
    pub sandbox_profile_id: String,
    /// Workspace root the sandbox was asked to expose.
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
/// # Teardown
///
/// [`teardown`](SandboxProvisioner::teardown) retires the handle so no
/// further command starts in it, kills the sandbox of every command
/// still running in it (each such [`Self::run`] returns an error), and
/// returns only once every one of those runs has sent its sandbox
/// `SIGKILL` (a run still starting its sandbox finishes the launch
/// first, so no sandbox escapes the kill).  The kill reaches the
/// sandbox's PID-namespace init and its process group; the kernel then
/// takes every process of the namespace down and sandbox-core's
/// supervisor thread reaps the sandbox asynchronously, so the
/// processes are gone moments after teardown returns rather than
/// strictly before.  The sandbox's mounts live only in its own mount
/// namespace and nothing is created on the host.  Teardown is
/// idempotent, and a handle this provisioner does not hold (never
/// provisioned here, already torn down, or persisted by an earlier
/// process) tears down as `Ok(())`; a second teardown racing the first
/// returns at once, without waiting for the first one's kills.
///
/// Handles are held in memory only: after a restart a persisted handle
/// is no longer live and [`Self::run`] refuses it (fail closed) until
/// the session is provisioned again.
#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct LinuxSandboxProvisioner {
    /// Live handles by handle id.
    live: Mutex<std::collections::HashMap<String, std::sync::Arc<NativeSession>>>,
}

/// One provisioned handle.
#[cfg(target_os = "linux")]
struct NativeSession {
    /// The validated configuration every command of the handle runs in.
    sandbox: sandbox_core::SessionSandbox,
    /// Set once by `teardown`; running commands watch it.
    torn_down: tokio::sync::watch::Sender<bool>,
    /// Held shared by every running command and exclusively by
    /// `teardown`, which therefore returns only after every command
    /// has released (killed) its sandbox.
    in_flight: tokio::sync::RwLock<()>,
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

    /// The validated configuration a live handle runs its commands in
    /// (workspace canonicalized).
    pub fn config(
        &self,
        handle: &SandboxHandle,
    ) -> Result<sandbox_core::SessionSandboxConfig, SandboxError> {
        Ok(self.live_session(handle)?.sandbox.config().clone())
    }

    /// Whether `handle` is live (provisioned here and not torn down).
    pub fn is_live(&self, handle: &SandboxHandle) -> bool {
        self.lock_live().contains_key(&handle.id)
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
    /// workspace (a handle whose fields were altered must not run in
    /// another session's sandbox).
    fn live_session(
        &self,
        handle: &SandboxHandle,
    ) -> Result<std::sync::Arc<NativeSession>, SandboxError> {
        let session = self.lock_live().get(&handle.id).cloned().ok_or_else(|| {
            SandboxError::new(format!(
                "sandbox handle {} is not live in this provisioner (never provisioned \
                 here, already torn down, or persisted by an earlier process)",
                handle.id
            ))
        })?;
        let workspace = &session.sandbox.config().writable_paths[0];
        if handle.workspace_path != *workspace {
            return Err(SandboxError::new(format!(
                "sandbox handle {} names workspace {}, but it was provisioned for {}",
                handle.id,
                handle.workspace_path.display(),
                workspace.display()
            )));
        }
        Ok(session)
    }

    fn lock_live(
        &self,
    ) -> std::sync::MutexGuard<'_, std::collections::HashMap<String, std::sync::Arc<NativeSession>>>
    {
        // A poisoned lock only means another thread panicked while
        // holding it; the map itself is always consistent (single
        // insert/remove operations).
        self.live.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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
        // The workspace is bind-mounted at its canonical path, which is
        // where commands inside the sandbox find it.
        let workspace_path = sandbox.config().writable_paths[0].clone();
        let id = uuid::Uuid::now_v7().to_string();
        let (torn_down, _) = tokio::sync::watch::channel(false);
        self.lock_live().insert(
            id.clone(),
            std::sync::Arc::new(NativeSession {
                sandbox,
                torn_down,
                in_flight: tokio::sync::RwLock::new(()),
            }),
        );
        tracing::debug!(handle = %id, profile = sandbox_profile_id, "native sandbox provisioned");
        Ok(SandboxHandle {
            id,
            workspace_path,
            kind: format!("{LINUX_NATIVE_HANDLE_KIND_PREFIX}{sandbox_profile_id}"),
        })
    }

    async fn teardown(&self, handle: &SandboxHandle) -> Result<(), SandboxError> {
        // Removing the handle first stops new commands from finding it.
        let Some(session) = self.lock_live().remove(&handle.id) else {
            return Ok(());
        };
        session.torn_down.send_replace(true);
        // Running commands observe the flag, drop (kill) their sandbox
        // and release their shared hold; a command between lookup and
        // spawn finds the flag set once it holds the lock.  The write
        // lock is granted once every hold is released.
        let _drained = session.in_flight.write().await;
        tracing::debug!(handle = %handle.id, "native sandbox torn down");
        Ok(())
    }
}

// ---------------------------------------------------------------------
// Deprecated bwrap-backed provisioner (Linux only).
// ---------------------------------------------------------------------

/// Deprecated bubblewrap-backed [`SandboxProvisioner`] for Linux hosts.
///
/// Superseded by [`LinuxSandboxProvisioner`] (Bwrap-Retirement M2),
/// which runs the same Wave F profiles on sandbox-core's native
/// namespaces without the external `bwrap` binary.  Bwrap-Retirement
/// M4 removes this type together with `crates/ah-sandbox-linux`.
///
/// Wraps an [`ah_sandbox_linux::BwrapSandboxProvider`] and translates
/// `sandbox_profile_id` strings into
/// [`SandboxPolicy`](ah_sandbox_linux::SandboxPolicy) payloads for the
/// Wave F profiles (`default-tight`, `mastodon-egress`).  `teardown()` is
/// bookkeeping only: the `bwrap` process is short-lived (one per
/// `execute_in_sandbox` call).
#[cfg(target_os = "linux")]
#[deprecated(
    note = "use LinuxSandboxProvisioner (native sandbox-core); the bwrap provisioner is \
            removed with ah-sandbox-linux in Bwrap-Retirement M4"
)]
pub struct LinuxBwrapSandboxProvisioner {
    bwrap: std::sync::Arc<ah_sandbox_linux::BwrapSandboxProvider>,
    handles_retired: Mutex<std::collections::BTreeSet<String>>,
}

#[cfg(target_os = "linux")]
#[allow(deprecated)] // The deprecated type's own implementation.
impl LinuxBwrapSandboxProvisioner {
    /// Construct a new provisioner wrapping the supplied bwrap
    /// provider.
    pub fn new(bwrap: std::sync::Arc<ah_sandbox_linux::BwrapSandboxProvider>) -> Self {
        Self {
            bwrap,
            handles_retired: Mutex::new(std::collections::BTreeSet::new()),
        }
    }

    /// Borrow the underlying bwrap provider to run commands in the
    /// sandbox shape of a provisioned profile.
    pub fn bwrap(&self) -> &ah_sandbox_linux::BwrapSandboxProvider {
        &self.bwrap
    }

    /// Resolve a `sandbox_profile_id` into a
    /// [`SandboxPolicy`](ah_sandbox_linux::SandboxPolicy).
    pub fn policy_for_profile(
        profile_id: &str,
        workspace_root: &std::path::Path,
    ) -> Result<ah_sandbox_linux::SandboxPolicy, SandboxError> {
        let hosts = wave_f_profile_hosts(profile_id)?;
        Ok(ah_sandbox_linux::SandboxPolicy {
            read_write_paths: vec![workspace_root.to_path_buf()],
            read_only_paths_extra: Vec::new(),
            // `Some(_)` => `--unshare-net`; only these names resolve.
            network_egress_allowlist: Some(hosts.iter().map(|h| (*h).to_string()).collect()),
        })
    }
}

#[cfg(target_os = "linux")]
#[allow(deprecated)] // The deprecated type's own implementation.
#[async_trait]
impl SandboxProvisioner for LinuxBwrapSandboxProvisioner {
    async fn provision(
        &self,
        sandbox_profile_id: &str,
        workspace: &MaterializedWorkspace,
    ) -> Result<SandboxHandle, SandboxError> {
        // Validate the profile up front: an unknown profile id must
        // surface as a `SandboxError`, not inside the first
        // `execute_in_sandbox` call.
        let _policy = Self::policy_for_profile(sandbox_profile_id, &workspace.root)?;
        let id = uuid::Uuid::now_v7().to_string();
        Ok(SandboxHandle {
            id,
            workspace_path: workspace.root.clone(),
            kind: format!("linux-bwrap:{sandbox_profile_id}"),
        })
    }

    async fn teardown(&self, handle: &SandboxHandle) -> Result<(), SandboxError> {
        // Idempotent per the trait contract.
        let mut retired = self.handles_retired.lock().unwrap();
        retired.insert(handle.id.clone());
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

    /// `default-tight` end to end: the workspace is writable and shared
    /// with the host, `/nix` is not, the only interface is loopback, and
    /// no name resolves.  Teardown retires the handle (idempotently) and
    /// leaves no process, mount or stray file behind.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn native_default_tight_session_runs_isolated_and_tears_down_cleanly() {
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
}
