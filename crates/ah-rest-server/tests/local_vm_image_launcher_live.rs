// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live smoke coverage for the local-VM/QEMU provider-native launcher.
//!
//! This test intentionally requires a Linux host with working QEMU/KVM and an
//! explicit cloud-init-capable QCOW2 image. A missing image environment
//! variable is a test failure because the smoke exists to produce live M66
//! evidence, not a graceful skip.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_core::WorkingCopyMode;
use ah_domain_types::starting_point::{ProviderNativeArtifactRef, StartingPointArtifactKind};
use ah_local_db::TenantContext;
use ah_rest_api_contract::RuntimeType;
use ah_rest_server::local_vm_image_launcher::{
    LocalVmImageLaunchRegistry, LocalVmImageLauncher, TARGET_SSH_USER_METADATA_KEY,
};
use ah_rest_server::starting_point_image_launcher::{
    ProviderNativeImageLaunchHandoff, ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};
use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
use ah_vm::{VmError, VmOrchestrator};
use anyhow::{Context, Result, bail};
use tokio::time::sleep;

const LIVE_IMAGE_ENV: &str = "AH_TEST_LOCAL_VM_IMAGE";
const LEGACY_LIVE_IMAGE_ENV: &str = "AH_TEST_QEMU_IMAGE";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(180);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_secs(1);

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_vm_image_launcher_live_smoke_bootstraps_rest_and_cleans_qemu_vm() -> Result<()> {
    let mut log = TestLog::new(
        "local-vm-image-launcher-live",
        "local_vm_image_launcher_live_smoke_bootstraps_rest_and_cleans_qemu_vm",
    );

    let image = live_image_path(&mut log)?;
    let temp_root = tempfile::Builder::new()
        .prefix("ah-local-vm-image-launcher-live-")
        .tempdir()
        .with_context(|| format!("create temp QEMU root; {}", log.context()))?;
    let qemu_base_dir = temp_root.path().join("qemu-state");
    let orchestrator = Arc::new(
        QemuKvmOrchestrator::with_base_dir(qemu_base_dir.clone())
            .with_context(|| format!("construct QEMU/KVM orchestrator; {}", log.context()))?,
    );
    assert!(
        orchestrator.is_available(),
        "live smoke requires working QEMU/KVM with /dev/kvm access. {}",
        log.context()
    );
    log.record(format!("qemu_base_dir={}", qemu_base_dir.display()));

    let _qemu_cleanup = QemuStateCleanupGuard::new(Arc::clone(&orchestrator), temp_root);
    let registry = Arc::new(LocalVmImageLaunchRegistry::new());
    let orchestrator_trait: Arc<dyn VmOrchestrator> = orchestrator.clone();
    let launcher = LocalVmImageLauncher::with_registry(orchestrator_trait, Arc::clone(&registry));

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let session_id = format!("live-local-vm-image-{run_id}");
    let source_workspace = tempfile::tempdir()
        .with_context(|| format!("create source workspace; {}", log.context()))?;
    log.record(format!(
        "run_id={run_id} session_id={session_id} source_workspace={}",
        source_workspace.path().display()
    ));

    let outcome = launcher
        .launch_image_starting_point(ProviderNativeImageLaunchRequest {
            session_id: Some(session_id.clone()),
            tenant: TenantContext::default(),
            project_id: Some("live-local-vm-image-launcher-smoke".to_string()),
            runtime_type: RuntimeType::Local,
            source_workspace_path: source_workspace.path().to_path_buf(),
            working_copy_mode: WorkingCopyMode::Isolated,
            selected_starting_point_id: format!("sp-live-local-vm-{run_id}"),
            selected_artifact_id: format!("artifact-live-local-vm-{run_id}"),
            artifact_kind: StartingPointArtifactKind::LocalVmImage,
            provider_ref: ProviderNativeArtifactRef {
                provider: "qemu".to_string(),
                reference: image.display().to_string(),
                metadata: BTreeMap::from([(
                    TARGET_SSH_USER_METADATA_KEY.to_string(),
                    "agent".to_string(),
                )]),
            },
        })
        .await
        .with_context(|| format!("live local-VM image launch failed; {}", log.context()))?;
    log.record(format!("outcome={outcome:?}"));

    let infos = registry.launch_infos().await;
    assert_eq!(infos.len(), 1, "{}", log.context());
    let info = infos[0].clone();
    log.record(format!("retained_launch_info={info:?}"));

    assert_eq!(info.launch_id, session_id, "{}", log.context());
    assert_eq!(
        info.session_id.as_deref(),
        Some(session_id.as_str()),
        "{}",
        log.context()
    );
    assert_eq!(info.provider, "qemu", "{}", log.context());
    assert_eq!(
        info.image_reference,
        image.display().to_string(),
        "{}",
        log.context()
    );
    assert_eq!(
        info.target_workspace_identity,
        "/workspace",
        "{}",
        log.context()
    );

    let target_rest_url = match outcome.handoff {
        ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
            target_rest_url,
            target_workspace_identity,
        } => {
            assert_eq!(target_workspace_identity, "/workspace", "{}", log.context());
            target_rest_url
        }
        handoff => bail!(
            "expected RemoteRestAccessPoint handoff, got {handoff:?}; {}",
            log.context()
        ),
    };
    assert_eq!(info.target_rest_url, target_rest_url, "{}", log.context());
    assert_eq!(
        outcome.delta_apply_rest_url.as_deref(),
        Some(target_rest_url.as_str()),
        "{}",
        log.context()
    );

    assert_loopback_http_url(&target_rest_url, &log)?;
    let vm_info = orchestrator
        .get_vm(&info.vm_id)
        .with_context(|| format!("retained QEMU VM should exist; {}", log.context()))?;
    log.record(format!("qemu_vm_info={vm_info:?}"));
    assert_eq!(vm_info.id, info.vm_id, "{}", log.context());

    wait_for_target_health(&target_rest_url, &mut log).await?;

    let removed = launcher
        .cleanup_image_launch(&session_id)
        .await
        .with_context(|| format!("cleanup_image_launch failed; {}", log.context()))?;
    log.record(format!("cleanup_removed={removed}"));
    assert!(
        removed,
        "cleanup_image_launch should remove retained launch. {}",
        log.context()
    );
    assert_eq!(registry.len().await, 0, "{}", log.context());
    assert!(
        matches!(orchestrator.get_vm(&info.vm_id), Err(VmError::NotFound(_))),
        "QEMU VM should be gone after cleanup_image_launch. {}",
        log.context()
    );
    let remaining_vms = orchestrator
        .list_vms()
        .with_context(|| format!("list scoped QEMU VMs after cleanup; {}", log.context()))?;
    assert!(
        remaining_vms.is_empty(),
        "scoped QEMU base dir should have no VMs after cleanup, found {remaining_vms:?}. {}",
        log.context()
    );

    Ok(())
}

