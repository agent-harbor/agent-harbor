// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Live smoke coverage for the devcontainer/OCI provider-native launcher.
//!
//! This test intentionally requires a working Docker or Podman runtime. A
//! graceful runtime-unavailable skip would not validate the M66 live launcher
//! path this file exists to cover.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write as _;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use ah_core::WorkingCopyMode;
use ah_devcontainer::bootstrap::BootstrapConfig;
use ah_domain_types::starting_point::{ProviderNativeArtifactRef, StartingPointArtifactKind};
use ah_local_db::TenantContext;
use ah_rest_api_contract::RuntimeType;
use ah_rest_server::devcontainer_image_launcher::DevcontainerOciImageLauncher;
use ah_rest_server::starting_point_image_launcher::{
    ProviderNativeImageLaunchHandoff, ProviderNativeImageLaunchRequest, ProviderNativeImageLauncher,
};
use anyhow::{Context, Result, bail};

const DOCKERFILE: &str = r#"FROM busybox:1.36.1
RUN mkdir -p /usr/local/bin /workspace /tmp/ah-web-root/api/v1
COPY ah /usr/local/bin/ah
COPY wget /usr/local/bin/wget
COPY nohup /usr/local/bin/nohup
RUN chmod +x /usr/local/bin/ah /usr/local/bin/wget /usr/local/bin/nohup
ENV PATH="/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
WORKDIR /workspace
"#;

const AH_SHIM: &str = r#"#!/bin/sh
set -eu

if [ "$#" -ge 1 ] && [ "$1" = "webui" ]; then
    shift
    host="0.0.0.0"
    port="9080"
    while [ "$#" -gt 0 ]; do
        case "$1" in
            --host)
                shift
                if [ "$#" -eq 0 ]; then
                    echo "missing --host value" >&2
                    exit 64
                fi
                host="$1"
                ;;
            --host=*)
                host="${1#--host=}"
                ;;
            --port)
                shift
                if [ "$#" -eq 0 ]; then
                    echo "missing --port value" >&2
                    exit 64
                fi
                port="$1"
                ;;
            --port=*)
                port="${1#--port=}"
                ;;
        esac
        shift || true
    done

    mkdir -p /tmp/ah-web-root/api/v1 /workspace
    printf '{"status":"ok"}\n' > /tmp/ah-web-root/api/v1/healthz
    exec busybox httpd -f -p "${host}:${port}" -h /tmp/ah-web-root
fi

if [ "$#" -ge 1 ] && [ "$1" = "health" ]; then
    shift
    if [ "$#" -eq 2 ] && [ "$1" = "--self-test" ] && [ "$2" = "--json" ]; then
        printf '{"passed":true,"message":"shim health ok"}\n'
        exit 0
    fi
fi

printf 'unsupported ah shim invocation:' >&2
for arg in "$@"; do
    printf ' [%s]' "$arg" >&2
done
printf '\n' >&2
exit 64
"#;

const WGET_SHIM: &str = r#"#!/bin/sh
set -eu

output="/dev/null"
url=""
while [ "$#" -gt 0 ]; do
    case "$1" in
        -q|--quiet)
            ;;
        -O)
            shift
            if [ "$#" -eq 0 ]; then
                exit 2
            fi
            output="$1"
            ;;
        -O*)
            output="${1#-O}"
            ;;
        --timeout=*|-T|--connect-timeout)
            if [ "$1" = "-T" ] || [ "$1" = "--connect-timeout" ]; then
                shift || true
            fi
            ;;
        --*)
            ;;
        -*)
            ;;
        *)
            url="$1"
            ;;
    esac
    shift || true
done

if [ -z "$url" ]; then
    exit 2
fi

exec busybox wget -q -O "$output" "$url"
"#;

const NOHUP_SHIM: &str = r#"#!/bin/sh
trap '' HUP
exec "$@"
"#;

