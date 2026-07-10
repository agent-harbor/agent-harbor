// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SC2 smoke test: `ah server start` hosts both the REST listener and
//! the fleet QUIC service in one process, sharing an in-process SVID
//! CA.
//!
//! The test is intentionally minimal: it spawns the `ah` binary with
//! `--rest-port 0 --fleet-listen 127.0.0.1:0` plus a no-op ACP agent
//! command, polls the published PID file until the REST endpoint is
//! advertised, and verifies that:
//!
//! 1. The REST `/api/v1/healthz` endpoint responds with 200 (proves the
//!    REST listener bound and the AppState came up under the unified
//!    runtime).
//! 2. The advertised TCP port is reachable (proves the fleet QUIC
//!    listener does not steal the REST port, i.e. both services live in
//!    the same process and do not collide).
//!
//! We do NOT exercise the QUIC enrollment / executor handshake here —
//! the existing `fleet_e2e_test.rs` already drives the full executor
//! lifecycle. This test guards the SC2 invariant: a single
//! `ah server start` invocation brings up both endpoints.

#![cfg(unix)]
#![allow(clippy::disallowed_methods)]
#![allow(clippy::print_stderr)]

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_cli::daemon::DaemonPidFile;
use ah_cloud_vm::mock_http::{CannedResponse, CapturedRequest, Method, MockServer};
use anyhow::{Context, Result, bail};

/// Generous readiness budget. The daemon's first start opens the
/// SQLite DB + runs migrations + binds sockets; under parallel test
/// load this routinely takes tens of seconds (see daemon_rest.rs for
/// the same rationale).
const READY_TIMEOUT: Duration = Duration::from_secs(180);

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn create(test_name: &str) -> Result<Self> {
        let dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-cli")
            .join("server-start-hosts-rest-and-fleet");
        std::fs::create_dir_all(&dir).context("create test log directory")?;
        let path = dir.join(format!("{test_name}-{}.log", uuid::Uuid::new_v4()));
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&path)
            .with_context(|| format!("create test log {}", path.display()))?;
        writeln!(file, "test={test_name}")?;
        writeln!(file, "log={}", path.display())?;
        Ok(Self { path, file })
    }

    fn record(&mut self, line: impl AsRef<str>) -> Result<()> {
        writeln!(self.file, "{}", line.as_ref()).context("write test log")
    }

    fn context(&self) -> String {
        format!(
            "log={} ({} bytes)",
            self.path.display(),
            log_size(&self.path)
        )
    }

    fn clone_for_stdio(&self) -> Result<Stdio> {
        Ok(Stdio::from(self.file.try_clone().with_context(|| {
            format!("clone test log {}", self.path.display())
        })?))
    }
}

fn log_size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|metadata| metadata.len()).unwrap_or(0)
}

fn ah_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_ah"))
}

