// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Mock VM orchestrator for unit and integration testing.
//!
//! [`MockVmOrchestrator`] simulates VM lifecycle operations entirely in memory
//! without any actual hypervisor or VM backend. It implements the
//! [`VmOrchestrator`] trait and provides:
//!
//! - **In-memory VM lifecycle**: create, start, stop, and delete VMs with
//!   proper state transitions and validation.
//! - **Configurable exec responses**: push pre-configured [`ExecResult`]
//!   values that are returned in FIFO order by [`VmOrchestrator::exec`].
//! - **Method call tracking**: every trait method invocation is recorded as a
//!   [`MethodCall`], enabling test assertions on call order, arguments, and
//!   frequency.
//! - **In-memory snapshot support**: snapshots are stored as named references
//!   to VM state, supporting create/restore/list operations.
//!
//! # Thread safety
//!
//! All mutable state is protected by [`std::sync::Mutex`] behind [`Arc`],
//! making the mock `Send + Sync` as required by the trait. The synchronous
//! `Mutex` is used intentionally because the [`VmOrchestrator`] trait is
//! synchronous.
//!
//! # Example
//!
//! ```rust
//! use ah_vm::mock::MockVmOrchestrator;
//! use ah_vm::{VmOrchestrator, VmCreateOptions, VmState, ExecOptions, ExecResult};
//!
//! let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");
//!
//! let vm_id = mock.create_vm(&VmCreateOptions {
//!     name: Some("test-vm"),
//!     image: "ubuntu:22.04",
//!     cpus: None, memory_mb: None, disk_gb: None,
//!     mounts: vec![], ssh_user: None, cloud_init: None,
//! }).unwrap();
//!
//! mock.start_vm(&vm_id).unwrap();
//!
//! // Configure a custom exec response.
//! mock.push_exec_response(ExecResult {
//!     exit_code: 0,
//!     stdout: b"hello\n".to_vec(),
//!     stderr: vec![],
//! });
//!
//! let result = mock.exec(&vm_id, &["echo", "hello"], &ExecOptions::default()).unwrap();
//! assert_eq!(result.stdout, b"hello\n");
//!
//! // Verify recorded method calls.
//! assert!(mock.calls_for("exec").len() == 1);
//! ```

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::{
    BootstrapCarrierPolicy, ExecOptions, ExecResult, SshEndpoint, VmCreateOptions, VmError, VmId,
    VmImageSize, VmImageStoreReconcileOptions, VmImageStoreReconcileReport, VmInfo, VmOrchestrator,
    VmState,
};

// ---------------------------------------------------------------------------
// Supporting types
// ---------------------------------------------------------------------------

/// A mock VM stored in memory.
///
/// Tracks the VM's metadata ([`VmInfo`]) and any named snapshots taken for
/// this VM.
struct MockVm {
    /// Current VM metadata and state.
    info: VmInfo,
    /// Image used to create this VM.
    image: String,
    /// Caller-provided cloud-init user-data, captured for deterministic tests.
    cloud_init_user_data: Option<String>,
    /// Named snapshots stored for this VM, keyed by snapshot name.
    /// The value is the snapshot identifier string returned to callers.
    snapshots: HashMap<String, String>,
}

#[derive(Clone)]
enum MockVmImageLookup {
    Unknown,
    Error(String),
}

type MockDiagnosticFiles = Vec<(String, Vec<u8>)>;

/// Record of a single method invocation on [`MockVmOrchestrator`].
///
/// Tests can inspect these records (via [`MockVmOrchestrator::calls`] or
/// [`MockVmOrchestrator::calls_for`]) to assert that the correct methods
/// were called with the expected arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MethodCall {
    /// The name of the method that was called (e.g., `"create_vm"`,
    /// `"start_vm"`, `"exec"`).
    pub method: String,

    /// Stringified arguments passed to the method. The exact format depends
    /// on the method; typically VM IDs, command strings, and option summaries
    /// are included.
    pub args: Vec<String>,
}

// ---------------------------------------------------------------------------
// MockVmOrchestrator
// ---------------------------------------------------------------------------

/// Mock VM orchestrator for unit testing.
///
/// Simulates VM lifecycle entirely in memory without any actual hypervisor.
/// Method calls are recorded for assertion in tests, and exec responses can
/// be pre-configured to return specific results.
///
/// See the [module-level documentation](self) for usage examples.
pub struct MockVmOrchestrator {
    /// Stable backend identifier returned by [`VmOrchestrator::id`].
    id: &'static str,
    /// VMs stored in memory, keyed by [`VmId`].
    vms: Arc<Mutex<HashMap<VmId, MockVm>>>,
    /// Available images that can be used with [`VmOrchestrator::create_vm`].
    images: Arc<Mutex<Vec<String>>>,
    /// SC22 C1d: per-image creation timestamps. Populated by
    /// [`MockVmOrchestrator::with_image_at`] (preferred for unit tests
    /// that exercise `ah vm gc --older-than`); falls back to the
    /// orchestrator's birth-time for images added via the cheaper
    /// [`MockVmOrchestrator::with_image`] helper.
    image_created_at: Arc<Mutex<HashMap<String, chrono::DateTime<chrono::Utc>>>>,
    /// Provider-reported image sizes.
    image_sizes: Arc<Mutex<HashMap<String, VmImageSize>>>,
    /// Backend-owned stale image-store artifacts returned by reconciliation.
    image_store_residue: Arc<Mutex<Vec<PathBuf>>>,
    /// Backend-owned artifacts whose reconciliation should report a failure.
    image_store_reconcile_failures: Arc<Mutex<Vec<crate::VmImageStoreReconcileFailure>>>,
    /// Recorded method calls, in chronological order.
    calls: Arc<Mutex<Vec<MethodCall>>>,
    /// Pre-configured exec responses, consumed in FIFO order.
    exec_responses: Arc<Mutex<Vec<ExecResult>>>,
    /// Optional start failure injected by tests.
    start_error: Arc<Mutex<Option<String>>>,
    /// Optional VM inventory failure injected by tests.
    list_vms_error: Arc<Mutex<Option<String>>>,
    /// Optional image inventory failure injected by tests.
    list_images_error: Arc<Mutex<Option<String>>>,
    /// Per-image existence probe failures injected by tests.
    image_exists_errors: Arc<Mutex<HashMap<String, String>>>,
    /// Per-image existence results consumed in FIFO order by race tests.
    image_exists_results: Arc<Mutex<HashMap<String, VecDeque<bool>>>>,
    /// Per-VM image lookup behavior injected by tests.
    vm_image_lookups: Arc<Mutex<HashMap<VmId, MockVmImageLookup>>>,
    /// Per-VM deletion failures injected by tests.
    delete_vm_errors: Arc<Mutex<HashMap<VmId, String>>>,
    /// Per-image deletion failures injected by tests.
    delete_image_errors: Arc<Mutex<HashMap<String, String>>>,
    /// Optional diagnostic files copied by [`VmOrchestrator::collect_diagnostics`].
    diagnostic_files: Arc<Mutex<MockDiagnosticFiles>>,
    /// Whether atomic import replacement is available for this mock backend.
    import_replacement_supported: bool,
    /// Whether replacement publishes successfully but directory durability
    /// reporting fails after publication.
    import_replacement_durability_failure: bool,
    /// Monotonic counter for generating unique VM IDs.
    next_id: AtomicU64,
    /// Monotonic counter for generating unique snapshot IDs.
    next_snapshot_id: AtomicU64,
    /// Base SSH port for generated SSH endpoints. Each VM gets a unique port
    /// by adding its numeric ID to this base.
    ssh_base_port: u16,
}

