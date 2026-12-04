// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! LR2 verification tests
//! (`milestones/Legacy-Retirement-Integration.plan.org §LR2.Verification`).
//!
//! - [`vm_provisioning_mints_jwt_and_stages_share`] — runs the mint +
//!   render slice against a stub Tart backend and asserts the JWT scope,
//!   the on-disk `bootstrap.json` mode + content, and the tart `--mount`
//!   argv shape.
//! - [`vm_provisioning_awaits_enrollment_then_dispatches`] — the
//!   happy-path orchestration test: a synthetic in-process task
//!   registers a `vm_id`-keyed executor against the shared presence
//!   registry, and `run_session_via_enrolled_vm` proceeds past the
//!   await phase into the dispatcher. A companion case
//!   ([`vm_provisioning_times_out_when_no_enrollment_arrives`]) covers
//!   the timeout path.
//!
//! LR4 removed the `--legacy-vm-transport` regression test
//! (`legacy_vm_transport_flag_uses_old_path`) alongside the legacy
//! transport module itself.

// The whole file drives the Tart macOS-VM orchestrator through the
// unix-only permissions API (`PermissionsExt::mode`, `bootstrap.json` unix
// mode bits). There is no Windows equivalent for either surface, and the
// dispatcher path under test never runs on Windows in practice, so
// disable the entire test target on non-unix hosts to keep the workspace
// build green there.
#![cfg(unix)]
#![allow(clippy::disallowed_methods)]

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use ah_cli::agent::start::AgentStartArgs;
use ah_cli::agent::vm_provisioning::{
    self, AgentSessionDispatcher, PlaceholderDispatcher, VmSessionHandles, VmSessionLaunchConfig,
    VmStageConfig,
};
use ah_cloud_bootstrap::EnrollmentMethod;
use ah_domain_types::AgentSoftware;
use ah_rest_server::enrollment::tokens::BootstrapTokenIssuer;
use ah_rest_server::executor_presence::{ExecutorPresenceRegistry, PresenceConfig};
use ah_vm::backends::tart::TartOrchestrator;
use anyhow::Result;
use async_trait::async_trait;
use tempfile::tempdir;

/// Helper: deterministic-secret issuer that both production-style and
/// in-test code can validate against.
fn make_test_issuer() -> Arc<BootstrapTokenIssuer> {
    Arc::new(BootstrapTokenIssuer::with_secret(
        b"lr2-vm-provisioning-test-secret".to_vec(),
    ))
}

// ===========================================================================
// (1) Mint + render slice
// ===========================================================================

#[test]
fn vm_provisioning_mints_jwt_and_stages_share() {
    let issuer = make_test_issuer();

    // Pin the share parent so we can assert on the exact path the BI1
    // renderer wrote under.
    let staging = tempdir().expect("tempdir");
    let orch = TartOrchestrator::for_test_no_tart_binary();
    orch.set_bootstrap_stage_parent(staging.path().to_path_buf());

    let vm_id = "test-vm";
    let server_url = "https://127.0.0.1:9443";
    let server_pin = "0123456789abcdef";
    let tenant = "acme-tenant";
    let project = "acme-prod";
    let features = vec!["browser.automation".to_string()];

    let cfg = VmStageConfig {
        orchestrator: &orch,
        token_issuer: &issuer,
        server_url,
        fleet_url: None,
        server_ca_pin_sha256: server_pin,
        org_id: tenant,
        project_id: Some(project),
        feature_set_hint: &features,
        session_id: Some("test-vm-session"),
        lease_id: None,
        max_instance_deadline: None,
    };

    let outcome = vm_provisioning::stage_for_vm(vm_id, &cfg).expect("stage_for_vm");

    // (1) JWT minted with the expected scope.
    let claims =
        vm_provisioning::validate_minted_token(&issuer, &outcome.minted_token).expect("validate");
    assert_eq!(claims.vm_id, vm_id, "JWT must be scoped to vm_id");
    assert_eq!(claims.org_id, tenant, "JWT must record org_id");
    assert_eq!(claims.project_id.as_deref(), Some(project));
    assert_eq!(claims.feature_set_hint, features);
    assert_eq!(claims.jti, outcome.token_jti, "outcome must echo the JTI");
    // Executor-Enrollment §3.1.1: a per-session VM's token is session-scoped,
    // and (K2b, D5) names the session's hard deadline.
    assert!(
        claims.session_deadline.is_some(),
        "the token names a deadline"
    );
    assert_eq!(
        claims.session_scope().expect("a known scope"),
        Some(ah_local_db::SvidSessionScope {
            session_id: "test-vm-session".to_string(),
            lease_id: None,
            deadline: claims.session_deadline,
        }),
        "a per-session VM's token must be scoped to its session"
    );

    // (2) per-VM share tempdir contains `bootstrap.json` at mode 0444.
    let json_path = outcome.share_dir.join("bootstrap.json");
    assert!(json_path.exists(), "bootstrap.json should exist");
    let mode = std::fs::metadata(&json_path).expect("stat").permissions().mode() & 0o777;
    assert_eq!(mode, 0o444, "bootstrap.json must be world-readable");
    assert!(
        outcome.share_dir.to_string_lossy().contains(vm_id),
        "share dir name should encode vm_id: {}",
        outcome.share_dir.display()
    );

    // (3) tart argv records the canonical virtio-fs flag with ro=true.
    let expected_argv = format!(
        "--mount type=virtio-fs,tag=ah-bootstrap,source={},ro=true",
        outcome.share_dir.display()
    );
    assert_eq!(
        outcome.mount_argv, expected_argv,
        "tart argv must contain the canonical --mount fragment"
    );

    // (4) the staged bootstrap.json's enrollment.server_url matches.
    let bytes = std::fs::read(&json_path).expect("read");
    let parsed: ah_cloud_bootstrap::BootstrapPayload =
        serde_json::from_slice(&bytes).expect("parse");
    assert_eq!(parsed.enrollment.server_url, server_url);
    assert_eq!(parsed.enrollment.server_tls_pin_sha256, server_pin);
    assert_eq!(parsed.enrollment.method, EnrollmentMethod::JwtToken);
    assert_eq!(
        parsed.enrollment.token.as_deref(),
        Some(outcome.minted_token.as_str())
    );
    assert_eq!(parsed.vm_id, vm_id);
    assert_eq!(parsed.org_id, tenant);
}