struct TestLog {
    path: PathBuf,
    file: fs::File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let log_dir = PathBuf::from("target")
            .join("test-logs")
            .join("ah-rest-server")
            .join("devcontainer-image-launcher-live");
        fs::create_dir_all(&log_dir).expect("create test log directory");
        let path = log_dir.join(format!("{}-{}.log", test_name, uuid::Uuid::new_v4()));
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

struct ImageCleanupGuard {
    runtime: String,
    image_tag: String,
}

impl Drop for ImageCleanupGuard {
    fn drop(&mut self) {
        let _ = Command::new(&self.runtime)
            .args(["image", "rm", "-f", &self.image_tag])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

struct ContainerCleanupGuard {
    runtime: String,
    container_name: Option<String>,
}

impl Drop for ContainerCleanupGuard {
    fn drop(&mut self) {
        let Some(container_name) = &self.container_name else {
            return;
        };
        let _ = Command::new(&self.runtime)
            .args(["rm", "-f", container_name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn devcontainer_oci_image_launcher_live_smoke_launches_rest_and_cleans_container()
-> Result<()> {
    let mut log = TestLog::new(
        "devcontainer_oci_image_launcher_live_smoke_launches_rest_and_cleans_container",
    );
    let runtime = detect_runtime_binary().with_context(|| {
        format!(
            "live smoke requires working Docker or Podman; {}",
            log.context()
        )
    })?;
    log.record(format!("runtime={runtime}"));

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let image_tag = format!("agent-harbor-devcontainer-live-smoke:{run_id}");
    let session_id = format!("live-devcontainer-oci-{run_id}");
    let access_point_port = reserve_loopback_port()?;
    log.record(format!(
        "run_id={run_id} image_tag={image_tag} session_id={session_id} access_point_port={access_point_port}"
    ));

    let build_context = tempfile::tempdir().context("create image build context")?;
    write_image_context(build_context.path()).context("write live smoke image context")?;
    build_image(runtime, &image_tag, build_context.path(), &mut log)?;
    let _image_guard = ImageCleanupGuard {
        runtime: runtime.to_string(),
        image_tag: image_tag.clone(),
    };

    let source_workspace = tempfile::tempdir().context("create source workspace")?;
    let launcher = DevcontainerOciImageLauncher::new().with_bootstrap_config(BootstrapConfig {
        access_point_port,
        ..BootstrapConfig::default()
    });
    let registry = launcher.retained_launch_registry();

    let outcome = launcher
        .launch_image_starting_point(ProviderNativeImageLaunchRequest {
            session_id: Some(session_id.clone()),
            tenant: TenantContext::default(),
            project_id: Some("live-devcontainer-launcher-smoke".to_string()),
            runtime_type: RuntimeType::Devcontainer,
            source_workspace_path: source_workspace.path().to_path_buf(),
            working_copy_mode: WorkingCopyMode::Isolated,
            selected_starting_point_id: format!("sp-live-{run_id}"),
            selected_artifact_id: format!("artifact-live-{run_id}"),
            artifact_kind: StartingPointArtifactKind::OciImage,
            provider_ref: ProviderNativeArtifactRef {
                provider: runtime.to_string(),
                reference: image_tag.clone(),
                metadata: BTreeMap::new(),
            },
        })
        .await
        .with_context(|| format!("live launcher smoke launch failed; {}", log.context()))?;
    log.record(format!("outcome={outcome:?}"));

    let delta_apply_rest_url = outcome.delta_apply_rest_url.clone();
    let (target_rest_url, target_workspace_identity) = match outcome.handoff {
        ProviderNativeImageLaunchHandoff::RemoteRestAccessPoint {
            target_rest_url,
            target_workspace_identity,
        } => (target_rest_url, target_workspace_identity),
        handoff => bail!(
            "expected RemoteRestAccessPoint handoff, got {handoff:?}; {}",
            log.context()
        ),
    };
    assert_eq!(target_workspace_identity, "/workspace", "{}", log.context());
    assert_eq!(
        delta_apply_rest_url.as_deref(),
        Some(target_rest_url.as_str()),
        "{}",
        log.context()
    );

    let infos = registry.launch_infos().await;
    assert_eq!(infos.len(), 1, "{}", log.context());
    let info = &infos[0];
    log.record(format!("retained_launch_info={info:?}"));
    let mut container_guard = ContainerCleanupGuard {
        runtime: runtime.to_string(),
        container_name: Some(info.container_name.clone()),
    };
    assert_eq!(info.launch_id, session_id, "{}", log.context());
    assert_eq!(
        info.session_id.as_deref(),
        Some(session_id.as_str()),
        "{}",
        log.context()
    );
    assert_eq!(info.image_reference, image_tag, "{}", log.context());
    assert_eq!(info.target_rest_url, target_rest_url, "{}", log.context());
    assert_eq!(
        info.target_workspace_identity,
        "/workspace",
        "{}",
        log.context()
    );
    assert!(
        container_exists(runtime, &info.container_name)?,
        "retained launch container should exist before cleanup. {}",
        log.context()
    );

    let health_url = format!("{target_rest_url}/api/v1/healthz");
    let response = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .context("build reqwest client")?
        .get(&health_url)
        .send()
        .await
        .with_context(|| format!("GET {health_url} failed; {}", log.context()))?;
    log.record(format!("host_health_status={}", response.status()));
    assert!(
        response.status().is_success(),
        "host health endpoint should be reachable at {health_url}. {}",
        log.context()
    );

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
        wait_for_container_absent(runtime, info.container_name.as_str()).await?,
        "launch container should be gone after cleanup_image_launch. {}",
        log.context()
    );
    container_guard.container_name = None;

    Ok(())
}

fn detect_runtime_binary() -> Result<&'static str> {
    if runtime_available("docker") {
        return Ok("docker");
    }
    if runtime_available("podman") {
        return Ok("podman");
    }
    bail!("neither `docker info` nor `podman info` succeeded")
}

fn runtime_available(binary: &str) -> bool {
    Command::new(binary)
        .arg("info")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn reserve_loopback_port() -> Result<u16> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).context("reserve loopback access-point port")?;
    Ok(listener.local_addr()?.port())
}

fn write_image_context(context: &Path) -> Result<()> {
    fs::write(context.join("Dockerfile"), DOCKERFILE)?;
    fs::write(context.join("ah"), AH_SHIM)?;
    fs::write(context.join("wget"), WGET_SHIM)?;
    fs::write(context.join("nohup"), NOHUP_SHIM)?;
    Ok(())
}

fn build_image(runtime: &str, image_tag: &str, context: &Path, log: &mut TestLog) -> Result<()> {
    let output = Command::new(runtime)
        .args(["build", "-t", image_tag])
        .arg(context)
        .output()
        .with_context(|| format!("failed to execute `{runtime} build`"))?;
    log.record(format!("build_status={}", output.status));
    log.record(format!(
        "build_stdout:\n{}",
        String::from_utf8_lossy(&output.stdout)
    ));
    log.record(format!(
        "build_stderr:\n{}",
        String::from_utf8_lossy(&output.stderr)
    ));
    if !output.status.success() {
        bail!(
            "`{runtime} build -t {image_tag} {}` failed; {}",
            context.display(),
            log.context()
        );
    }
    Ok(())
}

fn container_exists(runtime: &str, container_name: &str) -> Result<bool> {
    let status = Command::new(runtime)
        .args(["container", "inspect", container_name])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .with_context(|| format!("failed to inspect container `{container_name}`"))?;
    Ok(status.success())
}

async fn wait_for_container_absent(runtime: &str, container_name: &str) -> Result<bool> {
    for _ in 0..20 {
        if !container_exists(runtime, container_name)? {
            return Ok(true);
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Ok(false)
}
