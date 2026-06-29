// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! CV14 lifecycle-manager + reconciler integration tests.
//!
//! Every test uses a real SQLite in-memory database with the
//! CV14 schema applied via `apply_cv14_schema`, the real
//! serde JSON round-trip through the protocol error vocabulary,
//! and the in-process noop adapter so the assertions are
//! deterministic.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use serde_json::json;

use ah_cloud_adapter_proto::{Error as AdapterError, ErrorCode};
use ah_local_db::{VmAttemptState, VmLifecycleStore, open_in_memory_cv14_only};
use ah_vm::orchestrator::{
    ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmInfo, VmOrchestrator, VmState,
};
use ah_vm_lifecycle::{
    AH_ATTEMPT_ID_TAG_KEY, ReconciliationOutcome, VmAdapter, VmLifecycleManager,
    local_orchestrator::OrchestratorAdapter, noop::InProcessNoopAdapter, reconcile_orphans,
};

fn create_test_log(test_name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/test-logs/ah-vm-lifecycle");
    std::fs::create_dir_all(&dir).expect("create test log directory");
    let path = dir.join(format!(
        "{}-{}-{}.log",
        test_name,
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
    ));
    std::fs::write(&path, format!("test={test_name}\n")).expect("write test log");
    path
}

/// (1) The in-flight row exists BEFORE the adapter returns.
///
/// We install a `provision_gate` on the noop so its `provision`
/// awaits a oneshot. We launch the manager's `provision` call in a
/// task, then peek into the database from the test thread: the row
/// must already be present and in `in_flight` state. Only then do
/// we release the gate and let the adapter return.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn persistence_records_in_flight_before_call() {
    let pool = open_in_memory_cv14_only().await.unwrap();
    let adapter = Arc::new(InProcessNoopAdapter::new("noop"));

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    adapter.with_provision_gate(rx);

    let pool_for_task = pool.clone();
    let adapter_for_task = Arc::clone(&adapter);
    let provision = tokio::spawn(async move {
        let store = VmLifecycleStore::new(&pool_for_task);
        let manager = VmLifecycleManager::new(adapter_for_task.as_ref(), store);
        manager
            .provision(
                &json!({"tags": {AH_ATTEMPT_ID_TAG_KEY: "ignored"}}),
                Some("sess-x"),
            )
            .await
    });

    // Spin until the in-flight row appears (the adapter is paused
    // at the gate). The store-level write happens BEFORE the
    // adapter is invoked, so this must converge in <100 polls even
    // on a busy machine.
    let store = VmLifecycleStore::new(&pool);
    let mut observed = None;
    for _ in 0..200 {
        let rows = store.list_in_flight_attempts().await.unwrap();
        if let Some(r) = rows.into_iter().next() {
            observed = Some(r);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let row = observed.expect("in_flight row must exist while adapter is gated");
    assert_eq!(row.state, VmAttemptState::InFlight);
    assert_eq!(row.adapter_name, "noop");
    assert_eq!(row.session_id.as_deref(), Some("sess-x"));
    assert!(
        row.finished_at.is_none(),
        "finished_at must still be NULL while the call is in flight"
    );

    // Release the gate; the manager's provision call now finishes
    // and the row should transition to `success`.
    tx.send(()).unwrap();
    let (_attempt_id, response) = provision.await.unwrap().unwrap();
    assert!(response.get("vm_id").is_some());

    let row = store.get_attempt(&row.attempt_id).await.unwrap().unwrap();
    assert_eq!(row.state, VmAttemptState::Success);
    assert!(row.finished_at.is_some());
}

/// (2) Success → `state='success'` with response JSON.
#[tokio::test]
async fn persistence_records_success_after_call() {
    let pool = open_in_memory_cv14_only().await.unwrap();
    let adapter = InProcessNoopAdapter::new("noop");
    let store = VmLifecycleStore::new(&pool);
    let manager = VmLifecycleManager::new(&adapter, store);

    let (attempt_id, response) = manager
        .provision(
            &json!({"image_ref": {"kind": "concrete", "id": "ami-noop"}}),
            None,
        )
        .await
        .unwrap();

    let store = VmLifecycleStore::new(&pool);
    let row = store.get_attempt(&attempt_id).await.unwrap().unwrap();
    assert_eq!(row.state, VmAttemptState::Success);
    let stored_response: serde_json::Value =
        serde_json::from_str(&row.response_json.unwrap()).unwrap();
    assert_eq!(stored_response, response);
    assert_eq!(
        row.vm_id.as_deref(),
        response.get("vm_id").and_then(|v| v.as_str())
    );

    let events = store.list_events_for_attempt(&attempt_id).await.unwrap();
    assert_eq!(events.len(), 1, "exactly one provision event recorded");
    assert_eq!(events[0].op, "provision");
    assert!(events[0].error_code.is_none());
}

#[tokio::test]
async fn manager_injects_attempt_tag_for_crash_reconciliation() {
    let _log = create_test_log("manager-injects-attempt-tag-for-crash-reconciliation");
    let pool = open_in_memory_cv14_only().await.unwrap();
    let adapter = InProcessNoopAdapter::new("noop");
    let store = VmLifecycleStore::new(&pool);
    let manager = VmLifecycleManager::new(&adapter, store);

    let (attempt_id, response) = manager
        .provision(
            &json!({"image_ref": {"kind": "concrete", "id": "ami-noop"}}),
            None,
        )
        .await
        .unwrap();

    let calls = adapter.calls();
    let provision_request = calls
        .iter()
        .find(|call| call.op == "provision")
        .expect("adapter provision call recorded")
        .request
        .clone();
    let propagated_attempt = provision_request
        .get("tags")
        .and_then(|tags| tags.get(AH_ATTEMPT_ID_TAG_KEY))
        .and_then(|value| value.as_str());

    assert_eq!(
        propagated_attempt,
        Some(attempt_id.as_str()),
        "manager must stamp the persisted attempt id into the adapter request so orphan reconciliation can find crash-created VMs"
    );
    let expected_vm_id = format!("noop-vm-{attempt_id}");
    assert_eq!(
        response.get("vm_id").and_then(|value| value.as_str()),
        Some(expected_vm_id.as_str()),
        "noop adapter derives its VM id from the propagated attempt tag"
    );
}

/// (3) Failure → `state='failed'` with canonical CV13 error code.
#[tokio::test]
async fn persistence_records_failure() {
    let pool = open_in_memory_cv14_only().await.unwrap();
    let adapter = InProcessNoopAdapter::new("noop");
    adapter.set_behaviour(ah_vm_lifecycle::noop::NoopBehaviour {
        fail_provision_with: Some(AdapterError {
            code: ErrorCode::QuotaExceeded,
            message: "no vCPUs in eu-west-1".into(),
            permanent: false,
            retry_hint_ms: Some(5_000),
            details: None,
        }),
        ..Default::default()
    });

    let store = VmLifecycleStore::new(&pool);
    let manager = VmLifecycleManager::new(&adapter, store);

    let err = manager
        .provision(&json!({"size_class": "small"}), Some("sess-fail"))
        .await
        .unwrap_err();
    match err {
        ah_vm_lifecycle::VmLifecycleError::Adapter { op, error, .. } => {
            assert_eq!(op, "provision");
            assert_eq!(error.code, ErrorCode::QuotaExceeded);
        }
        other => panic!("expected Adapter error, got {other:?}"),
    }

    let store = VmLifecycleStore::new(&pool);
    let rows = store.list_in_flight_attempts().await.unwrap();
    assert!(rows.is_empty(), "failed attempts are not in_flight");
    // Look up by querying everything in the table (no listing API
    // for failed rows since the manager owns the attempt id — we
    // re-derive it from the event log).
    let any = sqlx::query(
        "SELECT attempt_id, state, error_code, error_message FROM vm_provisioning_attempts LIMIT 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    use sqlx::Row;
    let state: String = any.try_get("state").unwrap();
    let code: String = any.try_get("error_code").unwrap();
    let message: String = any.try_get("error_message").unwrap();
    assert_eq!(state, "failed");
    assert_eq!(code, "quota_exceeded");
    assert!(message.contains("no vCPUs"));
}

/// (4) Reconciliation destroys an orphan VM left in `in_flight`
/// after a crash. We hand-insert the `in_flight` row (simulating
/// the post-step-1 / pre-step-3 crash), seed the noop's
/// `list_by_tag` to return a matching VM, and verify
/// `reconcile_orphans` calls `destroy` and updates the row.
#[tokio::test]
async fn reconciliation_destroys_orphan_after_crash() {
    let pool = open_in_memory_cv14_only().await.unwrap();
    let store = VmLifecycleStore::new(&pool);

    // Insert the row as the manager would: in_flight + request_json,
    // but with no finished_at (simulating the crash).
    let attempt_id = store
        .record_provisioning_attempt_started("noop", Some("sess-orphan"), "{}")
        .await
        .unwrap();

    // Configure the noop to report a VM tagged with our attempt id.
    let adapter = InProcessNoopAdapter::new("noop");
    let mut listings = std::collections::BTreeMap::new();
    listings.insert(attempt_id.clone(), vec!["orphan-vm-id-42".to_string()]);
    adapter.set_behaviour(ah_vm_lifecycle::noop::NoopBehaviour {
        seeded_listings: listings,
        ..Default::default()
    });

    let mut adapters: HashMap<String, &dyn VmAdapter> = HashMap::new();
    adapters.insert("noop".to_string(), &adapter);
    let report = reconcile_orphans(&store, &adapters).await.unwrap();

    assert_eq!(report.entries.len(), 1);
    match &report.entries[0].outcome {
        ReconciliationOutcome::Orphan { destroyed_vm_ids } => {
            assert_eq!(destroyed_vm_ids, &vec!["orphan-vm-id-42".to_string()]);
        }
        other => panic!("expected Orphan outcome, got {other:?}"),
    }
    assert_eq!(adapter.destroyed(), vec!["orphan-vm-id-42".to_string()]);

    let row = store.get_attempt(&attempt_id).await.unwrap().unwrap();
    assert_eq!(row.state, VmAttemptState::ReconciledOrphan);
    assert!(row.reconciled_at.is_some());

    // The reconciler also logs a `reconcile` event.
    let events = store.list_events_for_attempt(&attempt_id).await.unwrap();
    assert!(
        events.iter().any(|e| e.op == "reconcile"),
        "reconciler must append an event"
    );
}

/// (5) Reconciliation marks `no_op` when the cloud is clean.
#[tokio::test]
async fn reconciliation_marks_no_op_when_cloud_clean() {
    let pool = open_in_memory_cv14_only().await.unwrap();
    let store = VmLifecycleStore::new(&pool);

    let attempt_id = store.record_provisioning_attempt_started("noop", None, "{}").await.unwrap();

    // Noop's `list_by_tag` returns empty by default.
    let adapter = InProcessNoopAdapter::new("noop");
    let mut adapters: HashMap<String, &dyn VmAdapter> = HashMap::new();
    adapters.insert("noop".to_string(), &adapter);
    let report = reconcile_orphans(&store, &adapters).await.unwrap();

    assert_eq!(report.entries.len(), 1);
    assert!(matches!(
        report.entries[0].outcome,
        ReconciliationOutcome::NoOp
    ));
    assert!(adapter.destroyed().is_empty());

    let row = store.get_attempt(&attempt_id).await.unwrap().unwrap();
    assert_eq!(row.state, VmAttemptState::ReconciledNoOp);
}

#[tokio::test]
async fn reconciliation_destroy_failure_audit_event_escapes_vm_id() {
    let _log = create_test_log("reconciliation-destroy-failure-audit-event-escapes-vm-id");
    let pool = open_in_memory_cv14_only().await.unwrap();
    let store = VmLifecycleStore::new(&pool);
    let attempt_id = store
        .record_provisioning_attempt_started("noop", Some("sess-audit"), "{}")
        .await
        .unwrap();
    let hostile_vm_id = "vm-42\",\"action\":\"forged\",\"extra\":\"";

    let adapter = InProcessNoopAdapter::new("noop");
    let mut listings = std::collections::BTreeMap::new();
    listings.insert(attempt_id.clone(), vec![hostile_vm_id.to_string()]);
    adapter.set_behaviour(ah_vm_lifecycle::noop::NoopBehaviour {
        seeded_listings: listings,
        fail_destroy: true,
        ..Default::default()
    });

    let mut adapters: HashMap<String, &dyn VmAdapter> = HashMap::new();
    adapters.insert("noop".to_string(), &adapter);
    let report = reconcile_orphans(&store, &adapters).await.unwrap();
    assert!(matches!(
        report.entries[0].outcome,
        ReconciliationOutcome::AdapterError { op: "destroy", .. }
    ));

    let events = store.list_events_for_attempt(&attempt_id).await.unwrap();
    let event = events
        .iter()
        .find(|event| event.op == "reconcile")
        .expect("failed destroy must append a reconcile audit event");
    let request: serde_json::Value =
        serde_json::from_str(&event.request_json).expect("audit request_json must parse");
    assert_eq!(
        request,
        json!({
            "vm_id": hostile_vm_id,
            "action": "destroy",
        }),
        "adapter-controlled VM ids must be escaped instead of corrupting the lifecycle audit JSON"
    );
}

/// (6) Local backend wrapped by the manager persists like a cloud
/// adapter. Uses a mock `VmOrchestrator` so the test stays hermetic
/// on every platform (no Tart/Lima dependency).
#[tokio::test]
async fn local_backend_wrapped_by_manager_persists_too() {
    let pool = open_in_memory_cv14_only().await.unwrap();
    let orch = Arc::new(MockOrchestrator::default());
    let adapter = OrchestratorAdapter::new(orch.clone(), "tart");

    let store = VmLifecycleStore::new(&pool);
    let manager = VmLifecycleManager::new(&adapter, store);

    let request = json!({
        "image": "ubuntu:24.04",
    });
    let (attempt_id, response) = manager.provision(&request, Some("sess-local")).await.unwrap();
    assert!(response.get("vm_id").is_some());

    let store = VmLifecycleStore::new(&pool);
    let row = store.get_attempt(&attempt_id).await.unwrap().unwrap();
    assert_eq!(row.adapter_name, "tart");
    assert_eq!(row.state, VmAttemptState::Success);
    assert_eq!(row.session_id.as_deref(), Some("sess-local"));

    // The mock orchestrator records its create_vm + start_vm calls;
    // confirm both happened.
    let calls = orch.calls();
    assert!(calls.iter().any(|c| c == "create_vm"));
    assert!(calls.iter().any(|c| c == "start_vm"));
    let created = orch.list_vms().unwrap();
    assert!(
        created
            .iter()
            .any(|vm| vm.name == OrchestratorAdapter::vm_name_for_attempt(&attempt_id)),
        "local orchestrator adapter must derive the VM name from the manager-injected attempt tag"
    );

    // Confirm reconciliation can find an orphan local VM. We hand-
    // insert a second in_flight row, register the VM in the mock's
    // list_vms output, run the reconciler, and assert that
    // delete_vm got called.
    let orphan_attempt =
        store.record_provisioning_attempt_started("tart", None, "{}").await.unwrap();
    let orphan_name = OrchestratorAdapter::vm_name_for_attempt(&orphan_attempt);
    orch.seed_vm(VmInfo {
        id: "tart-orphan-id".to_string(),
        name: orphan_name,
        state: VmState::Running,
        arch: None,
        os: None,
        ssh_endpoint: None,
    });

    let mut adapters: HashMap<String, &dyn VmAdapter> = HashMap::new();
    adapters.insert("tart".to_string(), &adapter);
    let report = reconcile_orphans(&store, &adapters).await.unwrap();
    assert!(report.orphan_count() >= 1);
    assert!(orch.calls().iter().any(|c| c == "delete_vm"));

    let row = store.get_attempt(&orphan_attempt).await.unwrap().unwrap();
    assert_eq!(row.state, VmAttemptState::ReconciledOrphan);
}

// =========================================================================
// MockOrchestrator — a deterministic in-process VmOrchestrator used by the
// `local_backend_wrapped_by_manager_persists_too` test. The implementation
// is intentionally minimal: it records every method invocation by name
// and lets the test seed VMs that `list_vms` should return.
// =========================================================================

#[derive(Default)]
struct MockOrchestrator {
    /// Sequence of VM ids handed out by `create_vm`.
    next_id: Mutex<u64>,
    /// VMs visible to `list_vms` / `get_vm`.
    vms: Mutex<Vec<VmInfo>>,
    /// Append-only log of method names (in invocation order).
    calls: Mutex<Vec<String>>,
}

impl MockOrchestrator {
    fn record(&self, name: &str) {
        self.calls.lock().unwrap().push(name.to_string());
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    fn seed_vm(&self, info: VmInfo) {
        self.vms.lock().unwrap().push(info);
    }
}

impl VmOrchestrator for MockOrchestrator {
    fn id(&self) -> &'static str {
        "mock"
    }
    fn name(&self) -> &'static str {
        "Mock"
    }
    fn supported_platforms(&self) -> &'static [&'static str] {
        &["macos", "linux", "windows"]
    }
    fn is_available(&self) -> bool {
        true
    }
    fn list_images(&self) -> Result<Vec<String>, VmError> {
        Ok(vec!["ubuntu:24.04".into()])
    }
    fn create_vm(&self, opts: &VmCreateOptions) -> Result<String, VmError> {
        self.record("create_vm");
        let mut n = self.next_id.lock().unwrap();
        *n += 1;
        let id = format!("mock-vm-{n}");
        self.vms.lock().unwrap().push(VmInfo {
            id: id.clone(),
            name: opts.name.unwrap_or("anon").to_string(),
            state: VmState::Stopped,
            arch: None,
            os: None,
            ssh_endpoint: None,
        });
        Ok(id)
    }
    fn start_vm(&self, vm: &String) -> Result<(), VmError> {
        self.record("start_vm");
        for info in self.vms.lock().unwrap().iter_mut() {
            if &info.id == vm {
                info.state = VmState::Running;
                return Ok(());
            }
        }
        Err(VmError::NotFound(vm.clone()))
    }
    fn stop_vm(&self, _vm: &String, _force: bool) -> Result<(), VmError> {
        self.record("stop_vm");
        Ok(())
    }
    fn delete_vm(&self, vm: &String, _force: bool) -> Result<(), VmError> {
        self.record("delete_vm");
        let mut vms = self.vms.lock().unwrap();
        vms.retain(|info| info.id != *vm);
        Ok(())
    }
    fn get_vm(&self, vm: &String) -> Result<VmInfo, VmError> {
        self.record("get_vm");
        self.vms
            .lock()
            .unwrap()
            .iter()
            .find(|info| &info.id == vm)
            .cloned()
            .ok_or_else(|| VmError::NotFound(vm.clone()))
    }
    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.record("list_vms");
        Ok(self.vms.lock().unwrap().clone())
    }
    fn exec(
        &self,
        _vm: &String,
        _cmd: &[&str],
        _opts: &ExecOptions,
    ) -> Result<ExecResult, VmError> {
        self.record("exec");
        Ok(ExecResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        })
    }
    fn copy_to_vm(&self, _vm: &String, _h: &std::path::Path, _g: &str) -> Result<(), VmError> {
        self.record("copy_to_vm");
        Ok(())
    }
    fn copy_from_vm(&self, _vm: &String, _g: &str, _h: &std::path::Path) -> Result<(), VmError> {
        self.record("copy_from_vm");
        Ok(())
    }
    fn ssh_endpoint(&self, _vm: &String) -> Result<SshEndpoint, VmError> {
        self.record("ssh_endpoint");
        Err(VmError::NotAvailable("mock"))
    }
}
