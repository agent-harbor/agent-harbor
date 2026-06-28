// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bridge that lets a local [`ah_vm::orchestrator::VmOrchestrator`]
//! (Tart, Lima, UTM, QEMU) be persisted + reconciled through the
//! same [`VmLifecycleManager`] as a cloud adapter.
//!
//! ## Why this matters
//!
//! Cloud VMs cost money and a crashed daemon must be able to find
//! and destroy any VM it provisioned. The same logic applies to
//! local VMs: a `prepare.sh` test run that crashes mid-iteration
//! leaves orphan Tart VMs that block the next run. By wrapping the
//! local `VmOrchestrator` in this adapter, the **orphan-Tart-VM
//! problem** is fixed by the same reconciler as the cloud orphan
//! problem.
//!
//! ## Mapping
//!
//! - `VmAdapter::provision(req)` → `VmOrchestrator::create_vm` +
//!   `start_vm`. The `ah-attempt-id` tag (which `VmOrchestrator`
//!   has no first-class column for) is stashed by the caller in the
//!   VM name (e.g. `ah-attempt-<uuid>`) — the bridge re-reads it
//!   from `list_vms` during reconciliation by stripping the prefix.
//!
//! - `VmAdapter::destroy(vm_id)` → `VmOrchestrator::stop_vm(force=true)`
//!   followed by `delete_vm(force=true)`. Errors are mapped onto
//!   the CV13 canonical error vocabulary.
//!
//! - `VmAdapter::list_by_tag("ah-attempt-id", attempt_id)` → walk
//!   `VmOrchestrator::list_vms` and filter by name prefix
//!   `ah-attempt-<attempt_id>`.
//!
//! - The snapshot / attach_disk ops return `not_supported` for
//!   `VmOrchestrator` because the trait does not expose a uniform
//!   block-volume primitive. The lifecycle manager records the
//!   error normally; callers that need a backend-specific path can
//!   skip the manager for those ops in v1.

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value as Json;

use ah_cloud_adapter_proto::{Error as AdapterError, ErrorCode};
use ah_vm::orchestrator::{VmCreateOptions, VmError, VmOrchestrator};

use crate::{ListedVm, manager::VmAdapter};

/// Prefix used to encode the AH attempt id into the underlying
/// orchestrator's VM name. The reconciler relies on this to find
/// orphan local VMs.
pub const LOCAL_ATTEMPT_NAME_PREFIX: &str = "ah-attempt-";

/// Bridge object: holds the inner orchestrator behind `Arc<dyn>` so
/// the manager can borrow it across awaits without lifetime gymnastics.
pub struct OrchestratorAdapter {
    inner: Arc<dyn VmOrchestrator>,
    adapter_name: String,
}

impl OrchestratorAdapter {
    /// Wrap an orchestrator. The `adapter_name` is the string that
    /// will be stored in `vm_provisioning_attempts.adapter_name`;
    /// pass the orchestrator's `id()` (`"tart"`, `"lima"`, …) to keep
    /// it consistent with the cloud-adapter naming convention.
    pub fn new(orch: Arc<dyn VmOrchestrator>, adapter_name: impl Into<String>) -> Self {
        Self {
            inner: orch,
            adapter_name: adapter_name.into(),
        }
    }

    /// Helper for the `provision` op — encode an attempt id into a
    /// VM name that [`OrchestratorAdapter::list_by_tag`] can later
    /// reverse-engineer.
    pub fn vm_name_for_attempt(attempt_id: &str) -> String {
        format!("{LOCAL_ATTEMPT_NAME_PREFIX}{attempt_id}")
    }
}

/// Pull a `String` field out of a JSON object.
fn field<'a>(req: &'a Json, key: &str) -> Option<&'a str> {
    req.get(key).and_then(|v| v.as_str())
}

