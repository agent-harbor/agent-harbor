// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! [`VmLifecycleManager`] — wraps any [`VmAdapter`] so that every
//! state-mutating op is persisted to the
//! [`ah_local_db::VmLifecycleStore`] BEFORE the adapter runs and the
//! result is recorded AFTER. This is the "crash-safe lifecycle"
//! contract from `specs/Public/Cloud-VM-Adapters.md`.
//!
//! ## The persistence ordering rule
//!
//! For every op the manager:
//! 1. Inserts a row with `state = 'in_flight'` carrying the request
//!    JSON, BEFORE the adapter is invoked.
//! 2. Calls the adapter.
//! 3. Updates the row to `'success'` (and writes
//!    `vm_lifecycle_events` for the op) on Ok; to `'failed'` with
//!    the canonical CV13 error code on Err.
//!
//! Steps (1) and (3) are separate database round-trips on purpose:
//! a crash between them leaves an `in_flight` row that the
//! [`reconcile_orphans`] routine will see on next boot.
//!
//! ## Op coverage in v1
//!
//! `provision` is the only op that owns its own attempt row (it is
//! the only op that *creates* a VM). All other ops
//! (`destroy`, `attach_disk`, `snapshot_volume`, `snapshot_vm`,
//! `restore`) are recorded as **events** against the attempt row of
//! the VM they target — the caller passes an `attempt_id` looked up
//! by `vm_id`. For ops on VMs whose attempt row predates this
//! schema (legacy fleets), the caller may pass a freshly-created
//! "synthetic" attempt id; rows still appear in
//! `vm_lifecycle_events` so the audit trail is complete.

use ah_local_db::VmLifecycleStore;
use async_trait::async_trait;
use serde_json::Value as Json;

use crate::{AH_ATTEMPT_ID_TAG_KEY, ListedVm, Result, VmLifecycleError};

/// Adapter-protocol surface the manager talks to.
///
/// Mirrors the canonical CV13 op set
/// (`specs/Public/Cloud-VM-Adapter-Protocol.md` §3.1) but only the
/// **state-mutating** subset that the lifecycle layer needs to
/// instrument plus `list` (used by reconciliation).
///
/// Implementations are responsible for:
///
/// - Setting the `ah-attempt-id` tag on every provisioned VM so
///   [`crate::reconcile_orphans`] can find orphans by tag.
/// - Returning errors as
///   [`ah_cloud_adapter_proto::Error`](::ah_cloud_adapter_proto::Error)
///   so the canonical error vocabulary (`quota_exceeded`,
///   `auth_failed`, …) is preserved at the persistence boundary.
///
/// The `request` argument is the JSON-encoded protocol request and
/// the returned `response` is the JSON-encoded protocol response;
/// using `serde_json::Value` keeps this trait small while still
/// letting the manager persist the wire-format exactly as it crossed
/// the adapter boundary. Per-op typed helpers can be layered on top
/// without changing the persistence contract.
#[async_trait]
pub trait VmAdapter: Send + Sync {
    /// A short identifier for diagnostics — `"tart"`, `"lima"`,
    /// `"aws"`, `"hetzner"`, `"noop"`. Stored in
    /// `vm_provisioning_attempts.adapter_name`.
    fn adapter_name(&self) -> &str;