fn remove_inherited_cloud_env(cmd: &mut Command) {
    for key in [
        "AWS_ACCESS_KEY_ID",
        "AWS_CONFIG_FILE",
        "AWS_CONTAINER_CREDENTIALS_FULL_URI",
        "AWS_CONTAINER_CREDENTIALS_RELATIVE_URI",
        "AWS_DEFAULT_REGION",
        "AWS_EC2_ENDPOINT",
        "AWS_REGION",
        "AWS_ROLE_ARN",
        "AWS_ROLE_SESSION_NAME",
        "AWS_SECRET_ACCESS_KEY",
        "AWS_SHARED_CREDENTIALS_FILE",
        "AWS_SESSION_TOKEN",
        "AWS_WEB_IDENTITY_TOKEN_FILE",
        "AWS_PROFILE",
        "GOOGLE_APPLICATION_CREDENTIALS",
        "GOOGLE_OAUTH_ACCESS_TOKEN",
        "GOOGLE_CLOUD_PROJECT",
        "GCP_BEARER_TOKEN",
        "GCP_COMPUTE_ENDPOINT",
        "GCP_PROJECT",
        "GCP_ZONE",
        "AZURE_CLIENT_ID",
        "AZURE_CLIENT_SECRET",
        "AZURE_ENDPOINT",
        "AZURE_LOCATION",
        "AZURE_SUBSCRIPTION_ID",
        "AZURE_TENANT_ID",
        "AZURE_RESOURCE_GROUP",
        "AZURE_ACCESS_TOKEN",
        "OCI_ENDPOINT",
        "OCI_TENANCY_OCID",
        "OCI_COMPARTMENT_OCID",
        "OCI_REGION",
        "HCLOUD_ENDPOINT",
        "HCLOUD_LOCATION",
        "HCLOUD_TOKEN",
        "OVH_APPLICATION_KEY",
        "OVH_APPLICATION_SECRET",
        "OVH_CONSUMER_KEY",
        "OVH_ENDPOINT",
        "OVH_PROJECT_ID",
        "OVH_REGION",
        "OS_AUTH_URL",
        "OS_NOVA_ENDPOINT",
        "OS_PROJECT_NAME",
        "OS_REGION_NAME",
        "OS_USERNAME",
        "OS_PASSWORD",
        "KUBE_API_SERVER",
        "KUBERNETES_SERVICE_HOST",
        "KUBE_NAMESPACE",
        "KUBE_TOKEN",
        "NOMAD_DC",
        "NOMAD_DRIVER",
        "NOMAD_TOKEN",
        "DO_TOKEN",
        "AH_CLOUD_REGION",
        "AH_DAEMON_PAYLOAD_VERSION",
        "AH_DAEMON_UPGRADE_REBIND_DELAY_MS",
        "AH_PREWARM_CLOUD",
        "AH_PUBLIC_BASE_URL",
        "AH_SAFETY_ACTION_STORE_DIR",
        "AH_SERVER_CA_PIN_SHA256",
        "AH_TENANT_HOURLY_BUDGET_USD",
        "AH_TOKEN_ENCRYPTION_KEY_PATH",
    ] {
        cmd.env_remove(key);
    }
}