/// Map [`VmError`] onto the canonical CV13 error vocabulary so the
/// persistence layer + reconciler treat local-backend failures the
/// same way as cloud-adapter failures.
fn map_vm_error(err: VmError, op: &str) -> AdapterError {
    let (code, permanent) = match &err {
        VmError::NotAvailable(_) => (ErrorCode::NotSupported, true),
        VmError::NotFound(_) => (ErrorCode::NotFound, true),
        VmError::AlreadyExists(_) => (ErrorCode::Conflict, false),
        VmError::OperationFailed(_) => (ErrorCode::InternalError, false),
        VmError::SshFailed(_) => (ErrorCode::Transient, false),
        VmError::Timeout => (ErrorCode::Transient, false),
        VmError::Io(_) => (ErrorCode::InternalError, false),
        // Durable-HA M3: "state unknown" (adapter exit 47) is transient and
        // NOT permanent — the reconciler defers destructive action and retries
        // on the next inventory rather than treating it as a terminal failure.
        VmError::StateUnknown(_) => (ErrorCode::Transient, false),
        VmError::Other(_) => (ErrorCode::InternalError, false),
    };
    AdapterError {
        code,
        message: format!("{op}: {err}"),
        permanent,
        retry_hint_ms: None,
        details: None,
    }
}

#[async_trait]
impl VmAdapter for OrchestratorAdapter {
    fn adapter_name(&self) -> &str {
        &self.adapter_name
    }

    async fn provision(&self, request: &Json) -> std::result::Result<Json, AdapterError> {
        // Required fields: image and either an explicit name or the
        // manager-injected attempt tag used to derive the name.
        let image = field(request, "image").ok_or_else(|| AdapterError {
            code: ErrorCode::ProtocolError,
            message: "missing `image` field in local orchestrator provision request".into(),
            permanent: true,
            retry_hint_ms: None,
            details: None,
        })?;
        let derived_name = request
            .get("tags")
            .and_then(|tags| tags.get(crate::AH_ATTEMPT_ID_TAG_KEY))
            .and_then(|value| value.as_str())
            .map(Self::vm_name_for_attempt);
        let name =
            field(request, "name").map(str::to_string).or(derived_name).ok_or_else(|| {
                AdapterError {
                    code: ErrorCode::ProtocolError,
                    message: "missing `name` field and `ah-attempt-id` tag".into(),
                    permanent: true,
                    retry_hint_ms: None,
                    details: None,
                }
            })?;

        // The orchestrator trait is synchronous; we run it on the
        // current task. `create_vm`/`start_vm` are short-lived for
        // mocks and for Tart they internally enforce timeouts.
        let orch = Arc::clone(&self.inner);
        let image = image.to_string();
        let id = tokio::task::spawn_blocking(move || {
            let opts = VmCreateOptions {
                name: Some(&name),
                image: &image,
                cpus: None,
                memory_mb: None,
                disk_gb: None,
                mounts: Vec::new(),
                ssh_user: None,
                cloud_init: None,
            };
            let id = orch.create_vm(&opts).map_err(|e| map_vm_error(e, "create_vm"))?;
            orch.start_vm(&id).map_err(|e| map_vm_error(e, "start_vm"))?;
            Ok::<_, AdapterError>(id)
        })
        .await
        .map_err(|e| AdapterError {
            code: ErrorCode::InternalError,
            message: format!("provision join error: {e}"),
            permanent: false,
            retry_hint_ms: None,
            details: None,
        })??;

        Ok(serde_json::json!({"vm_id": id, "state": "running"}))
    }

    async fn destroy(&self, vm_id: &str) -> std::result::Result<Json, AdapterError> {
        let orch = Arc::clone(&self.inner);
        let id = vm_id.to_string();
        tokio::task::spawn_blocking(move || {
            // Best-effort stop first (ignore NotFound — VM may already
            // be stopped); then delete forcefully.
            let _ = orch.stop_vm(&id, true);
            orch.delete_vm(&id, true).map_err(|e| map_vm_error(e, "delete_vm"))
        })
        .await
        .map_err(|e| AdapterError {
            code: ErrorCode::InternalError,
            message: format!("destroy join error: {e}"),
            permanent: false,
            retry_hint_ms: None,
            details: None,
        })??;

        Ok(serde_json::json!({
            "destroyed_at": chrono::Utc::now().to_rfc3339(),
        }))
    }