    /// Provision a new VM. The manager injects the canonical
    /// `ah-attempt-id` tag before handing the request to the adapter;
    /// the adapter MUST propagate that tag onto the created resource.
    async fn provision(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, ah_cloud_adapter_proto::Error>;

    /// Destroy a VM by id. Used both for normal shutdowns and by the
    /// reconciler when reaping an orphan.
    async fn destroy(
        &self,
        vm_id: &str,
    ) -> std::result::Result<Json, ah_cloud_adapter_proto::Error>;

    /// List VMs matching the given tag filter. The reconciler calls
    /// this with `{"ah-attempt-id": "<uuid>"}` on every in-flight
    /// row from the database. Implementations MUST filter
    /// server-side where possible; client-side fan-out is acceptable
    /// for adapters whose cloud lacks tag filtering (DO-5
    /// `tag_query_max_predicates`).
    async fn list_by_tag(
        &self,
        tag_key: &str,
        tag_value: &str,
    ) -> std::result::Result<Vec<ListedVm>, ah_cloud_adapter_proto::Error>;

    /// Block-level snapshot of one or more volumes.
    async fn snapshot_volume(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, ah_cloud_adapter_proto::Error>;

    /// Image-level snapshot of an entire VM.
    async fn snapshot_vm(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, ah_cloud_adapter_proto::Error>;

    /// Re-create / in-place-restore from a snapshot.
    async fn restore(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, ah_cloud_adapter_proto::Error>;

    /// Attach a volume to an existing VM.
    async fn attach_disk(
        &self,
        request: &Json,
    ) -> std::result::Result<Json, ah_cloud_adapter_proto::Error>;
}

/// The persistence + adapter glue. Constructed per provisioning
/// attempt; thin, cheap, no state beyond the adapter handle and the
/// store reference.
pub struct VmLifecycleManager<'a, A: VmAdapter + ?Sized> {
    adapter: &'a A,
    store: VmLifecycleStore<'a>,
}

impl<'a, A: VmAdapter + ?Sized> VmLifecycleManager<'a, A> {
    pub fn new(adapter: &'a A, store: VmLifecycleStore<'a>) -> Self {
        Self { adapter, store }
    }

    pub fn store(&self) -> &VmLifecycleStore<'a> {
        &self.store
    }

    /// Provision a VM with persistence. The flow:
    ///
    /// 1. Insert an `in_flight` row.
    /// 2. Call [`VmAdapter::provision`].
    /// 3. Update the row to `success` (+ stash response) or `failed`
    ///    (+ stash the canonical CV13 error code).
    ///
    /// The returned tuple is `(attempt_id, response_json)`. The
    /// manager injects `request.tags["ah-attempt-id"] = attempt_id`
    /// before invoking the adapter, so crash recovery can discover a
    /// VM that was created but not yet recorded as succeeded.
    pub async fn provision(
        &self,
        request: &Json,
        session_id: Option<&str>,
    ) -> Result<(String, Json)> {
        let request_str = serde_json::to_string(request)?;
        let attempt_id = self
            .store
            .record_provisioning_attempt_started(
                self.adapter.adapter_name(),
                session_id,
                &request_str,
            )
            .await?;

        let adapter_request = request_with_attempt_tag(request, &attempt_id);

        match self.adapter.provision(&adapter_request).await {
            Ok(response) => {
                let response_str = serde_json::to_string(&response)?;
                let vm_id = extract_vm_id(&response);
                self.store
                    .record_provisioning_attempt_succeeded(
                        &attempt_id,
                        vm_id.as_deref(),
                        &response_str,
                    )
                    .await?;
                // Also append a lifecycle event so the audit log is
                // complete even for callers who only look at events.
                self.store
                    .record_event(
                        &attempt_id,
                        "provision",
                        &request_str,
                        Some(&response_str),
                        None,
                        None,
                    )
                    .await?;
                Ok((attempt_id, response))
            }
            Err(err) => {
                let code = error_code_str(&err.code);
                self.store
                    .record_provisioning_attempt_failed(&attempt_id, code, &err.message)
                    .await?;
                self.store
                    .record_event(
                        &attempt_id,
                        "provision",
                        &request_str,
                        None,
                        Some(code),
                        Some(&err.message),
                    )
                    .await?;
                Err(VmLifecycleError::Adapter {
                    adapter_name: self.adapter.adapter_name().to_string(),
                    op: "provision".into(),
                    error: err,
                })
            }
        }
    }

    /// Destroy a VM, recording a lifecycle event against the
    /// supplied `attempt_id`. The caller passes the attempt id of
    /// the row this VM was provisioned under (looked up by `vm_id`).
    pub async fn destroy(&self, attempt_id: &str, vm_id: &str) -> Result<Json> {
        let request_str = serde_json::to_string(&serde_json::json!({"vm_id": vm_id}))?;
        match self.adapter.destroy(vm_id).await {
            Ok(response) => {
                let response_str = serde_json::to_string(&response)?;
                self.store
                    .record_event(
                        attempt_id,
                        "destroy",
                        &request_str,
                        Some(&response_str),
                        None,
                        None,
                    )
                    .await?;
                Ok(response)
            }
            Err(err) => {
                let code = error_code_str(&err.code);
                self.store
                    .record_event(
                        attempt_id,
                        "destroy",
                        &request_str,
                        None,
                        Some(code),
                        Some(&err.message),
                    )
                    .await?;
                Err(VmLifecycleError::Adapter {
                    adapter_name: self.adapter.adapter_name().to_string(),
                    op: "destroy".into(),
                    error: err,
                })
            }
        }
    }

    /// Volume snapshot: instrumented like the other ops.
    pub async fn snapshot_volume(&self, attempt_id: &str, request: &Json) -> Result<Json> {
        let request_str = serde_json::to_string(request)?;
        match self.adapter.snapshot_volume(request).await {
            Ok(response) => {
                self.persist_event_ok(attempt_id, "snapshot_volume", &request_str, &response)
                    .await?;
                Ok(response)
            }
            Err(err) => Err(self
                .persist_event_err(attempt_id, "snapshot_volume", &request_str, err)
                .await?),
        }
    }

    /// VM-image snapshot: instrumented like the other ops.
    pub async fn snapshot_vm(&self, attempt_id: &str, request: &Json) -> Result<Json> {
        let request_str = serde_json::to_string(request)?;
        match self.adapter.snapshot_vm(request).await {
            Ok(response) => {
                self.persist_event_ok(attempt_id, "snapshot_vm", &request_str, &response)
                    .await?;
                Ok(response)
            }
            Err(err) => {
                Err(self.persist_event_err(attempt_id, "snapshot_vm", &request_str, err).await?)
            }
        }
    }

    /// Restore: instrumented like the other ops.
    pub async fn restore(&self, attempt_id: &str, request: &Json) -> Result<Json> {
        let request_str = serde_json::to_string(request)?;
        match self.adapter.restore(request).await {
            Ok(response) => {
                self.persist_event_ok(attempt_id, "restore", &request_str, &response).await?;
                Ok(response)
            }
            Err(err) => {
                Err(self.persist_event_err(attempt_id, "restore", &request_str, err).await?)
            }
        }
    }

    /// Attach disk: instrumented like the other ops.
    pub async fn attach_disk(&self, attempt_id: &str, request: &Json) -> Result<Json> {
        let request_str = serde_json::to_string(request)?;
        match self.adapter.attach_disk(request).await {
            Ok(response) => {
                self.persist_event_ok(attempt_id, "attach_disk", &request_str, &response)
                    .await?;
                Ok(response)
            }
            Err(err) => {
                Err(self.persist_event_err(attempt_id, "attach_disk", &request_str, err).await?)
            }
        }
    }

    async fn persist_event_ok(
        &self,
        attempt_id: &str,
        op: &str,
        request_str: &str,
        response: &Json,
    ) -> Result<()> {
        let response_str = serde_json::to_string(response)?;
        self.store
            .record_event(attempt_id, op, request_str, Some(&response_str), None, None)
            .await?;
        Ok(())
    }

    async fn persist_event_err(
        &self,
        attempt_id: &str,
        op: &str,
        request_str: &str,
        err: ah_cloud_adapter_proto::Error,
    ) -> Result<VmLifecycleError> {
        let code = error_code_str(&err.code);
        self.store
            .record_event(
                attempt_id,
                op,
                request_str,
                None,
                Some(code),
                Some(&err.message),
            )
            .await?;
        Ok(VmLifecycleError::Adapter {
            adapter_name: self.adapter.adapter_name().to_string(),
            op: op.to_string(),
            error: err,
        })
    }
}

fn request_with_attempt_tag(request: &Json, attempt_id: &str) -> Json {
    let mut request = request.clone();
    match &mut request {
        Json::Object(map) => {
            let tags = map.entry("tags").or_insert_with(|| Json::Object(serde_json::Map::new()));
            match tags {
                Json::Object(tags) => {
                    tags.insert(
                        AH_ATTEMPT_ID_TAG_KEY.to_string(),
                        Json::String(attempt_id.to_string()),
                    );
                }
                other => {
                    let mut replacement = serde_json::Map::new();
                    replacement.insert(
                        AH_ATTEMPT_ID_TAG_KEY.to_string(),
                        Json::String(attempt_id.to_string()),
                    );
                    *other = Json::Object(replacement);
                }
            }
        }
        _ => {
            let mut map = serde_json::Map::new();
            let mut tags = serde_json::Map::new();
            tags.insert(
                AH_ATTEMPT_ID_TAG_KEY.to_string(),
                Json::String(attempt_id.to_string()),
            );
            map.insert("tags".to_string(), Json::Object(tags));
            request = Json::Object(map);
        }
    }
    request
}

/// Best-effort lookup of `vm_id` in a `provision` response. Honours
/// both `{"vm_id": "..."}` (canonical) and `{"result": {"vm_id":
/// "..."}}` (top-level envelope).
fn extract_vm_id(value: &Json) -> Option<String> {
    if let Some(v) = value.get("vm_id").and_then(|v| v.as_str()) {
        return Some(v.to_string());
    }
    if let Some(v) = value.get("result").and_then(|r| r.get("vm_id")).and_then(|v| v.as_str()) {
        return Some(v.to_string());
    }
    None
}

/// Map [`ah_cloud_adapter_proto::ErrorCode`] back to its
/// `#[serde(rename_all = "snake_case")]` wire form so the database
/// stores the same canonical string operators see in adapter logs.
fn error_code_str(code: &ah_cloud_adapter_proto::ErrorCode) -> &'static str {
    use ah_cloud_adapter_proto::ErrorCode as E;
    match code {
        E::QuotaExceeded => "quota_exceeded",
        E::CapacityUnavailable => "capacity_unavailable",
        E::AuthFailed => "auth_failed",
        E::PermissionDenied => "permission_denied",
        E::NotFound => "not_found",
        E::Conflict => "conflict",
        E::Transient => "transient",
        E::Throttled => "throttled",
        E::NotSupported => "not_supported",
        E::NetworkKindUnsupported => "network_kind_unsupported",
        E::NotSupportedForExistingVm => "not_supported_for_existing_vm",
        E::LicenseAcceptanceRequired => "license_acceptance_required",
        E::ProtocolError => "protocol_error",
        E::ProtocolVersionUnsupported => "protocol_version_unsupported",
        E::BootstrapConsentRequired => "bootstrap_consent_required",
        E::AdapterMisconfigured => "adapter_misconfigured",
        E::InternalError => "internal_error",
    }
}