// ===========================================================================
// (2) await-enrollment → dispatch
// ===========================================================================

/// Test-only dispatcher that records the call so the test can assert
/// `dispatch` ran with the expected vm_id/agent.
struct RecordingDispatcher {
    calls: AtomicUsize,
    last_vm_id: tokio::sync::Mutex<String>,
}

impl RecordingDispatcher {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            last_vm_id: tokio::sync::Mutex::new(String::new()),
        })
    }
}

#[async_trait]
impl AgentSessionDispatcher for RecordingDispatcher {
    async fn dispatch(
        &self,
        vm_id: &str,
        _agent: AgentSoftware,
        _args: &AgentStartArgs,
    ) -> Result<std::process::ExitStatus> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_vm_id.lock().await = vm_id.to_string();
        // Use the placeholder dispatcher's exit-status synthesizer
        // (returns 0).
        PlaceholderDispatcher::ok().dispatch(vm_id, _agent, _args).await
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn vm_provisioning_awaits_enrollment_then_dispatches() {
    let vm_id = "lr2-await-vm";

    let issuer = make_test_issuer();
    let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
    let dispatcher = RecordingDispatcher::new();

    let handles = VmSessionHandles {
        token_issuer: issuer.clone(),
        presence_registry: presence.clone(),
        dispatcher: dispatcher.clone(),
        // 5 s budget — the synthetic enrollment lands ~200 ms in.
        enrollment_timeout: Some(Duration::from_secs(5)),
    };

    let cfg =
        VmSessionLaunchConfig::new("tart".to_string(), vm_id.to_string(), AgentSoftware::Claude)
            .with_server_url("https://127.0.0.1:9443")
            .with_server_ca_pin("0123456789abcdef")
            .with_handles(handles);

    // Spawn the synthetic enrollment: after 200 ms, register the
    // executor row so the await loop proceeds.
    let presence_for_task = presence.clone();
    let vm_id_owned = vm_id.to_string();
    let enroll_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        presence_for_task.register(&vm_id_owned, &vm_id_owned, Instant::now()).await;
    });

    let started = Instant::now();
    let status = vm_provisioning::run_session_via_enrolled_vm(cfg)
        .await
        .expect("run_session_via_enrolled_vm");
    let elapsed = started.elapsed();
    enroll_task.await.expect("enroll task");

    // (1) registry was polled — confirmed by the fact that we returned
    // only after the synthetic register fired.
    assert!(
        elapsed >= Duration::from_millis(150),
        "should have waited for the synthetic enrollment, got {elapsed:?}"
    );

    // (2) within 5 s of registration the call proceeded past await.
    assert!(
        elapsed < Duration::from_secs(5),
        "must complete well before timeout, got {elapsed:?}"
    );

    // (3) dispatch was attempted exactly once.
    assert_eq!(
        dispatcher.calls.load(Ordering::SeqCst),
        1,
        "dispatcher.dispatch must be called once"
    );
    let recorded = dispatcher.last_vm_id.lock().await.clone();
    assert_eq!(recorded, vm_id, "dispatcher must see the vm_id");

    // Status from PlaceholderDispatcher::ok() is "exit 0".
    assert!(status.success(), "happy path should report exit 0");
}

#[tokio::test(flavor = "multi_thread")]
async fn vm_provisioning_times_out_when_no_enrollment_arrives() {
    let vm_id = "lr2-timeout-vm";

    let presence = Arc::new(ExecutorPresenceRegistry::new(PresenceConfig::production()));
    let dispatcher = RecordingDispatcher::new();

    let handles = VmSessionHandles {
        token_issuer: make_test_issuer(),
        presence_registry: presence,
        dispatcher: dispatcher.clone(),
        enrollment_timeout: Some(Duration::from_millis(300)),
    };

    let cfg =
        VmSessionLaunchConfig::new("tart".to_string(), vm_id.to_string(), AgentSoftware::Claude)
            .with_server_url("https://127.0.0.1:9443")
            .with_server_ca_pin("0123456789abcdef")
            .with_handles(handles);

    let err = vm_provisioning::run_session_via_enrolled_vm(cfg)
        .await
        .expect_err("should time out when no enrollment arrives");
    let msg = format!("{err:#}");
    assert!(
        msg.contains("VM did not enroll within timeout"),
        "expected timeout error, got: {msg}"
    );
    assert_eq!(
        dispatcher.calls.load(Ordering::SeqCst),
        0,
        "dispatcher must NOT be called when await times out"
    );
}
