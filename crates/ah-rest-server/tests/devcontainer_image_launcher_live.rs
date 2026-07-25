// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `support::devcontainer_live` helpers this test binary drives
// are unix-only (Unix-domain sockets, POSIX mode bits). Gate the
// whole test target on unix to keep the Windows workspace build
// green; there is no Windows equivalent of the devcontainer/local-VM
// live scenarios these tests exercise.
#![cfg(unix)]

//! Live smoke coverage for the devcontainer/OCI provider-native launcher.
//!
//! This test intentionally requires a working Docker or Podman runtime. A
//! graceful runtime-unavailable skip would not validate the M66 live launcher
//! path this file exists to cover.

use std::collections::BTreeMap;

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

mod support;

use support::devcontainer_live::{
    ContainerCleanupGuard, TestLog, assert_host_health_reachable, build_live_shim_image,
    container_exists, detect_runtime_binary, reserve_loopback_port, wait_for_container_absent,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn devcontainer_oci_image_launcher_live_smoke_launches_rest_and_cleans_container()
-> Result<()> {
    let mut log = TestLog::new(
        "devcontainer-image-launcher-live",
        "devcontainer_oci_image_launcher_live_smoke_launches_rest_and_cleans_container",
    );
    // Genuinely env-gated: this smoke test drives a real container runtime.
    // When neither Docker nor Podman is functional (e.g. a macOS host without a
    // container runtime), record a tracked skip rather than hard-failing —
    // mirroring the sibling `local_vm_image_launcher_live` / devcontainer e2e
    // tests. On Linux CI (runtime present) the test still runs.
    let Ok(runtime) = detect_runtime_binary() else {
        ci_skip_tracker::skip!(
            "devcontainer live smoke requires a working Docker or Podman runtime (none available on this host)"
        );
    };
    log.record(format!("runtime={runtime}"));

    let run_id = uuid::Uuid::new_v4().simple().to_string();
    let image_tag = format!("agent-harbor-devcontainer-live-smoke:{run_id}");
    let session_id = format!("live-devcontainer-oci-{run_id}");
    let access_point_port = reserve_loopback_port()?;
    log.record(format!(
        "run_id={run_id} image_tag={image_tag} session_id={session_id} access_point_port={access_point_port}"
    ));

    let _image_guard = build_live_shim_image(runtime, &image_tag, &mut log)?;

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
    let mut container_guard = ContainerCleanupGuard::new(runtime, info.container_name.clone());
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

    assert_host_health_reachable(&target_rest_url, &mut log).await?;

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
    container_guard.disarm();

    Ok(())
}