impl MockVmOrchestrator {
    /// Create a new mock orchestrator with no images and no VMs.
    pub fn new() -> Self {
        Self {
            id: "mock",
            vms: Arc::new(Mutex::new(HashMap::new())),
            images: Arc::new(Mutex::new(Vec::new())),
            image_created_at: Arc::new(Mutex::new(HashMap::new())),
            image_sizes: Arc::new(Mutex::new(HashMap::new())),
            image_store_residue: Arc::new(Mutex::new(Vec::new())),
            image_store_reconcile_failures: Arc::new(Mutex::new(Vec::new())),
            calls: Arc::new(Mutex::new(Vec::new())),
            exec_responses: Arc::new(Mutex::new(Vec::new())),
            start_error: Arc::new(Mutex::new(None)),
            list_vms_error: Arc::new(Mutex::new(None)),
            list_images_error: Arc::new(Mutex::new(None)),
            image_exists_errors: Arc::new(Mutex::new(HashMap::new())),
            image_exists_results: Arc::new(Mutex::new(HashMap::new())),
            vm_image_lookups: Arc::new(Mutex::new(HashMap::new())),
            delete_vm_errors: Arc::new(Mutex::new(HashMap::new())),
            delete_image_errors: Arc::new(Mutex::new(HashMap::new())),
            diagnostic_files: Arc::new(Mutex::new(Vec::new())),
            import_replacement_supported: true,
            import_replacement_durability_failure: false,
            next_id: AtomicU64::new(1),
            next_snapshot_id: AtomicU64::new(1),
            ssh_base_port: 2200,
        }
    }

    /// Use a specific static backend identifier for provider-scoping tests.
    pub fn with_id(mut self, id: &'static str) -> Self {
        self.id = id;
        self
    }

    /// Add an image to the available images list (builder pattern).
    ///
    /// Images added here will be returned by [`VmOrchestrator::list_images`]
    /// and accepted by [`VmOrchestrator::create_vm`]. The image's
    /// creation timestamp is set to `Utc::now()`. Use
    /// [`Self::with_image_at`] when a unit test needs to control the
    /// timestamp (e.g. `ah vm gc --older-than 7d`).
    pub fn with_image(self, image: &str) -> Self {
        self.images.lock().expect("lock poisoned").push(image.to_owned());
        self.image_created_at
            .lock()
            .expect("lock poisoned")
            .insert(image.to_owned(), chrono::Utc::now());
        self.image_sizes.lock().expect("lock poisoned").insert(
            image.to_owned(),
            VmImageSize {
                actual_bytes: Some(1024),
                logical_bytes: Some(1024),
            },
        );
        self
    }

    /// SC22 C1d: add an image with a controllable creation timestamp.
    /// Used by `ah vm gc --older-than` unit tests so the deletion
    /// decision is deterministic.
    pub fn with_image_at(self, image: &str, created_at: chrono::DateTime<chrono::Utc>) -> Self {
        self.images.lock().expect("lock poisoned").push(image.to_owned());
        self.image_created_at
            .lock()
            .expect("lock poisoned")
            .insert(image.to_owned(), created_at);
        self.image_sizes.lock().expect("lock poisoned").insert(
            image.to_owned(),
            VmImageSize {
                actual_bytes: Some(1024),
                logical_bytes: Some(1024),
            },
        );
        self
    }

    /// Add an image with controllable size metadata.
    pub fn with_image_size(self, image: &str, size: VmImageSize) -> Self {
        self.images.lock().expect("lock poisoned").push(image.to_owned());
        self.image_created_at
            .lock()
            .expect("lock poisoned")
            .insert(image.to_owned(), chrono::Utc::now());
        self.image_sizes.lock().expect("lock poisoned").insert(image.to_owned(), size);
        self
    }

    /// Add a stale backend-owned image-store artifact for reconciliation tests.
    pub fn with_image_store_residue(self, path: impl Into<PathBuf>) -> Self {
        self.image_store_residue.lock().expect("lock poisoned").push(path.into());
        self
    }

    /// Add a backend-owned artifact reconciliation failure for GC tests.
    pub fn with_image_store_reconcile_failure(
        self,
        path: impl Into<PathBuf>,
        error: impl Into<String>,
    ) -> Self {
        self.image_store_reconcile_failures.lock().expect("lock poisoned").push(
            crate::VmImageStoreReconcileFailure {
                path: path.into(),
                error: error.into(),
            },
        );
        self
    }

