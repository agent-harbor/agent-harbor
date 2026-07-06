// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared live QEMU/KVM fixtures for local-VM image launcher tests.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
use ah_vm::{VmError, VmOrchestrator};
use anyhow::{Context, Result, bail};
use tokio::time::sleep;

const LIVE_IMAGE_ENV: &str = "AH_TEST_LOCAL_VM_IMAGE";
const LEGACY_LIVE_IMAGE_ENV: &str = "AH_TEST_QEMU_IMAGE";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(180);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_secs(1);
const HEALTH_UNREACHABLE_TIMEOUT: Duration = Duration::from_secs(15);
const HEALTH_UNREACHABLE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const VM_ABSENT_TIMEOUT: Duration = Duration::from_secs(60);
const VM_ABSENT_POLL_INTERVAL: Duration = Duration::from_millis(250);

pub struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    pub fn new(suite: &str, test_name: &str) -> Self {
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

    pub fn record(&mut self, line: impl AsRef<str>) {
        writeln!(self.file, "{}", line.as_ref()).expect("write test log line");
    }

    pub fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            log_size(&self.path)
        )
    }
}

pub fn live_image_path(log: &mut TestLog) -> Result<PathBuf> {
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

pub fn scoped_qemu_orchestrator(
    log: &mut TestLog,
) -> Result<(Arc<QemuKvmOrchestrator>, QemuStateCleanupGuard)> {
    let temp_root = tempfile::Builder::new()
        .prefix("ah-local-vm-image-live-")
        .tempdir()
        .with_context(|| format!("create temp QEMU root; {}", log.context()))?;
    let qemu_base_dir = temp_root.path().join("qemu-state");
    let orchestrator = Arc::new(
        QemuKvmOrchestrator::with_base_dir(qemu_base_dir.clone())
            .with_context(|| format!("construct QEMU/KVM orchestrator; {}", log.context()))?,
    );
    if !orchestrator.is_available() {
        bail!(
            "live smoke requires working QEMU/KVM with /dev/kvm access. {}",
            log.context()
        );
    }
    log.record(format!("qemu_base_dir={}", qemu_base_dir.display()));

    let cleanup = QemuStateCleanupGuard::new(Arc::clone(&orchestrator), temp_root);
    Ok((orchestrator, cleanup))
}

pub fn assert_loopback_http_url(target_rest_url: &str, log: &TestLog) -> Result<()> {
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

pub async fn wait_for_target_health(target_rest_url: &str, log: &mut TestLog) -> Result<()> {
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

pub async fn wait_for_target_health_unreachable(
    target_rest_url: &str,
    log: &mut TestLog,
) -> Result<()> {
    let health_url = format!("{}/api/v1/healthz", target_rest_url.trim_end_matches('/'));
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(1))
        .build()
        .with_context(|| format!("build reqwest client; {}", log.context()))?;

    let deadline = Instant::now() + HEALTH_UNREACHABLE_TIMEOUT;
    loop {
        match client.get(&health_url).send().await {
            Ok(response) => {
                let status = response.status();
                if Instant::now() >= deadline {
                    bail!(
                        "target REST health endpoint {health_url} was still HTTP-reachable after {:?}; last_status={}; {}",
                        HEALTH_UNREACHABLE_TIMEOUT,
                        status,
                        log.context()
                    );
                }
            }
            Err(error) => {
                log.record(format!("target_health_unreachable error={error}"));
                return Ok(());
            }
        }

        sleep(HEALTH_UNREACHABLE_POLL_INTERVAL).await;
    }
}

pub fn scoped_vm_exists(orchestrator: &QemuKvmOrchestrator, vm_id: &str) -> Result<bool> {
    let vm_id = vm_id.to_string();
    match orchestrator.get_vm(&vm_id) {
        Ok(_) => Ok(true),
        Err(VmError::NotFound(_)) => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect scoped QEMU VM `{vm_id}`")),
    }
}

pub async fn wait_for_scoped_vm_absent(
    orchestrator: &QemuKvmOrchestrator,
    vm_id: &str,
    log: &mut TestLog,
) -> Result<()> {
    let deadline = Instant::now() + VM_ABSENT_TIMEOUT;
    loop {
        if !scoped_vm_exists(orchestrator, vm_id)? {
            log.record(format!("qemu_vm_absent vm_id={vm_id}"));
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "scoped QEMU VM `{vm_id}` was still present after {:?}; {}",
                VM_ABSENT_TIMEOUT,
                log.context()
            );
        }
        sleep(VM_ABSENT_POLL_INTERVAL).await;
    }
}

pub struct QemuStateCleanupGuard {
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

fn log_size(path: &Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}
