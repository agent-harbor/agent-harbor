// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! VM lifecycle manager + crash-recovery reconciler (Cloud-VM-Adapters
//! milestone CV14).
//!
//! # Responsibilities
//!
//! 1. **Durably persist every state-mutating VM operation** before the
//!    adapter (cloud or local) is invoked. The persistence layer is
//!    [`ah_local_db::VmLifecycleStore`]; this crate is the
//!    orchestration glue that uses it.
//! 2. **Wrap any cloud adapter** (via the [`VmAdapter`] trait below
//!    using the wire types from
//!    [`ah_cloud_adapter_proto`](::ah_cloud_adapter_proto)) so the
//!    same persistence rules apply to AWS, Hetzner, Tart, Lima and
//!    every future backend.
//! 3. **Wrap any local [`VmOrchestrator`]
//!    (`ah_vm::orchestrator::VmOrchestrator`)** behind the same
//!    [`VmAdapter`] interface. The [`local_orchestrator::OrchestratorAdapter`]
//!    bridge is what fixes the **orphan-Tart-VM problem** described
//!    in `specs/Public/Cloud-VM-Adapters.md` §"Crash-safe lifecycle":
//!    a local Tart VM created via `OrchestratorAdapter` is just as
//!    discoverable by [`reconcile_orphans`] as a cloud VM.
//! 4. **Reconcile orphans on daemon restart** by walking
//!    `VmLifecycleStore::list_in_flight_attempts`, asking each
//!    adapter to `list` VMs with the `ah-attempt-id` tag, and
//!    destroying anything that matches.
//!
//! # Op vocabulary
//!
//! The op strings persisted to `vm_lifecycle_events.op` match the
//! adapter-protocol vocabulary from CV13
//! (`specs/Public/Cloud-VM-Adapter-Protocol.md` §3.1):
//! `provision`, `destroy`, `attach_disk`, `snapshot_volume`,
//! `snapshot_vm`, `restore`. The non-mutating ops (`version`,
//! `probe`, `list`, `get_console`, `watch_events`, `wait_operation`)
//! do not produce lifecycle rows because there is nothing to reconcile.
//!
//! # What this crate is NOT
//!
//! It is not the runtime adapter discovery layer (Phase 3 milestones
//! own that). It is not a retry-with-backoff harness (that belongs to
//! the daemon caller). And it is not the spawner of the adapter
//! binary — adapter impls are provided by callers as `dyn VmAdapter`
//! implementations.

#![forbid(unsafe_code)]

pub mod local_orchestrator;
pub mod manager;
pub mod noop;
pub mod reconcile;

pub use manager::{VmAdapter, VmLifecycleManager};
pub use reconcile::{
    AttemptReconciliation, ReconciliationOutcome, ReconciliationReport, reconcile_orphans,
};

use serde::{Deserialize, Serialize};

/// The canonical tag key by which the reconciler matches orphan VMs.
/// Adapters that implement `provision` MUST set this tag on the cloud
/// resource (or in their local-VM metadata) so that on daemon restart
/// the `list` op can report VMs that AH believes it owns.
///
/// This contract is the linchpin of the crash-recovery story: an
/// orphan VM is *defined* as a row in `vm_provisioning_attempts`
/// whose state is `in_flight` for which the adapter's `list` returns
/// a VM tagged with `ah-attempt-id=<attempt_id>`.
pub const AH_ATTEMPT_ID_TAG_KEY: &str = "ah-attempt-id";

/// A thin wrapper over the canonical adapter-protocol error so the
/// manager can attach an op name and adapter name without losing the
/// canonical error code.
#[derive(Debug, thiserror::Error)]
pub enum VmLifecycleError {
    #[error("database error: {0}")]
    Db(#[from] ah_local_db::Error),

    /// The adapter returned an error response. Carries the canonical
    /// CV13 error vocabulary so the persistence layer can surface it
    /// to operators verbatim.
    #[error("adapter `{adapter_name}` op `{op}` failed: {error}")]
    Adapter {
        adapter_name: String,
        op: String,
        #[source]
        error: ah_cloud_adapter_proto::Error,
    },

    #[error("serde_json error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Result alias for lifecycle operations.
pub type Result<T> = std::result::Result<T, VmLifecycleError>;

/// A row returned by the adapter `list` op for reconciliation
/// purposes. We do not depend on the protocol's full `VmRow` because
/// some adapters (e.g. local Tart) carry minimal metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ListedVm {
    pub vm_id: String,
    /// The value of the `ah-attempt-id` tag if present. Used by the
    /// reconciler to join against `vm_provisioning_attempts` rows.
    pub attempt_id_tag: Option<String>,
}