    /// Push an exec response to the FIFO queue.
    ///
    /// The next call to [`VmOrchestrator::exec`] on a running VM will return
    /// this result. When the queue is empty, exec returns a default success
    /// response (exit code 0, empty stdout/stderr).
    pub fn push_exec_response(&self, result: ExecResult) {
        self.exec_responses.lock().expect("lock poisoned").push(result);
    }

    /// Configure [`VmOrchestrator::start_vm`] to fail with the given message.
    pub fn with_start_error(self, message: &str) -> Self {
        *self.start_error.lock().expect("lock poisoned") = Some(message.to_owned());
        self
    }

    /// Configure VM inventory lookup to fail with the given message.
    pub fn set_list_vms_error(&self, message: &str) {
        *self.list_vms_error.lock().expect("lock poisoned") = Some(message.to_owned());
    }

    /// Configure image inventory lookup to fail with the given message.
    pub fn set_list_images_error(&self, message: &str) {
        *self.list_images_error.lock().expect("lock poisoned") = Some(message.to_owned());
    }

    /// Configure a provider-native image existence probe to fail.
    pub fn set_image_exists_error(&self, image: &str, message: &str) {
        self.image_exists_errors
            .lock()
            .expect("lock poisoned")
            .insert(image.to_owned(), message.to_owned());
    }

    /// Configure deterministic provider-existence results for successive
    /// probes of one image. Once exhausted, probes use the image inventory.
    pub fn set_image_exists_results(&self, image: &str, results: impl IntoIterator<Item = bool>) {
        self.image_exists_results
            .lock()
            .expect("lock poisoned")
            .insert(image.to_owned(), results.into_iter().collect());
    }

    /// Set a VM's lifecycle state directly for state-sensitive tests.
    pub fn set_vm_state(&self, vm: &VmId, state: VmState) -> Result<(), VmError> {
        self.with_vm(vm, |mock_vm| {
            mock_vm.info.state = state;
            Ok(())
        })
    }

    /// Configure a VM image lookup to return no image metadata.
    pub fn set_vm_image_unknown(&self, vm: &VmId) -> Result<(), VmError> {
        self.with_vm(vm, |_| Ok(()))?;
        self.vm_image_lookups
            .lock()
            .expect("lock poisoned")
            .insert(vm.clone(), MockVmImageLookup::Unknown);
        Ok(())
    }

    /// Configure a VM image lookup to fail with the given message.
    pub fn set_vm_image_error(&self, vm: &VmId, message: &str) -> Result<(), VmError> {
        self.with_vm(vm, |_| Ok(()))?;
        self.vm_image_lookups
            .lock()
            .expect("lock poisoned")
            .insert(vm.clone(), MockVmImageLookup::Error(message.to_owned()));
        Ok(())
    }

    /// Configure deletion of a VM to fail with the given message.
    pub fn set_delete_vm_error(&self, vm: &VmId, message: &str) -> Result<(), VmError> {
        self.with_vm(vm, |_| Ok(()))?;
        self.delete_vm_errors
            .lock()
            .expect("lock poisoned")
            .insert(vm.clone(), message.to_owned());
        Ok(())
    }

    /// Configure deletion of an existing image to fail with the given message.
    pub fn set_delete_image_error(&self, image: &str, message: &str) -> Result<(), VmError> {
        if !self.images.lock().expect("lock poisoned").iter().any(|entry| entry == image) {
            return Err(VmError::NotFound(image.to_owned()));
        }
        self.delete_image_errors
            .lock()
            .expect("lock poisoned")
            .insert(image.to_owned(), message.to_owned());
        Ok(())
    }

    /// Add a file that [`VmOrchestrator::collect_diagnostics`] should copy.
    pub fn with_diagnostic_file(self, name: &str, contents: &[u8]) -> Self {
        self.diagnostic_files
            .lock()
            .expect("lock poisoned")
            .push((name.to_owned(), contents.to_vec()));
        self
    }

    /// Configure whether the mock supports atomic image replacement.
    pub fn with_import_replacement_supported(mut self, supported: bool) -> Self {
        self.import_replacement_supported = supported;
        self
    }

    /// Inject a failure after an atomic image replacement is published.
    pub fn with_import_replacement_durability_failure(mut self, enabled: bool) -> Self {
        self.import_replacement_durability_failure = enabled;
        self
    }

    /// Get a clone of all recorded method calls, in chronological order.
    pub fn calls(&self) -> Vec<MethodCall> {
        self.calls.lock().expect("lock poisoned").clone()
    }

    /// Get recorded method calls filtered by method name.
    pub fn calls_for(&self, method: &str) -> Vec<MethodCall> {
        self.calls
            .lock()
            .expect("lock poisoned")
            .iter()
            .filter(|c| c.method == method)
            .cloned()
            .collect()
    }

    /// Clear all recorded method calls.
    pub fn clear_calls(&self) {
        self.calls.lock().expect("lock poisoned").clear();
    }

    /// Get the number of VMs currently managed by this mock orchestrator.
    pub fn vm_count(&self) -> usize {
        self.vms.lock().expect("lock poisoned").len()
    }

    /// Return the caller-provided cloud-init user-data captured at VM creation.
    ///
    /// The mock stores this separately from method-call logs because user-data
    /// can contain bootstrap material. Tests that need to inspect it can do so
    /// explicitly without flooding normal call-output assertions.
    pub fn cloud_init_user_data_for_vm(&self, vm: &VmId) -> Option<String> {
        self.vms
            .lock()
            .expect("lock poisoned")
            .get(vm)
            .and_then(|mock_vm| mock_vm.cloud_init_user_data.clone())
    }

    /// Record a method call with the given name and arguments.
    fn record(&self, method: &str, args: Vec<String>) {
        self.calls.lock().expect("lock poisoned").push(MethodCall {
            method: method.to_owned(),
            args,
        });
    }

    fn record_import_metadata(&self, alias: &str) {
        self.image_created_at
            .lock()
            .expect("lock poisoned")
            .insert(alias.to_owned(), chrono::Utc::now());
        self.image_sizes.lock().expect("lock poisoned").insert(
            alias.to_owned(),
            VmImageSize {
                actual_bytes: Some(1024),
                logical_bytes: Some(1024),
            },
        );
    }