async fn wait_for_pid_file_with_rest_and_fleet(
    path: &std::path::Path,
    timeout: Duration,
) -> Option<DaemonPidFile> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Ok(raw) = std::fs::read_to_string(path) {
            if let Ok(parsed) = serde_json::from_str::<DaemonPidFile>(&raw) {
                if parsed.rest.is_some() && parsed.fleet.is_some() {
                    return Some(parsed);
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    None
}

async fn wait_for_health_ok(host: &str, port: u16, timeout: Duration) -> Result<()> {
    let url = format!("http://{host}:{port}/api/v1/healthz");
    let deadline = Instant::now() + timeout;
    let mut last_err: Option<String> = None;
    while Instant::now() < deadline {
        match reqwest::get(&url).await {
            Ok(resp) if resp.status().is_success() => return Ok(()),
            Ok(resp) => {
                last_err = Some(format!("status {}", resp.status()));
            }
            Err(err) => {
                last_err = Some(err.to_string());
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    bail!("REST /api/v1/healthz never returned 200 at {url}: last_err={last_err:?}")
}

async fn wait_for_captured_requests<F>(
    server: &MockServer,
    timeout: Duration,
    predicate: F,
) -> Vec<CapturedRequest>
where
    F: Fn(&[CapturedRequest]) -> bool,
{
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let captured = server.captured();
        if predicate(&captured) {
            return captured;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    server.captured()
}

#[derive(Debug, Clone)]
struct MockDoDroplet {
    id: i64,
    name: String,
    status: String,
    tags: Vec<String>,
}

fn mock_do_droplet_json(droplet: &MockDoDroplet) -> serde_json::Value {
    serde_json::json!({
        "id": droplet.id,
        "name": droplet.name,
        "status": droplet.status,
        "tags": droplet.tags,
    })
}

fn captured_summary(requests: &[CapturedRequest]) -> String {
    requests
        .iter()
        .map(|request| {
            format!(
                "{:?} {} body={}B",
                request.method,
                request.uri,
                request.body.len()
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(target_os = "linux")]
fn write_executable(path: &Path, contents: &str) -> Result<()> {
    std::fs::write(path, contents).with_context(|| format!("write {}", path.display()))?;
    let mut permissions = std::fs::metadata(path)
        .with_context(|| format!("stat {}", path.display()))?
        .permissions();
    use std::os::unix::fs::PermissionsExt as _;
    permissions.set_mode(0o755);
    std::fs::set_permissions(path, permissions)
        .with_context(|| format!("chmod +x {}", path.display()))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn install_fake_qemu_toolchain(bin_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(bin_dir)
        .with_context(|| format!("create fake qemu bin dir {}", bin_dir.display()))?;

    write_executable(
        &bin_dir.join("qemu-img"),
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ -n "${AH_FAKE_QEMU_LOG:-}" ]; then
  {
    printf 'qemu-img'
    for arg in "$@"; do printf ' <%s>' "$arg"; done
    printf '\n'
  } >> "$AH_FAKE_QEMU_LOG"
fi
case "${1:-}" in
  create)
    out="${@: -1}"
    mkdir -p "$(dirname "$out")"
    printf 'fake qcow2\n' > "$out"
    ;;
  resize)
    ;;
  convert)
    out="${@: -1}"
    mkdir -p "$(dirname "$out")"
    printf 'fake qcow2\n' > "$out"
    ;;
  measure)
    printf '{"required":4096}\n'
    ;;
  snapshot)
    ;;
esac
"#,
    )?;

    write_executable(
        &bin_dir.join("cloud-localds"),
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ -n "${AH_FAKE_QEMU_LOG:-}" ]; then
  {
    printf 'cloud-localds'
    for arg in "$@"; do printf ' <%s>' "$arg"; done
    printf '\n'
  } >> "$AH_FAKE_QEMU_LOG"
fi
out="${1:?missing output iso path}"
mkdir -p "$(dirname "$out")"
printf 'fake nocloud iso\n' > "$out"
"#,
    )?;

    write_executable(
        &bin_dir.join("ssh"),
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ -n "${AH_FAKE_QEMU_LOG:-}" ]; then
  {
    printf 'ssh'
    for arg in "$@"; do printf ' <%s>' "$arg"; done
    printf '\n'
  } >> "$AH_FAKE_QEMU_LOG"
fi
exit 0
"#,
    )?;

    let qemu_system = if cfg!(target_arch = "aarch64") {
        "qemu-system-aarch64"
    } else {
        "qemu-system-x86_64"
    };
    write_executable(
        &bin_dir.join(qemu_system),
        r#"#!/usr/bin/env bash
set -euo pipefail
if [ -n "${AH_FAKE_QEMU_LOG:-}" ]; then
  {
    printf 'qemu-system'
    for arg in "$@"; do printf ' <%s>' "$arg"; done
    printf '\n'
  } >> "$AH_FAKE_QEMU_LOG"
fi
pidfile=""
serial=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -pidfile)
      shift
      pidfile="${1:-}"
      ;;
    -serial)
      shift
      serial="${1:-}"
      ;;
  esac
  shift || true
done
if [ -z "$pidfile" ]; then
  echo "fake qemu-system: missing -pidfile" >&2
  exit 2
fi
mkdir -p "$(dirname "$pidfile")"
if [[ "$serial" == file:* ]]; then
  serial_path="${serial#file:}"
  mkdir -p "$(dirname "$serial_path")"
  printf 'fake qemu serial\n' > "$serial_path"
fi
(
  exec -a "$(basename "$0")" bash -c 'trap "exit 0" TERM INT; while :; do read -r -t 3600 _ || true; done' ignored -pidfile "$pidfile"
) >/dev/null 2>&1 </dev/null &
child=$!
printf '%s\n' "$child" > "$pidfile"
exit 0
"#,
    )?;

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_start_hosts_rest_and_fleet() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path();
    let acp_uds = ah_home.join("acp.sock");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = ah_home.join("daemon.sock");
    let socket_dir = ah_home.join("sockets");
    let daemon_db = ah_home.join("daemon.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;

    // Spawn `ah server start` with REST + fleet auto-allocated. We
    // also pass a single dummy ACP agent command so the access-point
    // doesn't bail out of `build_agent_commands` for lack of agents.
    // `--acp-standard-agents=false` keeps the test hermetic; explicit
    // tmpdir-rooted UDS paths keep us from colliding with the
    // platform-default `~/Library/Caches/io.agentharbor/daemon.sock`
    // that sibling tests may still own briefly during teardown.
    let mut cmd = Command::new(ah_bin());
    cmd.arg("server")
        .arg("start")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg("127.0.0.1:0")
        .arg("--acp-standard-agents=false")
        .arg("--acp-agent-cmd")
        .arg("/bin/echo")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        // Run without recording aggregator-side bots/Telegram noise.
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    let child = cmd.spawn().context("spawn ah server start")?;

    // Cleanup guard: if we panic before the explicit kill, the OS will
    // still SIGKILL on drop.
    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut guard = Guard(Some(child));

    let pid = wait_for_pid_file_with_rest_and_fleet(&pid_file, READY_TIMEOUT)
        .await
        .context("PID file with REST and fleet endpoints should appear within readiness budget")?;
    let rest = pid.rest.clone().context("PID file should carry a REST endpoint")?;
    let fleet = pid.fleet.clone().context("PID file should carry a fleet endpoint")?;
    eprintln!(
        "ah server start published REST endpoint: {}:{}",
        rest.host, rest.port
    );
    eprintln!(
        "ah server start published fleet endpoint: {}:{}",
        fleet.host, fleet.port
    );

    // Verify REST is reachable.
    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .context("REST health endpoint must respond")?;

    // Cleanly terminate and reap.
    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    // Drop guard explicitly so we don't double-kill in the impl.
    drop(guard);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_start_no_access_point_loop_hosts_rest_and_fleet() -> Result<()> {
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path();
    let acp_uds = ah_home.join("daemon-acp.sock");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = ah_home.join("daemon.sock");
    let socket_dir = ah_home.join("sockets");
    let daemon_db = ah_home.join("daemon.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;

    let mut cmd = Command::new(ah_bin());
    cmd.arg("server")
        .arg("start")
        .arg("--no-access-point-loop")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg("127.0.0.1:0")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());

    let child = cmd.spawn().context("spawn ah server start daemon-mode fleet")?;

    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut guard = Guard(Some(child));

    let pid = wait_for_pid_file_with_rest_and_fleet(&pid_file, READY_TIMEOUT).await.context(
        "daemon-mode PID file with REST and fleet endpoints should appear within readiness budget",
    )?;
    let rest = pid.rest.clone().context("PID file should carry a REST endpoint")?;
    let fleet = pid.fleet.clone().context("PID file should carry a fleet endpoint")?;
    assert_eq!(
        pid.acp_sock.as_deref(),
        Some(acp_uds.as_path()),
        "daemon-mode --acp-uds should scope the ACP bridge socket"
    );
    eprintln!(
        "ah server start daemon-mode published REST endpoint: {}:{}",
        rest.host, rest.port
    );
    eprintln!(
        "ah server start daemon-mode published fleet endpoint: {}:{}",
        fleet.host, fleet.port
    );

    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .context("daemon-mode REST health endpoint must respond")?;

    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    drop(guard);

    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_start_qemu_launch_times_out_and_destroys_fake_vm_filesystem() -> Result<()> {
    const VM_NAME: &str = "qemu-timeout-vm";

    let mut log =
        TestLog::create("server_start_qemu_launch_times_out_and_destroys_fake_vm_filesystem")?;
    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path().join("ah-home");
    let home_dir = tmp.path().join("home");
    let fake_bin = tmp.path().join("fake-bin");
    let fake_qemu_log = tmp.path().join("fake-qemu.log");
    let base_image = tmp.path().join("agent-harbor-starting-point.qcow2");
    let activation_store = tmp.path().join("activation-store");
    let runner_root = tmp.path().join("activation-runner-root");
    let acp_uds = ah_home.join("acp.sock");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = ah_home.join("daemon.sock");
    let socket_dir = ah_home.join("sockets");
    let daemon_db = ah_home.join("daemon.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;
    std::fs::create_dir_all(&home_dir).context("create per-test HOME")?;
    std::fs::create_dir_all(&runner_root).context("create activation runner root")?;
    let live_references_dir = activation_store.join("live-references");
    std::fs::create_dir_all(&live_references_dir).context("create live references dir")?;
    let live_reference = serde_json::json!({
        "schema_version": 1,
        "reference_id": "server-start-qemu-launch-test-runner",
        "kind": "runner",
        "pid": std::process::id(),
        "runtime_root": {
            "root": runner_root.to_string_lossy(),
            "source": {
                "activation_store_version": {
                    "version": "server-start-qemu-launch-test"
                }
            },
            "gc_root": null
        },
        "created_at_unix_seconds": 0,
        "metadata": {}
    });
    std::fs::write(
        live_references_dir.join("server-start-qemu-launch-test-runner"),
        serde_json::to_vec_pretty(&live_reference).context("encode live runner reference")?,
    )
    .context("seed live runner reference")?;
    std::fs::write(&base_image, b"fake starting point qcow2\n")
        .with_context(|| format!("write base image {}", base_image.display()))?;
    install_fake_qemu_toolchain(&fake_bin)?;
    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let mut path_entries = vec![fake_bin.clone()];
    path_entries.extend(std::env::split_paths(&old_path));
    let path_env = std::env::join_paths(path_entries).context("join fake PATH")?;

    log.record(format!("ah_home={}", ah_home.display()))?;
    log.record(format!("home_dir={}", home_dir.display()))?;
    log.record(format!("fake_bin={}", fake_bin.display()))?;
    log.record(format!("base_image={}", base_image.display()))?;
    log.record(format!("activation_store={}", activation_store.display()))?;
    log.record(format!("fake_qemu_log={}", fake_qemu_log.display()))?;

    let stdout = log.clone_for_stdio()?;
    let stderr = log.clone_for_stdio()?;
    let mut cmd = Command::new(ah_bin());
    remove_inherited_cloud_env(&mut cmd);
    cmd.arg("server")
        .arg("start")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg("127.0.0.1:0")
        .arg("--acp-standard-agents=false")
        .arg("--acp-agent-cmd")
        .arg("/bin/echo")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("PATH", path_env)
        .env("HOME", &home_dir)
        .env("AH_HOME", &ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        .env("AH_ACTIVATION_STORE", &activation_store)
        .env("AH_SAFETY_ACTION_STORE_DIR", ah_home.join("safety-actions"))
        .env("AH_FAKE_QEMU_LOG", &fake_qemu_log)
        .env("AH_NODE_ID", "server-start-qemu-launch-test")
        .env("AH_OPERATIONS_WORKER_INTERVAL_SECS", "1")
        .env("AH_RECONCILE_INTERVAL_SECS", "300")
        .env("AH_PRESENCE_CHECKPOINT_INTERVAL_SECS", "300")
        .env("AH_PREWARM_ENABLED", "false")
        .env("AH_VM_SESSION_CPUS", "1")
        .env("AH_VM_SESSION_MEMORY_MB", "512")
        .env("AH_VM_SESSION_DISK_GB", "1")
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .env_remove("AH_PLACEMENT_FLEET")
        .env_remove("AH_VM_BASE_IMAGE")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);

    let child = cmd
        .spawn()
        .with_context(|| format!("spawn ah server start; {}", log.context()))?;

    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut guard = Guard(Some(child));

    let pid = match wait_for_pid_file_with_rest_and_fleet(&pid_file, READY_TIMEOUT).await {
        Some(pid) => pid,
        None => {
            let child_status = guard.0.as_mut().and_then(|child| child.try_wait().ok()).flatten();
            log.record(format!("child_status_after_ready_timeout={child_status:?}"))?;
            bail!(
                "PID file with REST and fleet endpoints should appear within readiness budget; {}",
                log.context()
            );
        }
    };
    let rest = pid
        .rest
        .clone()
        .with_context(|| format!("PID file should carry a REST endpoint; {}", log.context()))?;
    let fleet = pid
        .fleet
        .clone()
        .with_context(|| format!("PID file should carry a fleet endpoint; {}", log.context()))?;
    log.record(format!("rest_endpoint={}:{}", rest.host, rest.port))?;
    log.record(format!("fleet_endpoint={}:{}", fleet.host, fleet.port))?;

    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .with_context(|| format!("REST health endpoint must respond; {}", log.context()))?;

    let rest_base_url = format!("http://{}:{}", rest.host, rest.port);
    let fleet_url = format!("https://{}:{}", fleet.host, fleet.port);
    let launch_body = serde_json::json!({
        "vm_orchestrator": "qemu",
        "vm_name": VM_NAME,
        "allow_kvm": true,
        "base_image": base_image.to_string_lossy(),
        "agent": "codex",
        "prompt": "fake QEMU never enrolls in this production-path test",
        "server_url": rest_base_url.clone(),
        "owner_rest_base_url": rest_base_url.clone(),
        "fleet_url": fleet_url,
        "server_ca_pin_sha256": "",
        "project_id": "ah-local-default",
        "enrollment_timeout_ms": 2_000,
    });
    log.record(format!("launch_body={launch_body}"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .context("build reqwest client")?;
    let response = client
        .post(format!("{rest_base_url}/api/v1/vm-sessions/launch"))
        .json(&launch_body)
        .send()
        .await
        .with_context(|| format!("POST vm-sessions/launch; {}", log.context()))?;
    let http_status = response.status();
    let response_body: serde_json::Value = response
        .json()
        .await
        .with_context(|| format!("decode launch response; {}", log.context()))?;
    log.record(format!(
        "launch_response_status={http_status} body={response_body}"
    ))?;

    assert_eq!(
        http_status.as_u16(),
        200,
        "QEMU launch request should return 200 with structured status; body={response_body}; {}",
        log.context()
    );
    assert_eq!(
        response_body.get("status").and_then(|value| value.as_str()),
        Some("timeout"),
        "fake QEMU never enrolls, so the production launch path should time out; body={response_body}; {}",
        log.context()
    );

    let fake_log = std::fs::read_to_string(&fake_qemu_log).with_context(|| {
        format!(
            "read fake qemu log {}; {}",
            fake_qemu_log.display(),
            log.context()
        )
    })?;
    log.record(format!("fake_qemu_log_contents={fake_log:?}"))?;
    assert!(
        fake_log.contains("qemu-img <create>")
            && fake_log.contains("disk.qcow2")
            && fake_log.contains("cloud-localds")
            && fake_log.contains("qemu-system")
            && fake_log.contains("ssh"),
        "real QEMU orchestrator path must create disk/cloud-init, start the VM, and wait for SSH; fake_log={fake_log:?}; {}",
        log.context()
    );

    let qemu_root = home_dir.join(".ah-vm").join("qemu");
    let remaining_entries: Vec<PathBuf> = if qemu_root.exists() {
        std::fs::read_dir(&qemu_root)
            .with_context(|| format!("read qemu root {}", qemu_root.display()))?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .collect()
    } else {
        Vec::new()
    };
    assert!(
        remaining_entries.is_empty(),
        "terminal timeout teardown must delete the fake QEMU VM filesystem; remaining={remaining_entries:?}; {}",
        log.context()
    );

    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    drop(guard);

    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[serial_test::serial]
async fn server_start_digitalocean_launch_times_out_and_deletes_mock_vm() -> Result<()> {
    const VM_NAME: &str = "do-timeout-vm";
    const IMAGE: &str = "do-custom-image-123";
    const DROPLET_ID: i64 = 424_242;
    const DEPLOYMENT_ID: &str = "ah-test-do-launch";

    let mut log =
        TestLog::create("server_start_digitalocean_launch_times_out_and_deletes_mock_vm")?;

    let droplets: Arc<Mutex<BTreeMap<i64, MockDoDroplet>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let do_server = MockServer::start();
    log.record(format!("mock_do_base_url={}", do_server.base_url))?;

    {
        let droplets = droplets.clone();
        do_server.route(Method::Get, "/droplets", move |_req| {
            let droplets: Vec<serde_json::Value> =
                droplets.lock().unwrap().values().map(mock_do_droplet_json).collect();
            CannedResponse::ok_json(serde_json::json!({ "droplets": droplets }))
        });
    }
    {
        let droplets = droplets.clone();
        do_server.route(Method::Post, "/droplets", move |req| {
            let body: serde_json::Value =
                serde_json::from_slice(&req.body).unwrap_or(serde_json::Value::Null);
            let name = body
                .get("name")
                .and_then(|value| value.as_str())
                .unwrap_or("unnamed")
                .to_string();
            let tags = body
                .get("tags")
                .and_then(|value| value.as_array())
                .map(|values| {
                    values
                        .iter()
                        .filter_map(|value| value.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            droplets.lock().unwrap().insert(
                DROPLET_ID,
                MockDoDroplet {
                    id: DROPLET_ID,
                    name: name.clone(),
                    status: "active".to_string(),
                    tags: tags.clone(),
                },
            );
            CannedResponse::ok_json(serde_json::json!({
                "droplet": {
                    "id": DROPLET_ID,
                    "name": name,
                    "status": "new",
                    "tags": tags,
                }
            }))
        });
    }
    {
        let droplets = droplets.clone();
        do_server.route(Method::Delete, "/droplets/", move |req| {
            if let Some(id) =
                req.uri.strip_prefix("/droplets/").and_then(|value| value.parse::<i64>().ok())
            {
                droplets.lock().unwrap().remove(&id);
            }
            CannedResponse {
                status: 204,
                body: String::new(),
                content_type: "application/json",
            }
        });
    }

    let tmp = tempfile::tempdir().context("create tempdir")?;
    let ah_home = tmp.path();
    let acp_uds = ah_home.join("acp.sock");
    let pid_file = ah_home.join("daemon.pid");
    let control_sock = ah_home.join("daemon.sock");
    let socket_dir = ah_home.join("sockets");
    let daemon_db = ah_home.join("daemon.sqlite");
    std::fs::create_dir_all(&socket_dir).context("create per-test socket dir")?;
    log.record(format!("ah_home={}", ah_home.display()))?;
    log.record(format!("pid_file={}", pid_file.display()))?;
    log.record(format!("daemon_db={}", daemon_db.display()))?;

    let stdout = log.clone_for_stdio()?;
    let stderr = log.clone_for_stdio()?;
    let mut cmd = Command::new(ah_bin());
    remove_inherited_cloud_env(&mut cmd);
    cmd.arg("server")
        .arg("start")
        .arg("--rest-port")
        .arg("0")
        .arg("--fleet-listen")
        .arg("127.0.0.1:0")
        .arg("--acp-standard-agents=false")
        .arg("--acp-agent-cmd")
        .arg("/bin/echo")
        .arg("--acp-uds")
        .arg(&acp_uds)
        .env("AH_HOME", ah_home)
        .env("AH_DAEMON_PID_FILE", &pid_file)
        .env("AH_DAEMON_CONTROL_SOCK", &control_sock)
        .env("AH_DAEMON_DB_PATH", &daemon_db)
        .env("AH_SOCKET_DIR", &socket_dir)
        .env("AH_SAFETY_ACTION_STORE_DIR", ah_home.join("safety-actions"))
        .env("AH_DEPLOYMENT_ID", DEPLOYMENT_ID)
        .env("AH_NODE_ID", "server-start-do-launch-test")
        .env("AH_OPERATIONS_WORKER_INTERVAL_SECS", "1")
        .env("AH_RECONCILE_INTERVAL_SECS", "300")
        .env("AH_PRESENCE_CHECKPOINT_INTERVAL_SECS", "300")
        .env("AH_PREWARM_ENABLED", "false")
        .env("DIGITALOCEAN_TOKEN", "test-do-token")
        .env("DO_REGION", "nyc3")
        .env("DO_ENDPOINT", &do_server.base_url)
        .env("NOMAD_ADDR", "http://127.0.0.1:1")
        .env("RUST_BACKTRACE", "1")
        .env_remove("AH_PLATFORM_BOT_TOKEN")
        .env_remove("AH_PLATFORM_BOT_TOKEN_FILE")
        .env_remove("AH_PLACEMENT_FLEET")
        .stdin(Stdio::null())
        .stdout(stdout)
        .stderr(stderr);

    let child = cmd
        .spawn()
        .with_context(|| format!("spawn ah server start; {}", log.context()))?;

    struct Guard(Option<std::process::Child>);
    impl Drop for Guard {
        fn drop(&mut self) {
            if let Some(mut c) = self.0.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
    let mut guard = Guard(Some(child));

    let pid = match wait_for_pid_file_with_rest_and_fleet(&pid_file, READY_TIMEOUT).await {
        Some(pid) => pid,
        None => {
            let child_status = guard.0.as_mut().and_then(|child| child.try_wait().ok()).flatten();
            log.record(format!("child_status_after_ready_timeout={child_status:?}"))?;
            bail!(
                "PID file with REST and fleet endpoints should appear within readiness budget; {}",
                log.context()
            );
        }
    };
    let rest = pid
        .rest
        .clone()
        .with_context(|| format!("PID file should carry a REST endpoint; {}", log.context()))?;
    let fleet = pid
        .fleet
        .clone()
        .with_context(|| format!("PID file should carry a fleet endpoint; {}", log.context()))?;
    log.record(format!("rest_endpoint={}:{}", rest.host, rest.port))?;
    log.record(format!("fleet_endpoint={}:{}", fleet.host, fleet.port))?;

    wait_for_health_ok(&rest.host, rest.port, Duration::from_secs(30))
        .await
        .with_context(|| format!("REST health endpoint must respond; {}", log.context()))?;

    let rest_base_url = format!("http://{}:{}", rest.host, rest.port);
    let fleet_url = format!("https://{}:{}", fleet.host, fleet.port);
    let launch_body = serde_json::json!({
        "vm_orchestrator": "digitalocean",
        "vm_name": VM_NAME,
        "base_image": IMAGE,
        "agent": "codex",
        "prompt": "no executor will enroll in this test",
        "server_url": rest_base_url.clone(),
        "owner_rest_base_url": rest_base_url.clone(),
        "fleet_url": fleet_url,
        "server_ca_pin_sha256": "",
        "project_id": "ah-local-default",
        "enrollment_timeout_ms": 5_000,
    });
    log.record(format!("launch_body={launch_body}"))?;

    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .context("build reqwest client")?;
    let response = client
        .post(format!("{rest_base_url}/api/v1/vm-sessions/launch"))
        .json(&launch_body)
        .send()
        .await
        .with_context(|| format!("POST vm-sessions/launch; {}", log.context()))?;
    let http_status = response.status();
    let response_body: serde_json::Value = response
        .json()
        .await
        .with_context(|| format!("decode launch response; {}", log.context()))?;
    log.record(format!(
        "launch_response_status={http_status} body={response_body}"
    ))?;

    assert_eq!(
        http_status.as_u16(),
        200,
        "launch request should return 200 with structured status; body={response_body}; {}",
        log.context()
    );
    assert_eq!(
        response_body.get("status").and_then(|value| value.as_str()),
        Some("timeout"),
        "no executor enrolls, so the production launch path should time out; body={response_body}; {}",
        log.context()
    );

    let captured = wait_for_captured_requests(&do_server, Duration::from_secs(15), |requests| {
        requests
            .iter()
            .any(|request| request.method == Method::Delete && request.uri == "/droplets/424242")
    })
    .await;
    log.record(format!("mock_requests={}", captured_summary(&captured)))?;

    let post_requests: Vec<&CapturedRequest> = captured
        .iter()
        .filter(|request| request.method == Method::Post && request.uri == "/droplets")
        .collect();
    assert_eq!(
        post_requests.len(),
        1,
        "mock DigitalOcean API should see exactly one POST /droplets; captured={}; {}",
        captured_summary(&captured),
        log.context()
    );

    let post_body: serde_json::Value = serde_json::from_slice(&post_requests[0].body)
        .with_context(|| format!("decode POST /droplets body; {}", log.context()))?;
    log.record(format!("post_droplet_body={post_body}"))?;
    assert_eq!(
        post_body.get("image").and_then(|value| value.as_str()),
        Some(IMAGE),
        "POST /droplets must use the requested base_image; body={post_body}; {}",
        log.context()
    );

    let tags = post_body
        .get("tags")
        .and_then(|value| value.as_array())
        .with_context(|| format!("POST /droplets missing tags array; {}", log.context()))?;
    let tag_strings: Vec<&str> = tags.iter().filter_map(|value| value.as_str()).collect();
    let owner_tag = format!("ah-owner:{DEPLOYMENT_ID}");
    let vm_tag = format!("ah-vm-id:{VM_NAME}");
    assert!(
        tag_strings.contains(&owner_tag.as_str()),
        "POST /droplets must carry durable owner tag {owner_tag}; tags={tag_strings:?}; {}",
        log.context()
    );
    assert!(
        tag_strings.iter().any(|tag| tag.starts_with("ah-lease-id:lease-")),
        "POST /droplets must carry durable lease tag; tags={tag_strings:?}; {}",
        log.context()
    );
    assert!(
        tag_strings.contains(&vm_tag.as_str()),
        "POST /droplets must carry VM id tag {vm_tag}; tags={tag_strings:?}; {}",
        log.context()
    );

    let user_data = post_body
        .get("user_data")
        .and_then(|value| value.as_str())
        .with_context(|| format!("POST /droplets missing user_data; {}", log.context()))?;
    assert!(
        user_data.starts_with("#cloud-config\n"),
        "DigitalOcean bootstrap user_data should be cloud-init YAML; {}",
        log.context()
    );
    assert!(
        user_data.contains("/var/lib/ah/bootstrap.json")
            && user_data.contains(VM_NAME)
            && user_data.contains("server_url"),
        "DigitalOcean user_data should carry the AH bootstrap payload; {}",
        log.context()
    );

    let delete_count = captured
        .iter()
        .filter(|request| request.method == Method::Delete && request.uri == "/droplets/424242")
        .count();
    assert_eq!(
        delete_count,
        1,
        "terminal timeout teardown should delete the mock droplet once; captured={}; {}",
        captured_summary(&captured),
        log.context()
    );

    if let Some(mut c) = guard.0.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
    drop(guard);

    Ok(())
}
