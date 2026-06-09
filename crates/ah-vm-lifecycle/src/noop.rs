// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! In-process noop adapter used by the lifecycle tests and by callers
//! that need a stub for development. Mirrors the canned-response
//! adapter from `crates/ah-cloud-adapter-noop/` but talks the
//! [`VmAdapter`] trait directly (no subprocess spawn) so tests stay
//! hermetic.

use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::{json, Value as Json};

use ah_cloud_adapter_proto::{Error as AdapterError, ErrorCode};

use crate::{manager::VmAdapter, ListedVm, AH_ATTEMPT_ID_TAG_KEY};

/// Recorded invocation against the noop. Tests use this to assert
/// that `provision` ran before the `in_flight` row was finalized
/// (timing assertion via the gate; see
/// [`InProcessNoopAdapter::with_provision_gate`]).
#[derive(Debug, Clone)]
pub struct NoopCall {
    pub op: String,
    pub request: Json,
}

/// Behaviour knobs for the noop adapter. Each test constructs an
/// adapter with the failure-mode it wants to exercise.
#[derive(Debug, Clone, Default)]
pub struct NoopBehaviour {
    /// If `Some`, `provision` returns this error instead of success.
    pub fail_provision_with: Option<AdapterError>,
    /// VMs that `list_by_tag` should return (used by the
    /// reconciliation tests to simulate "cloud has an orphan VM").
    /// Map: tag value (attempt id) -> vm ids to report.
    pub seeded_listings: std::collections::BTreeMap<String, Vec<String>>,
    /// If `true`, `destroy` returns an error so the reconciler's
    /// failure-path test can be exercised. (Not used in the v1
    /// test set but here for completeness.)
    pub fail_destroy: bool,
}

/// In-process noop adapter — keeps a call log so tests can assert
/// the manager called the expected ops in the right order.
pub struct InProcessNoopAdapter {
    name: String,
    behaviour: Mutex<NoopBehaviour>,
    calls: Mutex<Vec<NoopCall>>,
    destroyed_ids: Mutex<Vec<String>>,
    /// Optional barrier that `provision` awaits before returning, so
    /// the persistence-ordering test can observe the row in
    /// `in_flight` BEFORE the adapter returns.
    provision_gate: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

impl InProcessNoopAdapter {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            behaviour: Mutex::new(NoopBehaviour::default()),
            calls: Mutex::new(Vec::new()),
            destroyed_ids: Mutex::new(Vec::new()),
            provision_gate: Mutex::new(None),
        }
    }

    /// Install a behaviour profile (failure modes, seeded listings).
    pub fn set_behaviour(&self, b: NoopBehaviour) {
        *self.behaviour.lock().unwrap() = b;
    }

    /// Install a oneshot the adapter's `provision` will await before
    /// returning. Used by the ordering test to observe the
    /// `in_flight` row mid-flight.
    pub fn with_provision_gate(&self, gate: tokio::sync::oneshot::Receiver<()>) {
        *self.provision_gate.lock().unwrap() = Some(gate);
    }

    /// All recorded calls, in order.
    pub fn calls(&self) -> Vec<NoopCall> {
        self.calls.lock().unwrap().clone()
    }

    /// All vm_ids passed to `destroy`.
    pub fn destroyed(&self) -> Vec<String> {
        self.destroyed_ids.lock().unwrap().clone()
    }

    fn record(&self, op: &str, request: Json) {
        self.calls.lock().unwrap().push(NoopCall {
            op: op.to_string(),
            request,
        });
    }
}

#[async_trait]
impl VmAdapter for InProcessNoopAdapter {
    fn adapter_name(&self) -> &str {
        &self.name
    }

    async fn provision(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, AdapterError> {
        self.record("provision", request.clone());

        // Wait on the optional gate so the test can inspect the
        // `in_flight` row before we return.
        let gate = self.provision_gate.lock().unwrap().take();
        if let Some(rx) = gate {
            let _ = rx.await;
        }

        if let Some(err) = self.behaviour.lock().unwrap().fail_provision_with.clone() {
            return Err(err);
        }

        // Derive a deterministic vm_id from the attempt-id tag if
        // present (so tests can predict it); otherwise generate one.
        let vm_id = request
            .get("tags")
            .and_then(|t| t.get(AH_ATTEMPT_ID_TAG_KEY))
            .and_then(|v| v.as_str())
            .map(|aid| format!("noop-vm-{aid}"))
            .unwrap_or_else(|| "noop-vm".to_string());

        Ok(json!({
            "vm_id": vm_id,
            "state": "running",
        }))
    }

    async fn destroy(
        &self,
        vm_id: &str,
    ) -> std::result::Result<Json, AdapterError> {
        self.record("destroy", json!({"vm_id": vm_id}));
        if self.behaviour.lock().unwrap().fail_destroy {
            return Err(AdapterError {
                code: ErrorCode::InternalError,
                message: "noop adapter configured to fail destroy".into(),
                permanent: false,
                retry_hint_ms: None,
                details: None,
            });
        }
        self.destroyed_ids.lock().unwrap().push(vm_id.to_string());
        Ok(json!({
            "destroyed_at": chrono::Utc::now().to_rfc3339(),
        }))
    }

    async fn list_by_tag(
        &self,
        tag_key: &str,
        tag_value: &str,
    ) -> std::result::Result<Vec<ListedVm>, AdapterError> {
        self.record(
            "list",
            json!({"tag_key": tag_key, "tag_value": tag_value}),
        );
        if tag_key != AH_ATTEMPT_ID_TAG_KEY {
            return Ok(Vec::new());
        }
        let listing = self
            .behaviour
            .lock()
            .unwrap()
            .seeded_listings
            .get(tag_value)
            .cloned()
            .unwrap_or_default();
        Ok(listing
            .into_iter()
            .map(|vm_id| ListedVm {
                vm_id,
                attempt_id_tag: Some(tag_value.to_string()),
            })
            .collect())
    }

    async fn snapshot_volume(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, AdapterError> {
        self.record("snapshot_volume", request.clone());
        Ok(json!({"snapshots": []}))
    }

    async fn snapshot_vm(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, AdapterError> {
        self.record("snapshot_vm", request.clone());
        Ok(json!({"image_id": "noop-image", "source_vm_id": request.get("vm_id"), "source_vm_state_after": "running"}))
    }

    async fn restore(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, AdapterError> {
        self.record("restore", request.clone());
        Ok(json!({"vm_id": "noop-vm-restored", "new_vm_id_differs_from_target": true}))
    }

    async fn attach_disk(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, AdapterError> {
        self.record("attach_disk", request.clone());
        Ok(json!({"disk_handle": "noop-disk", "hot_plug": true}))
    }
}