    /// Generate the next unique VM ID (e.g., `"mock-vm-1"`, `"mock-vm-2"`).
    fn next_vm_id(&self) -> VmId {
        let n = self.next_id.fetch_add(1, Ordering::Relaxed);
        format!("mock-vm-{n}")
    }

    /// Generate the next unique snapshot ID (e.g., `"mock-snap-1"`).
    fn next_snap_id(&self) -> String {
        let n = self.next_snapshot_id.fetch_add(1, Ordering::Relaxed);
        format!("mock-snap-{n}")
    }

    /// Require that a VM exists and return a mutable reference to it via a
    /// closure. This avoids holding the lock across the entire method body.
    ///
    /// Returns [`VmError::NotFound`] if the VM does not exist.
    fn with_vm<F, R>(&self, vm: &VmId, f: F) -> Result<R, VmError>
    where
        F: FnOnce(&mut MockVm) -> Result<R, VmError>,
    {
        let mut vms = self.vms.lock().expect("lock poisoned");
        let mock_vm = vms.get_mut(vm).ok_or_else(|| VmError::NotFound(vm.clone()))?;
        f(mock_vm)
    }

    /// Require that a VM exists and is in the [`VmState::Running`] state.
    ///
    /// Returns [`VmError::NotFound`] if the VM does not exist, or
    /// [`VmError::OperationFailed`] if the VM is not running.
    fn require_running(&self, vm: &VmId) -> Result<(), VmError> {
        self.with_vm(vm, |mock_vm| {
            if mock_vm.info.state != VmState::Running {
                return Err(VmError::OperationFailed(format!(
                    "VM {vm} is not running (state: {})",
                    mock_vm.info.state
                )));
            }
            Ok(())
        })
    }
}

impl Default for MockVmOrchestrator {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// VmOrchestrator implementation
// ---------------------------------------------------------------------------

impl VmOrchestrator for MockVmOrchestrator {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        "Mock VM Orchestrator"
    }

