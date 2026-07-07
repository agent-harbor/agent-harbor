// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The `support::devcontainer_live` helpers this test binary drives
// are unix-only (Unix-domain sockets, POSIX mode bits). Gate the
// whole test target on unix to keep the Windows workspace build
// green; there is no Windows equivalent of the devcontainer/local-VM
// live scenarios these tests exercise.
#![cfg(unix)]

//! Live smoke coverage for the local-VM/QEMU provider-native launcher.
//!
//! This test intentionally requires a Linux host with working QEMU/KVM and an
//! explicit cloud-init-capable QCOW2 image. A missing image environment
//! variable is a test failure because the smoke exists to produce live M66
//! evidence, not a graceful skip.

use std::collections::BTreeMap;
use std::sync::Arc;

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
use ah_vm::VmOrchestrator;
use anyhow::{Context, Result, bail};

mod support;

use support::local_vm_live::{
    TestLog, assert_loopback_http_url, live_image_path, scoped_qemu_orchestrator,
    wait_for_scoped_vm_absent, wait_for_target_health,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn local_vm_image_launcher_live_smoke_bootstraps_rest_and_cleans_qemu_vm() -> Result<()> {
    let mut log = TestLog::new(
        "local-vm-image-launcher-live",
        "local_vm_image_launcher_live_smoke_bootstraps_rest_and_cleans_qemu_vm",
    );

    let Some(image) = live_image_path(&mut log)? else {
        ci_skip_tracker::skip!(support::local_vm_live::LIVE_IMAGE_SKIP_REASON);
    };
    let (orchestrator, _qemu_cleanup) = scoped_qemu_orchestrator(&mut log)?;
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
    wait_for_scoped_vm_absent(&orchestrator, &info.vm_id, &mut log).await?;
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
