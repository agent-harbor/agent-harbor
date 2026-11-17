// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared live QEMU/KVM fixtures for local-VM image launcher tests.

use ah_process_output::ReliableOutput;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_vm::backends::qemu_kvm::QemuKvmOrchestrator;
use ah_vm::{SshEndpoint, VmError, VmOrchestrator};
use anyhow::{Context, Result, bail};
use tokio::process::Command;
use tokio::time::sleep;

use super::devcontainer_live::{REAL_AH_TARGET_ACP_SCENARIO, local_test_binary_path};

const LIVE_IMAGE_ENV: &str = "AH_TEST_LOCAL_VM_IMAGE";
const LEGACY_LIVE_IMAGE_ENV: &str = "AH_TEST_QEMU_IMAGE";
pub const LIVE_IMAGE_SKIP_REASON: &str = "live local-VM image smoke requires AH_TEST_LOCAL_VM_IMAGE or AH_TEST_QEMU_IMAGE to point at a cloud-init-capable QCOW2 image";
const HEALTH_TIMEOUT: Duration = Duration::from_secs(180);
const HEALTH_POLL_INTERVAL: Duration = Duration::from_secs(1);
const HEALTH_UNREACHABLE_TIMEOUT: Duration = Duration::from_secs(15);
const HEALTH_UNREACHABLE_POLL_INTERVAL: Duration = Duration::from_millis(250);
const VM_ABSENT_TIMEOUT: Duration = Duration::from_secs(60);
const VM_ABSENT_POLL_INTERVAL: Duration = Duration::from_millis(250);
pub const LOCAL_VM_TARGET_ACP_COMMAND: &str =
    "/usr/local/bin/mock-agent --scenario /usr/local/lib/agent-harbor/target-acp-complete.yaml";
const TARGET_MOCK_AGENT_GUEST_PATH: &str = "/usr/local/bin/mock-agent";
const TARGET_ACP_SCENARIO_GUEST_PATH: &str = "/usr/local/lib/agent-harbor/target-acp-complete.yaml";

pub struct TestLog {
    path: PathBuf,
    file: fs::File,
}

#[derive(Clone)]
pub struct TestLogHandle {
    path: PathBuf,
}

impl TestLog {
    pub fn new(suite: &str, test_name: &str) -> Self {
        let log_dir = workspace_root()
            .join("target")
            .join("test-logs")
            .join("ah-rest-server")
            .join(suite);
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

    pub fn handle(&self) -> TestLogHandle {
        TestLogHandle {
            path: self.path.clone(),
        }
    }

    pub fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            log_size(&self.path)
        )
    }
}

impl TestLogHandle {
    pub fn record(&self, line: impl AsRef<str>) {
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&self.path)
            .expect("open test log file for append");
        writeln!(file, "{}", line.as_ref()).expect("append test log line");
    }

    pub fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            log_size(&self.path)
        )
    }
}

pub struct LocalVmTargetAcpFixture {
    _temp_dir: tempfile::TempDir,
    mock_agent_binary: PathBuf,
    closure_export: PathBuf,
    scenario_file: PathBuf,
}

impl LocalVmTargetAcpFixture {
    pub fn build(log: &mut TestLog) -> Result<Self> {
        let temp_dir = tempfile::Builder::new()
            .prefix("ah-local-vm-target-acp-fixture-")
            .tempdir()
            .with_context(|| {
                format!("create local-VM target ACP fixture dir; {}", log.context())
            })?;
        let mock_agent_binary = local_test_binary_path("CARGO_BIN_EXE_mock-agent", "mock-agent")?;
        let closure_export = temp_dir.path().join("nix-store-closure.nar");
        let scenario_file = temp_dir.path().join("target-acp-complete.yaml");

        log.record(format!(
            "local_vm_target_mock_agent_binary={}",
            mock_agent_binary.display()
        ));
        fs::write(&scenario_file, REAL_AH_TARGET_ACP_SCENARIO).with_context(|| {
            format!(
                "write target ACP scenario {}; {}",
                scenario_file.display(),
                log.context()
            )
        })?;
        write_nix_store_closure_export(
            std::slice::from_ref(&mock_agent_binary),
            &closure_export,
            log,
        )?;

        Ok(Self {
            _temp_dir: temp_dir,
            mock_agent_binary,
            closure_export,
            scenario_file,
        })
    }