    fn supported_platforms(&self) -> &'static [&'static str] {
        &["linux", "macos", "windows"]
    }

    fn is_available(&self) -> bool {
        true
    }

    fn list_images(&self) -> Result<Vec<String>, VmError> {
        self.record("list_images", vec![]);
        if let Some(message) = self.list_images_error.lock().expect("lock poisoned").clone() {
            return Err(VmError::OperationFailed(message));
        }
        Ok(self.images.lock().expect("lock poisoned").clone())
    }

    fn image_exists(&self, image: &str) -> Result<bool, VmError> {
        self.record("image_exists", vec![image.to_owned()]);
        if let Some(message) =
            self.image_exists_errors.lock().expect("lock poisoned").get(image).cloned()
        {
            return Err(VmError::OperationFailed(message));
        }
        if let Some(result) = self
            .image_exists_results
            .lock()
            .expect("lock poisoned")
            .get_mut(image)
            .and_then(VecDeque::pop_front)
        {
            return Ok(result);
        }
        self.list_images().map(|images| images.iter().any(|entry| entry == image))
    }

    fn import_image(&self, source: &std::path::Path, alias: &str) -> Result<String, VmError> {
        self.record(
            "import_image",
            vec![
                format!("source={}", source.display()),
                format!("alias={alias}"),
            ],
        );
        let mut images = self.images.lock().expect("lock poisoned");
        if images.iter().any(|image| image == alias) {
            return Err(VmError::AlreadyExists(alias.to_owned()));
        }
        images.push(alias.to_owned());
        drop(images);
        self.record_import_metadata(alias);
        Ok(alias.to_owned())
    }

    fn import_image_replacing(
        &self,
        source: &std::path::Path,
        alias: &str,
    ) -> Result<String, VmError> {
        self.record(
            "import_image_replacing",
            vec![
                format!("source={}", source.display()),
                format!("alias={alias}"),
            ],
        );
        if !self.import_replacement_supported {
            return Err(VmError::NotAvailable(self.id()));
        }
        let mut images = self.images.lock().expect("lock poisoned");
        if !images.iter().any(|image| image == alias) {
            images.push(alias.to_owned());
        }
        drop(images);
        self.record_import_metadata(alias);
        if self.import_replacement_durability_failure {
            return Err(VmError::publication_durability_unknown(
                PathBuf::from(format!("mock-images/{alias}")),
                std::io::Error::other("synthetic parent directory sync failure"),
            ));
        }
        Ok(alias.to_owned())
    }

    fn delete_image(&self, image: &str) -> Result<(), VmError> {
        self.record("delete_image", vec![image.to_owned()]);
        if let Some(message) =
            self.delete_image_errors.lock().expect("lock poisoned").get(image).cloned()
        {
            return Err(VmError::OperationFailed(message));
        }
        let mut images = self.images.lock().expect("lock poisoned");
        let Some(index) = images.iter().position(|entry| entry == image) else {
            return Err(VmError::NotFound(image.to_owned()));
        };
        images.remove(index);
        self.image_created_at.lock().expect("lock poisoned").remove(image);
        self.image_sizes.lock().expect("lock poisoned").remove(image);
        Ok(())
    }

    fn reconcile_image_store(
        &self,
        options: VmImageStoreReconcileOptions,
    ) -> Result<VmImageStoreReconcileReport, VmError> {
        self.record(
            "reconcile_image_store",
            vec![
                format!("dry_run={}", options.dry_run),
                format!("stale_after_secs={}", options.stale_after.as_secs()),
            ],
        );
        let mut residue = self.image_store_residue.lock().expect("lock poisoned");
        let candidates = residue.clone();
        let removed = if options.dry_run {
            Vec::new()
        } else {
            std::mem::take(&mut *residue)
        };
        Ok(VmImageStoreReconcileReport {
            candidates,
            removed,
            failures: self.image_store_reconcile_failures.lock().expect("lock poisoned").clone(),
        })
    }

    fn create_vm(&self, opts: &VmCreateOptions) -> Result<VmId, VmError> {
        let mut args = vec![
            format!("image={}", opts.image),
            format!("name={}", opts.name.unwrap_or("<auto>")),
            format!("ssh_user={}", opts.ssh_user.unwrap_or("<default>")),
            format!(
                "cpus={}",
                opts.cpus
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "<default>".to_string())
            ),
            format!(
                "memory_mb={}",
                opts.memory_mb
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "<default>".to_string())
            ),
            format!(
                "disk_gb={}",
                opts.disk_gb
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "<default>".to_string())
            ),
            format!(
                "cloud_init={}",
                opts.cloud_init
                    .map(|path| path.display().to_string())
                    .unwrap_or_else(|| "<none>".to_string())
            ),
        ];
        for mount in &opts.mounts {
            args.push(format!(
                "mount={}:{}:{}:{:?}",
                mount.name,
                mount.host_path.display(),
                mount.guest_path,
                mount.mode
            ));
        }
        self.record("create_vm", args);

        // If a name is provided, check for duplicates.
        if let Some(name) = opts.name {
            let vms = self.vms.lock().expect("lock poisoned");
            if vms.values().any(|vm| vm.info.name == name) {
                return Err(VmError::AlreadyExists(name.to_owned()));
            }
        }

        let vm_id = self.next_vm_id();
        let vm_name = opts.name.unwrap_or(&vm_id).to_owned();

        // Compute a unique SSH port for this VM based on the numeric suffix.
        let numeric_id: u64 =
            vm_id.strip_prefix("mock-vm-").and_then(|s| s.parse().ok()).unwrap_or(0);
        let ssh_port = self.ssh_base_port.saturating_add(numeric_id as u16);

        let info = VmInfo {
            id: vm_id.clone(),
            name: vm_name,
            state: VmState::Stopped,
            arch: Some("x86_64".to_owned()),
            os: Some("linux".to_owned()),
            ssh_endpoint: Some(SshEndpoint {
                host: "127.0.0.1".to_owned(),
                port: ssh_port,
                user: opts.ssh_user.unwrap_or("root").to_owned(),
                identity_file: None,
            }),
        };

        let cloud_init_user_data =
            opts.cloud_init.and_then(|path| std::fs::read_to_string(path).ok());
        let mock_vm = MockVm {
            info,
            image: opts.image.to_owned(),
            cloud_init_user_data,
            snapshots: HashMap::new(),
        };

        self.vms.lock().expect("lock poisoned").insert(vm_id.clone(), mock_vm);
        Ok(vm_id)
    }

    fn create_vm_with_bootstrap_carrier_policy(
        &self,
        opts: &VmCreateOptions,
        policy: BootstrapCarrierPolicy,
    ) -> Result<VmId, VmError> {
        self.record(
            "create_vm_with_bootstrap_carrier_policy",
            vec![format!("policy={policy:?}")],
        );
        match policy {
            BootstrapCarrierPolicy::Required => self.create_vm(opts),
            BootstrapCarrierPolicy::AllowMissingForLocalImageBuild => Err(VmError::NotAvailable(
                "carrierless local image-build bootstrap",
            )),
        }
    }

    fn start_vm(&self, vm: &VmId) -> Result<(), VmError> {
        self.record("start_vm", vec![vm.clone()]);

        if let Some(message) = self.start_error.lock().expect("lock poisoned").clone() {
            return Err(VmError::OperationFailed(message));
        }

        self.with_vm(vm, |mock_vm| {
            // Idempotent: already running is a no-op.
            if mock_vm.info.state == VmState::Running {
                return Ok(());
            }
            mock_vm.info.state = VmState::Running;
            Ok(())
        })
    }

    fn stop_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.record("stop_vm", vec![vm.clone(), format!("force={force}")]);

        self.with_vm(vm, |mock_vm| {
            // Idempotent: already stopped is a no-op.
            if mock_vm.info.state == VmState::Stopped {
                return Ok(());
            }
            mock_vm.info.state = VmState::Stopped;
            Ok(())
        })
    }

    fn delete_vm(&self, vm: &VmId, force: bool) -> Result<(), VmError> {
        self.record("delete_vm", vec![vm.clone(), format!("force={force}")]);

        if let Some(message) = self.delete_vm_errors.lock().expect("lock poisoned").get(vm).cloned()
        {
            return Err(VmError::OperationFailed(message));
        }

        let mut vms = self.vms.lock().expect("lock poisoned");
        let mock_vm = vms.get(vm).ok_or_else(|| VmError::NotFound(vm.clone()))?;

        // If not force and the VM is running, refuse to delete.
        if !force && mock_vm.info.state == VmState::Running {
            return Err(VmError::OperationFailed(format!(
                "cannot delete running VM {vm} without force=true"
            )));
        }

        vms.remove(vm);
        Ok(())
    }

    fn collect_diagnostics(
        &self,
        vm: &VmId,
        dest_dir: &Path,
    ) -> Result<Option<std::path::PathBuf>, VmError> {
        self.record(
            "collect_diagnostics",
            vec![vm.clone(), format!("dest={}", dest_dir.display())],
        );

        let diagnostic_files = self.diagnostic_files.lock().expect("lock poisoned").clone();
        if diagnostic_files.is_empty() {
            return Ok(None);
        }

        let target = dest_dir.join(vm);
        std::fs::create_dir_all(&target).map_err(VmError::Io)?;
        for (name, contents) in diagnostic_files {
            std::fs::write(target.join(name), contents).map_err(VmError::Io)?;
        }
        Ok(Some(target))
    }

    fn get_vm(&self, vm: &VmId) -> Result<VmInfo, VmError> {
        self.record("get_vm", vec![vm.clone()]);

        let vms = self.vms.lock().expect("lock poisoned");
        vms.get(vm).map(|m| m.info.clone()).ok_or_else(|| VmError::NotFound(vm.clone()))
    }

    fn list_vms(&self) -> Result<Vec<VmInfo>, VmError> {
        self.record("list_vms", vec![]);

        if let Some(message) = self.list_vms_error.lock().expect("lock poisoned").clone() {
            return Err(VmError::OperationFailed(message));
        }

        let vms = self.vms.lock().expect("lock poisoned");
        Ok(vms.values().map(|m| m.info.clone()).collect())
    }

    fn vm_image(&self, vm: &VmId) -> Result<Option<String>, VmError> {
        self.record("vm_image", vec![vm.clone()]);

        if let Some(lookup) = self.vm_image_lookups.lock().expect("lock poisoned").get(vm).cloned()
        {
            return match lookup {
                MockVmImageLookup::Unknown => Ok(None),
                MockVmImageLookup::Error(message) => Err(VmError::OperationFailed(message)),
            };
        }

        let vms = self.vms.lock().expect("lock poisoned");
        vms.get(vm)
            .map(|mock_vm| Some(mock_vm.image.clone()))
            .ok_or_else(|| VmError::NotFound(vm.clone()))
    }

    fn exec(&self, vm: &VmId, cmd: &[&str], _opts: &ExecOptions) -> Result<ExecResult, VmError> {
        // Verify VM exists and is running before recording the call, so
        // that failed calls on non-existent/stopped VMs are not recorded.
        self.require_running(vm)?;

        self.record("exec", {
            let mut args = vec![vm.clone()];
            args.extend(cmd.iter().map(|s| (*s).to_owned()));
            args
        });

        // Return the next pre-configured response, or a default success.
        let response = self.exec_responses.lock().expect("lock poisoned").first().cloned();
        if response.is_some() {
            // Remove the first element (FIFO).
            self.exec_responses.lock().expect("lock poisoned").remove(0);
        }
        Ok(response.unwrap_or(ExecResult {
            exit_code: 0,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }))
    }

    fn copy_to_vm(&self, vm: &VmId, host_path: &Path, guest_path: &str) -> Result<(), VmError> {
        self.require_running(vm)?;

        self.record(
            "copy_to_vm",
            vec![
                vm.clone(),
                host_path.display().to_string(),
                guest_path.to_owned(),
            ],
        );

        Ok(())
    }

    fn copy_from_vm(&self, vm: &VmId, guest_path: &str, host_path: &Path) -> Result<(), VmError> {
        self.require_running(vm)?;

        self.record(
            "copy_from_vm",
            vec![
                vm.clone(),
                guest_path.to_owned(),
                host_path.display().to_string(),
            ],
        );

        Ok(())
    }

    fn ssh_endpoint(&self, vm: &VmId) -> Result<SshEndpoint, VmError> {
        self.record("ssh_endpoint", vec![vm.clone()]);

        self.with_vm(vm, |mock_vm| {
            if mock_vm.info.state != VmState::Running {
                return Err(VmError::SshFailed(format!(
                    "VM {vm} is not running (state: {})",
                    mock_vm.info.state
                )));
            }
            mock_vm
                .info
                .ssh_endpoint
                .clone()
                .ok_or_else(|| VmError::SshFailed(format!("no SSH endpoint configured for {vm}")))
        })
    }

    fn snapshot(&self, vm: &VmId, name: &str) -> Result<String, VmError> {
        self.record("snapshot", vec![vm.clone(), name.to_owned()]);

        self.with_vm(vm, |mock_vm| {
            let snap_id = self.next_snap_id();
            mock_vm.snapshots.insert(name.to_owned(), snap_id.clone());
            Ok(snap_id)
        })
    }

    fn restore_snapshot(&self, vm: &VmId, snapshot_name: &str) -> Result<(), VmError> {
        self.record(
            "restore_snapshot",
            vec![vm.clone(), snapshot_name.to_owned()],
        );

        self.with_vm(vm, |mock_vm| {
            if !mock_vm.snapshots.contains_key(snapshot_name) {
                return Err(VmError::NotFound(format!(
                    "snapshot '{snapshot_name}' not found for VM {vm}",
                    vm = mock_vm.info.id
                )));
            }
            Ok(())
        })
    }

    fn list_snapshots(&self, vm: &VmId) -> Result<Vec<String>, VmError> {
        self.record("list_snapshots", vec![vm.clone()]);

        self.with_vm(vm, |mock_vm| {
            Ok(mock_vm.snapshots.keys().cloned().collect())
        })
    }

    /// SC22 C1a: mirror `tart clone <image> <tag>` semantics — duplicate
    /// the image entry under the new tag and propagate its creation
    /// timestamp so `ah vm gc --older-than` treats the alias the same
    /// way as the original.
    fn tag_image(&self, image: &str, tag: &str) -> Result<(), VmError> {
        self.record("tag_image", vec![image.to_owned(), tag.to_owned()]);
        let mut images = self.images.lock().expect("lock poisoned");
        if !images.iter().any(|i| i == image) {
            return Err(VmError::NotFound(image.to_owned()));
        }
        if !images.iter().any(|i| i == tag) {
            images.push(tag.to_owned());
        }
        let mut timestamps = self.image_created_at.lock().expect("lock poisoned");
        let src_ts = timestamps.get(image).copied().unwrap_or_else(chrono::Utc::now);
        timestamps.insert(tag.to_owned(), src_ts);
        let mut sizes = self.image_sizes.lock().expect("lock poisoned");
        if let Some(size) = sizes.get(image).copied() {
            sizes.insert(tag.to_owned(), size);
        }
        Ok(())
    }

    /// SC22 C1d: return the timestamp recorded when the image was
    /// added to the mock store.
    fn image_created_at(&self, image: &str) -> Result<chrono::DateTime<chrono::Utc>, VmError> {
        self.record("image_created_at", vec![image.to_owned()]);
        self.image_created_at
            .lock()
            .expect("lock poisoned")
            .get(image)
            .copied()
            .ok_or_else(|| VmError::NotFound(image.to_owned()))
    }

    fn image_size(&self, image: &str) -> Result<VmImageSize, VmError> {
        self.record("image_size", vec![image.to_owned()]);
        self.image_sizes
            .lock()
            .expect("lock poisoned")
            .get(image)
            .copied()
            .ok_or_else(|| VmError::NotFound(image.to_owned()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ExecOptions, ExecResult, VmCreateOptions, VmError, VmOrchestrator, VmState};

    /// Helper to create default [`VmCreateOptions`] with the given image.
    fn create_opts(image: &str) -> VmCreateOptions<'_> {
        VmCreateOptions {
            name: None,
            image,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        }
    }

    /// Helper to create [`VmCreateOptions`] with a specific name.
    fn create_opts_named<'a>(image: &'a str, name: &'a str) -> VmCreateOptions<'a> {
        VmCreateOptions {
            name: Some(name),
            image,
            cpus: None,
            memory_mb: None,
            disk_gb: None,
            mounts: vec![],
            ssh_user: None,
            cloud_init: None,
        }
    }

    // -----------------------------------------------------------------------
    // test_mock_vm_orchestrator_lifecycle
    // -----------------------------------------------------------------------

    /// Verify that the mock orchestrator handles the full VM lifecycle
    /// correctly, including state transitions, edge cases, and method call
    /// recording.
    ///
    /// Covers:
    /// - Create VM -> Stopped state
    /// - Start VM -> Running state
    /// - Stop VM -> Stopped state
    /// - Delete VM -> removed from store
    /// - Duplicate name -> AlreadyExists
    /// - Start already running -> Ok (idempotent)
    /// - Stop already stopped -> Ok (idempotent)
    /// - Operations on non-existent VM -> NotFound
    /// - Delete running VM without force -> error
    /// - Delete running VM with force -> Ok
    /// - list_vms and list_images
    /// - Snapshot create/list/restore
    #[test]
    #[serial_test::parallel(env)]
    fn test_mock_vm_orchestrator_lifecycle() {
        let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");

        // -- Metadata methods --
        assert_eq!(mock.id(), "mock");
        assert_eq!(mock.name(), "Mock VM Orchestrator");
        assert_eq!(mock.supported_platforms(), &["linux", "macos", "windows"]);
        assert!(mock.is_available());

        // -- List images --
        let images = mock.list_images().unwrap();
        assert_eq!(images, vec!["ubuntu:22.04"]);

        // -- Create VM (Stopped state) --
        let vm_id = mock.create_vm(&create_opts("ubuntu:22.04")).unwrap();
        assert_eq!(mock.vm_count(), 1);
        let info = mock.get_vm(&vm_id).unwrap();
        assert_eq!(info.state, VmState::Stopped);
        assert_eq!(info.id, vm_id);

        // -- Start VM (Running state) --
        mock.start_vm(&vm_id).unwrap();
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Running);

        // -- Start already running -> Ok (idempotent) --
        mock.start_vm(&vm_id).unwrap();
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Running);

        // -- Stop VM (Stopped state) --
        mock.stop_vm(&vm_id, false).unwrap();
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Stopped);

        // -- Stop already stopped -> Ok (idempotent) --
        mock.stop_vm(&vm_id, false).unwrap();
        assert_eq!(mock.get_vm(&vm_id).unwrap().state, VmState::Stopped);

        // -- Delete VM --
        mock.delete_vm(&vm_id, false).unwrap();
        assert_eq!(mock.vm_count(), 0);
        assert!(mock.get_vm(&vm_id).is_err());

        // -- Verify method calls were recorded --
        let calls = mock.calls();
        assert!(calls.iter().any(|c| c.method == "list_images"));
        assert!(calls.iter().any(|c| c.method == "create_vm"));
        assert!(calls.iter().any(|c| c.method == "start_vm"));
        assert!(calls.iter().any(|c| c.method == "stop_vm"));
        assert!(calls.iter().any(|c| c.method == "delete_vm"));
        assert!(calls.iter().any(|c| c.method == "get_vm"));

        // -- Duplicate name -> AlreadyExists --
        let _vm1 = mock.create_vm(&create_opts_named("ubuntu:22.04", "dup-vm")).unwrap();
        let dup_result = mock.create_vm(&create_opts_named("ubuntu:22.04", "dup-vm"));
        assert!(
            matches!(dup_result, Err(VmError::AlreadyExists(ref name)) if name == "dup-vm"),
            "expected AlreadyExists for duplicate name, got: {dup_result:?}"
        );

        // -- Operations on non-existent VM -> NotFound --
        let ghost = "ghost-vm".to_owned();
        assert!(matches!(mock.start_vm(&ghost), Err(VmError::NotFound(_))));
        assert!(matches!(
            mock.stop_vm(&ghost, false),
            Err(VmError::NotFound(_))
        ));
        assert!(matches!(mock.get_vm(&ghost), Err(VmError::NotFound(_))));
        assert!(matches!(
            mock.delete_vm(&ghost, false),
            Err(VmError::NotFound(_))
        ));

        // -- Delete running VM without force -> OperationFailed --
        let vm2 = mock.create_vm(&create_opts("ubuntu:22.04")).unwrap();
        mock.start_vm(&vm2).unwrap();
        assert!(
            matches!(
                mock.delete_vm(&vm2, false),
                Err(VmError::OperationFailed(_))
            ),
            "deleting a running VM without force should fail"
        );
        // VM should still exist.
        assert_eq!(mock.get_vm(&vm2).unwrap().state, VmState::Running);

        // -- Delete running VM with force -> Ok --
        mock.delete_vm(&vm2, true).unwrap();
        assert!(mock.get_vm(&vm2).is_err());

        // -- list_vms --
        // Clean up and create a few VMs.
        mock.clear_calls();
        let a = mock.create_vm(&create_opts_named("ubuntu:22.04", "vm-a")).unwrap();
        let b = mock.create_vm(&create_opts_named("ubuntu:22.04", "vm-b")).unwrap();
        let listed = mock.list_vms().unwrap();
        assert_eq!(listed.len(), 3); // dup-vm still exists + vm-a + vm-b
        assert!(listed.iter().any(|v| v.id == a));
        assert!(listed.iter().any(|v| v.id == b));

        // -- Snapshot lifecycle --
        let snap_name = "checkpoint-1";
        let snap_id = mock.snapshot(&a, snap_name).unwrap();
        assert!(!snap_id.is_empty());

        let snaps = mock.list_snapshots(&a).unwrap();
        assert_eq!(snaps.len(), 1);
        assert!(snaps.contains(&snap_name.to_owned()));

        // Restore succeeds for existing snapshot.
        mock.restore_snapshot(&a, snap_name).unwrap();

        // Restore fails for non-existent snapshot.
        assert!(
            matches!(
                mock.restore_snapshot(&a, "no-such-snap"),
                Err(VmError::NotFound(_))
            ),
            "restoring a non-existent snapshot should return NotFound"
        );

        // -- SSH endpoint --
        mock.start_vm(&a).unwrap();
        let endpoint = mock.ssh_endpoint(&a).unwrap();
        assert_eq!(endpoint.host, "127.0.0.1");
        assert!(endpoint.port > 0);

        // SSH on stopped VM should fail.
        mock.stop_vm(&a, false).unwrap();
        assert!(
            matches!(mock.ssh_endpoint(&a), Err(VmError::SshFailed(_))),
            "SSH on stopped VM should fail"
        );

        // -- copy_to_vm / copy_from_vm require running --
        mock.start_vm(&a).unwrap();
        mock.copy_to_vm(&a, Path::new("/tmp/file"), "/guest/file").unwrap();
        mock.copy_from_vm(&a, "/guest/file", Path::new("/tmp/out")).unwrap();

        // On a stopped VM, copy should fail.
        mock.stop_vm(&a, false).unwrap();
        assert!(mock.copy_to_vm(&a, Path::new("/tmp/file"), "/guest/file").is_err());
        assert!(mock.copy_from_vm(&a, "/guest/file", Path::new("/tmp/out")).is_err());

        // -- calls_for filtering --
        let start_calls = mock.calls_for("start_vm");
        assert!(
            start_calls.len() >= 2,
            "expected at least 2 start_vm calls, got {}",
            start_calls.len()
        );
    }

    // -----------------------------------------------------------------------
    // test_mock_vm_orchestrator_exec
    // -----------------------------------------------------------------------

    /// Verify that the mock orchestrator's exec method returns configured
    /// responses, falls back to a default success, and properly validates
    /// that the target VM is running.
    ///
    /// Covers:
    /// - Pre-configured responses are consumed in FIFO order
    /// - Default response when the queue is exhausted
    /// - Multiple configured responses
    /// - Exec on a stopped VM fails
    /// - Exec on a non-existent VM fails
    /// - Method call recording with command arguments
    #[test]
    #[serial_test::parallel(env)]
    fn test_mock_vm_orchestrator_exec() {
        let mock = MockVmOrchestrator::new().with_image("ubuntu:22.04");
        let vm_id = mock.create_vm(&create_opts("ubuntu:22.04")).unwrap();
        mock.start_vm(&vm_id).unwrap();

        // -- Configure custom responses --
        mock.push_exec_response(ExecResult {
            exit_code: 0,
            stdout: b"Hello, World!\n".to_vec(),
            stderr: vec![],
        });
        mock.push_exec_response(ExecResult {
            exit_code: 42,
            stdout: vec![],
            stderr: b"something went wrong\n".to_vec(),
        });

        // -- First exec returns the first configured response --
        let result =
            mock.exec(&vm_id, &["echo", "Hello, World!"], &ExecOptions::default()).unwrap();
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout, b"Hello, World!\n");
        assert!(result.stderr.is_empty());

        // -- Second exec returns the second configured response --
        let result2 = mock.exec(&vm_id, &["failing-cmd"], &ExecOptions::default()).unwrap();
        assert_eq!(result2.exit_code, 42);
        assert!(result2.stdout.is_empty());
        assert_eq!(result2.stderr, b"something went wrong\n");

        // -- Third exec: queue exhausted, returns default success --
        let result3 = mock.exec(&vm_id, &["ls", "-la"], &ExecOptions::default()).unwrap();
        assert_eq!(result3.exit_code, 0);
        assert!(result3.stdout.is_empty());
        assert!(result3.stderr.is_empty());

        // -- Verify exec calls were recorded with command arguments --
        let exec_calls = mock.calls_for("exec");
        assert_eq!(exec_calls.len(), 3, "expected 3 successful exec calls");

        // First call should have the VM ID and command args.
        assert_eq!(exec_calls[0].args[0], vm_id);
        assert_eq!(exec_calls[0].args[1], "echo");
        assert_eq!(exec_calls[0].args[2], "Hello, World!");

        // Second call.
        assert_eq!(exec_calls[1].args[1], "failing-cmd");

        // Third call.
        assert_eq!(exec_calls[2].args[1], "ls");
        assert_eq!(exec_calls[2].args[2], "-la");

        // -- Exec on stopped VM should fail --
        mock.stop_vm(&vm_id, false).unwrap();
        let err = mock.exec(&vm_id, &["echo", "fail"], &ExecOptions::default());
        assert!(
            matches!(err, Err(VmError::OperationFailed(_))),
            "exec on stopped VM should return OperationFailed, got: {err:?}"
        );

        // The failed exec should NOT be recorded (the check happens before recording).
        let exec_calls_after = mock.calls_for("exec");
        assert_eq!(
            exec_calls_after.len(),
            3,
            "failed exec should not be recorded"
        );

        // -- Exec on non-existent VM should fail --
        let ghost = "no-such-vm".to_owned();
        let err = mock.exec(&ghost, &["echo"], &ExecOptions::default());
        assert!(
            matches!(err, Err(VmError::NotFound(_))),
            "exec on non-existent VM should return NotFound, got: {err:?}"
        );

        // -- Push another response after queue was drained --
        mock.start_vm(&vm_id).unwrap();
        mock.push_exec_response(ExecResult {
            exit_code: 7,
            stdout: b"late response\n".to_vec(),
            stderr: vec![],
        });
        let result4 =
            mock.exec(&vm_id, &["cat", "/etc/os-release"], &ExecOptions::default()).unwrap();
        assert_eq!(result4.exit_code, 7);
        assert_eq!(result4.stdout, b"late response\n");
    }

    /// Verify that [`MockVmOrchestrator`] satisfies `Send + Sync` and can
    /// be used as a `dyn VmOrchestrator` trait object.
    #[test]
    #[serial_test::parallel(env)]
    fn test_mock_vm_orchestrator_is_send_sync_and_object_safe() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<MockVmOrchestrator>();

        // Can be used as a trait object.
        let mock: Box<dyn VmOrchestrator> = Box::new(MockVmOrchestrator::new());
        assert_eq!(mock.id(), "mock");
        assert!(mock.is_available());
    }
}