    async fn list_by_tag(
        &self,
        tag_key: &str,
        tag_value: &str,
    ) -> std::result::Result<Vec<ListedVm>, AdapterError> {
        // Local orchestrators do not have a tag system; the only
        // tag we honour is `ah-attempt-id`, encoded into the VM name.
        if tag_key != crate::AH_ATTEMPT_ID_TAG_KEY {
            return Ok(Vec::new());
        }
        let needle = Self::vm_name_for_attempt(tag_value);
        let orch = Arc::clone(&self.inner);
        let vms = tokio::task::spawn_blocking(move || orch.list_vms())
            .await
            .map_err(|e| AdapterError {
                code: ErrorCode::InternalError,
                message: format!("list_vms join error: {e}"),
                permanent: false,
                retry_hint_ms: None,
                details: None,
            })?
            .map_err(|e| map_vm_error(e, "list_vms"))?;
        Ok(vms
            .into_iter()
            .filter(|vm| vm.name == needle)
            .map(|vm| ListedVm {
                vm_id: vm.id,
                attempt_id_tag: Some(tag_value.to_string()),
            })
            .collect())
    }

    async fn snapshot_volume(&self, _request: &Json) -> std::result::Result<Json, AdapterError> {
        Err(AdapterError {
            code: ErrorCode::NotSupported,
            message: "local VmOrchestrator does not expose a block-volume snapshot primitive"
                .into(),
            permanent: true,
            retry_hint_ms: None,
            details: None,
        })
    }

    async fn snapshot_vm(&self, request: &Json) -> std::result::Result<Json, AdapterError> {
        let vm_id = field(request, "vm_id").ok_or_else(|| AdapterError {
            code: ErrorCode::ProtocolError,
            message: "missing `vm_id` for snapshot_vm".into(),
            permanent: true,
            retry_hint_ms: None,
            details: None,
        })?;
        let label = field(request, "label").unwrap_or("snapshot").to_string();
        let orch = Arc::clone(&self.inner);
        let id = vm_id.to_string();
        let snap = tokio::task::spawn_blocking(move || orch.snapshot(&id, &label))
            .await
            .map_err(|e| AdapterError {
                code: ErrorCode::InternalError,
                message: format!("snapshot join error: {e}"),
                permanent: false,
                retry_hint_ms: None,
                details: None,
            })?
            .map_err(|e| map_vm_error(e, "snapshot"))?;
        Ok(serde_json::json!({"snapshot_id": snap}))
    }

    async fn restore(&self, request: &Json) -> std::result::Result<Json, AdapterError> {
        let vm_id = field(request, "vm_id").ok_or_else(|| AdapterError {
            code: ErrorCode::ProtocolError,
            message: "missing `vm_id` for restore".into(),
            permanent: true,
            retry_hint_ms: None,
            details: None,
        })?;
        let snapshot_id = field(request, "snapshot_id").ok_or_else(|| AdapterError {
            code: ErrorCode::ProtocolError,
            message: "missing `snapshot_id` for restore".into(),
            permanent: true,
            retry_hint_ms: None,
            details: None,
        })?;
        let orch = Arc::clone(&self.inner);
        let id = vm_id.to_string();
        let snap = snapshot_id.to_string();
        tokio::task::spawn_blocking(move || orch.restore_snapshot(&id, &snap))
            .await
            .map_err(|e| AdapterError {
                code: ErrorCode::InternalError,
                message: format!("restore join error: {e}"),
                permanent: false,
                retry_hint_ms: None,
                details: None,
            })?
            .map_err(|e| map_vm_error(e, "restore_snapshot"))?;
        Ok(serde_json::json!({"vm_id": vm_id, "new_vm_id_differs_from_target": false}))
    }

    async fn attach_disk(&self, _request: &Json) -> std::result::Result<Json, AdapterError> {
        Err(AdapterError {
            code: ErrorCode::NotSupported,
            message: "local VmOrchestrator does not expose attach_disk in v1".into(),
            permanent: true,
            retry_hint_ms: None,
            details: None,
        })
    }
}