    pub async fn install_into_scoped_qemu_vm(
        &self,
        orchestrator: &QemuKvmOrchestrator,
        vm_id: &str,
        log: &TestLogHandle,
    ) -> Result<()> {
        let vm_id = vm_id.to_string();
        let endpoint = orchestrator
            .ssh_endpoint(&vm_id)
            .with_context(|| format!("resolve SSH endpoint for scoped QEMU VM `{vm_id}`"))?;
        log.record(format!(
            "target_acp_fixture_install vm_id={vm_id} ssh={}@{}:{} identity_file={}",
            endpoint.user,
            endpoint.host,
            endpoint.port,
            endpoint
                .identity_file
                .as_ref()
                .map(|path| path.display().to_string())
                .unwrap_or_else(|| "<none>".to_string())
        ));

        let remote_dir = format!(
            "/tmp/agent-harbor-target-acp-fixture-{}",
            uuid::Uuid::new_v4().simple()
        );
        let remote_mock_agent = format!("{remote_dir}/mock-agent");
        let remote_closure_export = format!("{remote_dir}/nix-store-closure.nar");
        let remote_scenario = format!("{remote_dir}/target-acp-complete.yaml");

        let install_result = async {
            run_ssh_command(
                &endpoint,
                &["mkdir", "-p", remote_dir.as_str()],
                "target_acp_fixture_mkdir",
                log,
            )
            .await?;
            scp_to_guest(
                &endpoint,
                &self.mock_agent_binary,
                &remote_mock_agent,
                "target_acp_fixture_scp_mock_agent",
                log,
            )
            .await?;
            scp_to_guest(
                &endpoint,
                &self.closure_export,
                &remote_closure_export,
                "target_acp_fixture_scp_closure",
                log,
            )
            .await?;
            scp_to_guest(
                &endpoint,
                &self.scenario_file,
                &remote_scenario,
                "target_acp_fixture_scp_scenario",
                log,
            )
            .await?;
            let import_command =
                format!("/run/current-system/sw/bin/nix-store --import < {remote_closure_export}");
            run_ssh_command(
                &endpoint,
                &["sudo", "sh", "-lc", import_command.as_str()],
                "target_acp_fixture_import_closure",
                log,
            )
            .await?;
            run_ssh_command(
                &endpoint,
                &[
                    "sudo",
                    "mkdir",
                    "-p",
                    "/usr/local/bin",
                    "/usr/local/lib/agent-harbor",
                ],
                "target_acp_fixture_mkdir_install_dirs",
                log,
            )
            .await?;
            run_ssh_command(
                &endpoint,
                &[
                    "sudo",
                    "install",
                    "-m",
                    "0755",
                    remote_mock_agent.as_str(),
                    TARGET_MOCK_AGENT_GUEST_PATH,
                ],
                "target_acp_fixture_install_mock_agent",
                log,
            )
            .await?;
            run_ssh_command(
                &endpoint,
                &[
                    "sudo",
                    "install",
                    "-m",
                    "0644",
                    remote_scenario.as_str(),
                    TARGET_ACP_SCENARIO_GUEST_PATH,
                ],
                "target_acp_fixture_install_scenario",
                log,
            )
            .await?;
            run_ssh_command(
                &endpoint,
                &["test", "-x", TARGET_MOCK_AGENT_GUEST_PATH],
                "target_acp_fixture_verify_mock_agent",
                log,
            )
            .await?;
            run_ssh_command(
                &endpoint,
                &["test", "-r", TARGET_ACP_SCENARIO_GUEST_PATH],
                "target_acp_fixture_verify_scenario",
                log,
            )
            .await?;
            run_ssh_command(
                &endpoint,
                &[TARGET_MOCK_AGENT_GUEST_PATH, "--help"],
                "target_acp_fixture_smoke_mock_agent_help",
                log,
            )
            .await
        }
        .await;

        if let Err(error) = run_ssh_command(
            &endpoint,
            &["rm", "-rf", remote_dir.as_str()],
            "target_acp_fixture_cleanup_remote_tmp",
            log,
        )
        .await
        {
            log.record(format!(
                "target_acp_fixture_cleanup_remote_tmp_error={error}"
            ));
        }

        install_result.with_context(|| {
            format!(
                "install deterministic ACP mock-agent fixture into scoped QEMU VM `{vm_id}`; {}",
                log.context()
            )
        })
    }
}