fn live_image_path(log: &mut TestLog) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os(LIVE_IMAGE_ENV).map(PathBuf::from) {
        return validate_image_env(LIVE_IMAGE_ENV, path, log);
    }

    if let Some(path) = std::env::var_os(LEGACY_LIVE_IMAGE_ENV).map(PathBuf::from) {
        return validate_image_env(LEGACY_LIVE_IMAGE_ENV, path, log);
    }

    bail!(
        "live local-VM image smoke requires {LIVE_IMAGE_ENV} or {LEGACY_LIVE_IMAGE_ENV} \
         to point at a cloud-init-capable QCOW2 image; {}",
        log.context()
    );
}

fn validate_image_env(env_var: &str, path: PathBuf, log: &mut TestLog) -> Result<PathBuf> {
    if !path.is_file() {
        bail!(
            "{env_var} must point at an existing QCOW2 image file, got {}; {}",
            path.display(),
            log.context()
        );
    }
    let canonical = path.canonicalize().with_context(|| {
        format!(
            "canonicalize {env_var}={}; {}",
            path.display(),
            log.context()
        )
    })?;
    log.record(format!("{env_var}={}", canonical.display()));
    Ok(canonical)
}

fn assert_loopback_http_url(target_rest_url: &str, log: &TestLog) -> Result<()> {
    let parsed = url::Url::parse(target_rest_url)
        .with_context(|| format!("target REST URL should parse; {}", log.context()))?;
    assert_eq!(parsed.scheme(), "http", "{}", log.context());
    assert_eq!(parsed.host_str(), Some("127.0.0.1"), "{}", log.context());
    assert!(
        parsed.port().is_some(),
        "target REST URL should include the reserved loopback tunnel port. {}",
        log.context()
    );
    assert!(
        parsed.path() == "/" || parsed.path().is_empty(),
        "target REST URL should be a base URL, got {target_rest_url}. {}",
        log.context()
    );
    Ok(())
}

async fn wait_for_target_health(target_rest_url: &str, log: &mut TestLog) -> Result<()> {
    let health_url = format!("{}/api/v1/healthz", target_rest_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .with_context(|| format!("build reqwest client; {}", log.context()))?;

    let deadline = Instant::now() + HEALTH_TIMEOUT;
    let mut attempts = 0_u32;
    let mut last_failure = String::new();
    loop {
        if Instant::now() >= deadline {
            let last_failure = if last_failure.is_empty() {
                "no attempts completed"
            } else {
                last_failure.as_str()
            };
            bail!(
                "target REST health endpoint {health_url} was not reachable within {:?} \
                 after {attempts} attempts; last_failure={last_failure}; {}",
                HEALTH_TIMEOUT,
                log.context()
            );
        }

        attempts += 1;
        match client.get(&health_url).send().await {
            Ok(response) if response.status().is_success() => {
                log.record(format!(
                    "target_health_ready attempts={attempts} status={}",
                    response.status()
                ));
                return Ok(());
            }
            Ok(response) => {
                let status = response.status();
                let body = response
                    .text()
                    .await
                    .unwrap_or_else(|error| format!("<failed to read response body: {error}>"));
                last_failure = format!("status={status} body={body:?}");
            }
            Err(error) => {
                last_failure = error.to_string();
            }
        }

        sleep(HEALTH_POLL_INTERVAL).await;
    }
}

struct QemuStateCleanupGuard {
    orchestrator: Arc<QemuKvmOrchestrator>,
    temp_root: Option<tempfile::TempDir>,
}

impl QemuStateCleanupGuard {
    fn new(orchestrator: Arc<QemuKvmOrchestrator>, temp_root: tempfile::TempDir) -> Self {
        Self {
            orchestrator,
            temp_root: Some(temp_root),
        }
    }
}

impl Drop for QemuStateCleanupGuard {
    fn drop(&mut self) {
        if let Ok(vms) = self.orchestrator.list_vms() {
            for vm in vms {
                let _ = self.orchestrator.delete_vm(&vm.id, true);
            }
        }
        let _ = self.temp_root.take();
    }
}

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(suite: &str, test_name: &str) -> Self {
        let log_dir = PathBuf::from("target").join("test-logs").join("ah-rest-server").join(suite);
        fs::create_dir_all(&log_dir).expect("create test log directory");
        let path = log_dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .expect("create test log file");
        Self { path, file }
    }

    fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log line");
    }

    fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            log_size(&self.path)
        )
    }
}

fn log_size(path: &Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}
