// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Sandbox provisioner trait and a test-only stub implementation.
//!
//! The Phase F.4 milestone ships an [`StubSandboxProvisioner`] that
//! is enough to exercise the session-manager state machine; the
//! production implementation that integrates with the existing AH
//! sandbox catalog ships in a follow-up milestone.  The trait is
//! the contract the session manager depends on; once the production
//! provisioner lands, the session manager keeps working unchanged.
//!
//! Why a separate trait rather than reaching into the existing
//! sandbox primitives directly:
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