pub fn live_image_path(log: &mut TestLog) -> Result<Option<PathBuf>> {
    if let Some(path) = std::env::var_os(LIVE_IMAGE_ENV).map(PathBuf::from) {
        return validate_image_env(LIVE_IMAGE_ENV, path, log).map(Some);
    }

    if let Some(path) = std::env::var_os(LEGACY_LIVE_IMAGE_ENV).map(PathBuf::from) {
        return validate_image_env(LEGACY_LIVE_IMAGE_ENV, path, log).map(Some);
    }

    log.record(format!("SKIP: {LIVE_IMAGE_SKIP_REASON}; {}", log.context()));
    Ok(None)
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

pub async fn wait_for_target_health_with_handle(
    target_rest_url: &str,
    log: &TestLogHandle,
) -> Result<()> {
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

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn write_nix_store_closure_export(
    binaries: &[PathBuf],
    closure_export: &Path,
    log: &mut TestLog,
) -> Result<()> {
    let direct_store_roots = direct_nix_store_roots_for_binaries(binaries, log)?;
    let closure_roots = nix_store_runtime_closure(&direct_store_roots, log)?;
    let output = StdCommand::new("nix-store")
        .arg("--export")
        .args(&closure_roots)
        .reliable_output()
        .context("execute nix-store --export for local-VM target ACP runtime closure")?;
    log.record(format!("nix_store_export_status={}", output.status));
    log.record(format!(
        "nix_store_export_stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    ));
    if !output.status.success() {
        bail!(
            "`nix-store --export` failed for local-VM target ACP runtime closure; stdout:\n{}\nstderr:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            log.context()
        );
    }
    fs::write(closure_export, output.stdout).with_context(|| {
        format!(
            "write Nix closure export {}; {}",
            closure_export.display(),
            log.context()
        )
    })?;
    let export_size = fs::metadata(closure_export).map(|metadata| metadata.len()).unwrap_or(0);
    log.record(format!("nix_store_export_size_bytes={export_size}"));
    Ok(())
}

fn direct_nix_store_roots_for_binaries(
    binaries: &[PathBuf],
    log: &mut TestLog,
) -> Result<Vec<String>> {
    let mut roots = std::collections::BTreeSet::new();
    for binary in binaries {
        let output = StdCommand::new("ldd")
            .arg(binary)
            .reliable_output()
            .with_context(|| format!("execute ldd for {}", binary.display()))?;
        log.record(format!(
            "ldd_status binary={} status={}",
            binary.display(),
            output.status
        ));
        if !output.status.success() {
            bail!(
                "`ldd {}` failed while discovering runtime closure; stdout:\n{}\nstderr:\n{}\n{}",
                binary.display(),
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                log.context()
            );
        }
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            for token in line.split_whitespace() {
                if let Some(root) = nix_store_root(token) {
                    roots.insert(root);
                }
            }
        }
    }
    if roots.is_empty() {
        bail!(
            "no Nix store runtime dependencies found for local-VM target ACP fixture; {}",
            log.context()
        );
    }
    let roots = roots.into_iter().collect::<Vec<_>>();
    log.record(format!(
        "direct_nix_store_roots_count={} roots={:?}",
        roots.len(),
        roots
    ));
    Ok(roots)
}

fn nix_store_root(path: &str) -> Option<String> {
    let text = path.trim_end_matches(':');
    let marker = "/nix/store/";
    let start = text.find(marker)?;
    let rest = &text[start + marker.len()..];
    let first = rest.split('/').next()?;
    if first.is_empty() {
        None
    } else {
        Some(format!("/nix/store/{first}"))
    }
}

fn nix_store_runtime_closure(roots: &[String], log: &mut TestLog) -> Result<Vec<String>> {
    let output = StdCommand::new("nix-store")
        .arg("-qR")
        .args(roots)
        .reliable_output()
        .context("execute nix-store -qR for local-VM target ACP runtime closure")?;
    log.record(format!("nix_store_closure_status={}", output.status));
    if !output.status.success() {
        bail!(
            "`nix-store -qR` failed for local-VM target ACP runtime closure; stdout:\n{}\nstderr:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
            log.context()
        );
    }
    let mut closure_roots = String::from_utf8(output.stdout)
        .context("nix-store -qR output was not valid UTF-8")?
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(ToOwned::to_owned)
        .collect::<Vec<_>>();
    closure_roots.sort();
    closure_roots.dedup();
    log.record(format!("nix_store_closure_count={}", closure_roots.len()));
    Ok(closure_roots)
}

async fn run_ssh_command(
    endpoint: &SshEndpoint,
    remote_args: &[&str],
    label: &str,
    log: &TestLogHandle,
) -> Result<()> {
    log.record(format!(
        "{label}_ssh_target={}@{}:{} args={remote_args:?}",
        endpoint.user, endpoint.host, endpoint.port
    ));
    let mut command = Command::new("ssh");
    apply_ssh_options(&mut command, endpoint, "-p");
    command.arg(format!("{}@{}", endpoint.user, endpoint.host));
    command.arg(shell_command(remote_args));
    run_logged_command(command, label, log).await
}

async fn scp_to_guest(
    endpoint: &SshEndpoint,
    source: &Path,
    remote_path: &str,
    label: &str,
    log: &TestLogHandle,
) -> Result<()> {
    log.record(format!(
        "{label}_scp_target={} -> {}@{}:{}:{}",
        source.display(),
        endpoint.user,
        endpoint.host,
        endpoint.port,
        remote_path
    ));
    let mut command = Command::new("scp");
    apply_ssh_options(&mut command, endpoint, "-P");
    command.arg(source);
    command.arg(format!("{}@{}:{remote_path}", endpoint.user, endpoint.host));
    run_logged_command(command, label, log).await
}

fn apply_ssh_options(command: &mut Command, endpoint: &SshEndpoint, port_flag: &str) {
    command.arg(port_flag).arg(endpoint.port.to_string()).args([
        "-o",
        "BatchMode=yes",
        "-o",
        "StrictHostKeyChecking=no",
        "-o",
        "UserKnownHostsFile=/dev/null",
        "-o",
        "LogLevel=ERROR",
        "-o",
        "ConnectTimeout=10",
    ]);
    if let Some(identity_file) = &endpoint.identity_file {
        command.arg("-i").arg(identity_file).args(["-o", "IdentitiesOnly=yes"]);
    }
}

fn shell_command(args: &[&str]) -> String {
    args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ")
}

fn shell_quote(arg: &str) -> String {
    if !arg.is_empty()
        && arg.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(byte, b'/' | b'.' | b'_' | b'-' | b':' | b'=' | b'+' | b',')
        })
    {
        return arg.to_string();
    }
    format!("'{}'", arg.replace('\'', r#"'\''"#))
}

async fn run_logged_command(mut command: Command, label: &str, log: &TestLogHandle) -> Result<()> {
    let output = command
        .output()
        .await
        .with_context(|| format!("spawn `{label}` command; {}", log.context()))?;
    log.record(format!("{label}_status={}", output.status));
    log.record(format!(
        "{label}_stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    ));
    log.record(format!(
        "{label}_stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    ));
    if !output.status.success() {
        bail!("`{label}` failed with {}; {}", output.status, log.context());
    }
    Ok(())
}

fn log_size(path: &Path) -> u64 {
    fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}
