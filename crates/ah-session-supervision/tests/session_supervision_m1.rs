// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Mutex;

use ah_activation_store::{
    ActivationStore, ActivationStoreError, AuthorizedSessionObligationPayloadRelease,
    LiveReference, LiveReferenceKind, SessionObligationPayloadPinRequest, VersionId,
};
use ah_domain_types::{
    AgentSoftware, AhrImportMode, CompletionAcceptance, CompletionProof, DesiredProgress,
    ObservedExecution, SessionObligationState, TerminalTransitionEvidence,
};
use ah_local_db::{
    ActivationPayloadIdentity, ActivationPayloadSource, AllocatedStart, Database,
    ExecutionIdentity, NativeSessionIdentities, NewSessionObligation, RedactedLaunchCapsule,
    RuntimePayloadClassification, SessionObligationStore, StartEffects, TenantContext,
};
use ah_session_supervision::{
    CanonicalLaunchIntent, CanonicalLaunchPolicyInputs, ManagedLaunchCoordinator,
    PreparedLaunchAttestation, resolve_current_managed_runtime,
};
use anyhow::{Context, Result};
use async_trait::async_trait;

struct TestLog(PathBuf);

const RUNTIME_MARKERS: &[&str] = &[
    "AH_ACTIVATION_STORE",
    "AH_RUNTIME_ROOT",
    "AH_RUNTIME_ROOT_CHANNEL",
    "AH_RUNTIME_GC_ROOT",
    "AH_RUNTIME_VERSION",
    "AH_DAEMON_PAYLOAD_VERSION",
    "AH_RUNNER_VERSION",
];

static RUNTIME_ENV_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

struct RuntimeEnvironmentRestore(Vec<(&'static str, Option<std::ffi::OsString>)>);

impl RuntimeEnvironmentRestore {
    fn clear() -> Self {
        let previous = RUNTIME_MARKERS.iter().map(|name| (*name, std::env::var_os(name))).collect();
        for name in RUNTIME_MARKERS {
            // SAFETY: resolver tests serialize all mutations with
            // `RUNTIME_ENV_LOCK` and restore every value before releasing it.
            unsafe { std::env::remove_var(name) };
        }
        Self(previous)
    }

    fn set(name: &'static str, value: impl AsRef<std::ffi::OsStr>) {
        // SAFETY: resolver tests serialize all mutations with
        // `RUNTIME_ENV_LOCK` and restore every value before releasing it.
        unsafe { std::env::set_var(name, value) };
    }
}

impl Drop for RuntimeEnvironmentRestore {
    fn drop(&mut self) {
        for (name, previous) in self.0.drain(..) {
            // SAFETY: see `RuntimeEnvironmentRestore::clear`.
            unsafe {
                if let Some(value) = previous {
                    std::env::set_var(name, value);
                } else {
                    std::env::remove_var(name);
                }
            }
        }
    }
}

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/session-supervision-m1");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: &str) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{message}").expect("append test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

fn digest(hex: char) -> String {
    format!("sha256:{}", hex.to_string().repeat(64))
}

fn payload(component: &str, version: &str, root: &std::path::Path) -> ActivationPayloadIdentity {
    ActivationPayloadIdentity {
        component: component.to_string(),
        version: version.to_string(),
        root: root.display().to_string(),
        source: ActivationPayloadSource::ActivationStoreVersion,
    }
}

fn capsule(revision: &str, payloads: Vec<ActivationPayloadIdentity>) -> RedactedLaunchCapsule {
    RedactedLaunchCapsule {
        revision: revision.to_string(),
        executable_identity: digest('0'),
        runtime_identity: "runtime:nix:test".to_string(),
        working_directory: "/workspace/project".to_string(),
        arguments: vec!["resume".to_string()],
        policy_settings: BTreeMap::new(),
        environment_key_allowlist: vec!["PATH".to_string()],
        credential_references: vec!["secret://provider/account".to_string()],
        sandbox_policy_digest: digest('a'),
        approval_policy_digest: digest('b'),
        tool_policy_digest: digest('c'),
        network_policy_digest: digest('d'),
        filesystem_policy_digest: digest('e'),
        secret_policy_digest: digest('f'),
        resource_policy_digest: digest('1'),
        model: "fixture-model".to_string().into(),
        provider_account_reference: Some("secret://provider/account".to_string()),
        import_mode: AhrImportMode::Native,
        context_policy: "complete-ahr-prefix".to_string(),
        workspace_provider: "agentfs".to_string(),
        runtime_payload: RuntimePayloadClassification::InstalledManaged,
        activation_payloads: payloads,
    }
}

fn prepared(admission: &NewSessionObligation) -> PreparedLaunchAttestation {
    PreparedLaunchAttestation {
        executable_identity: admission.launch_capsule.executable_identity.clone(),
        working_directory: admission.launch_capsule.working_directory.clone(),
        arguments: admission.launch_capsule.arguments.clone(),
        activation_payloads: admission.launch_capsule.activation_payloads.clone(),
    }
}

fn canonical_development_intent(
    session_id: &str,
    runtime: &ah_session_supervision::ResolvedManagedRuntime,
) -> CanonicalLaunchIntent {
    CanonicalLaunchIntent {
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: None,
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:development-source".to_string(),
        agent_software: AgentSoftware::Codex,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "source-tree".to_string(),
        capability_revision: "recovery-r1".to_string(),
        executable_identity: runtime.executable_identity().to_string(),
        working_directory: std::env::current_dir()
            .expect("current directory")
            .to_string_lossy()
            .into_owned(),
        arguments: vec![
            "codex".to_string(),
            "--model".to_string(),
            "fixture".to_string(),
        ],
        policy_settings: BTreeMap::new(),
        environment_key_allowlist: vec!["PATH".to_string()],
        credential_references: Vec::new(),
        policies: CanonicalLaunchPolicyInputs {
            sandbox: serde_json::json!({"mode": "development"}),
            approval: serde_json::json!({"mode": "ask"}),
            tools: serde_json::json!([]),
            network: serde_json::json!({"mode": "configured"}),
            filesystem: serde_json::json!({"workspace": "source"}),
            secrets: serde_json::json!({"referencesOnly": true}),
            resources: serde_json::json!({"executor": "local"}),
        },
        model: "fixture".to_string().into(),
        provider_account_reference: None,
        import_mode: AhrImportMode::Native,
        context_policy: "complete-ahr-prefix".to_string(),
        workspace_provider: "in-place".to_string(),
        runtime_payload: runtime.classification().clone(),
        activation_payloads: runtime.payloads().to_vec(),
        native_identities: NativeSessionIdentities::default(),
    }
}

#[tokio::test]
async fn test_session_supervision_development_runtime_needs_no_activation_pins() -> Result<()> {
    let log = TestLog::new("test_session_supervision_development_runtime_needs_no_activation_pins");
    let result: Result<()> = async {
        let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).lock().await;
        let _restore = RuntimeEnvironmentRestore::clear();
        let runtime = resolve_current_managed_runtime("development-session", "ah-runtime")?;
        assert!(runtime.store().is_none());
        assert!(runtime.payloads().is_empty());
        assert!(matches!(
            runtime.classification(),
            RuntimePayloadClassification::DevelopmentSource { .. }
        ));

        let database = Database::open_in_memory().await.context("open SQLite")?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);
        let admission = canonical_development_intent("development-session", &runtime).build()?;
        let repeated = canonical_development_intent("development-session", &runtime).build()?;
        assert_eq!(
            admission, repeated,
            "pure intent construction must be deterministic"
        );
        let capability = coordinator.admit_launch(admission.clone(), &[]).await?;
        let attested =
            coordinator.attest_prepared_launch(capability, &prepared(&admission)).await?;
        let mut effects = CountingStart::new();
        let stored = coordinator.start_attested(attested, &mut effects).await?;
        assert_eq!(
            stored.payload_pin_state,
            ah_local_db::PayloadPinState::NotRequired
        );
        assert_eq!(effects.allocations.load(Ordering::SeqCst), 1);
        log.record("development launch admitted and started with zero activation references");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

#[tokio::test]
async fn test_session_supervision_delegated_handoff_is_nonce_bound_and_one_shot() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_delegated_handoff_is_nonce_bound_and_one_shot");
    let result: Result<()> = async {
        let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).lock().await;
        let _restore = RuntimeEnvironmentRestore::clear();
        let session_id = "delegated-development-session";
        let runtime = resolve_current_managed_runtime(session_id, "ah-runtime")?;
        let database = Database::open_in_memory().await.context("open SQLite")?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);
        let admission = canonical_development_intent(session_id, &runtime).build()?;
        let capability = coordinator.admit_launch(admission.clone(), &[]).await?;
        coordinator
            .authorize_first_allocation(&capability, |effect_id| async move {
                Ok((
                    AllocatedStart {
                        execution_id: effect_id,
                        executor_id: "delegating-parent".to_string(),
                        vm_id: None,
                        container_id: None,
                    },
                    (),
                ))
            })
            .await?;
        let attested =
            coordinator.attest_prepared_launch(capability, &prepared(&admission)).await?;
        let token = coordinator
            .run_attested_delegated_spawn(attested, |token| async move { Ok(token) })
            .await?;
        assert!(
            !token.contains(&admission.launch_capsule.revision),
            "delegation bearer must not expose the complete capsule identity"
        );
        let consumed = obligations.get(session_id).await?.expect("consumed parent fence");
        let fence = consumed.launch_fence.as_ref().expect("parent launch fence");
        assert!(fence.is_consumed());
        assert!(!fence.is_delegated());
        let expected_effect = fence.spawn_effect_id().to_string();

        let delegated = coordinator.adopt_delegated_launch(session_id, &token).await?;
        let claimed = obligations.get(session_id).await?.expect("claimed delegation");
        assert!(claimed.launch_fence.as_ref().expect("claimed fence").is_delegated());
        assert!(
            coordinator.adopt_delegated_launch(session_id, &token).await.is_err(),
            "a second child must not replay the delegated bearer"
        );
        assert!(
            coordinator.adopt_delegated_launch("different-session", &token).await.is_err(),
            "a delegated bearer must not cross session boundaries"
        );
        let observed_effect = delegated.run(|effect| async move { Ok(effect) }).await?;
        assert_eq!(observed_effect, expected_effect);
        log.record("delegated bearer matched one consumed fence and rejected replay");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// A daemon a source-built `ah` spawned is a development runtime even though
/// its environment carries `AH_DAEMON_PAYLOAD_VERSION`.
///
/// Every CLI spawn of a daemon stamps that variable with the daemon's PID-file
/// identity (`specs/Live-Upgrades.md` § "Daemon identity"), installed or not.
/// When the resolver counted it as an installed-runtime marker, the REST
/// executor's admission refused every session such a daemon launched, so
/// `ah review` failed every reviewer on a source build.
#[test]
fn test_session_supervision_daemon_payload_identity_is_not_an_installed_marker() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_daemon_payload_identity_is_not_an_installed_marker");
    let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).blocking_lock();
    let _restore = RuntimeEnvironmentRestore::clear();
    RuntimeEnvironmentRestore::set(
        "AH_DAEMON_PAYLOAD_VERSION",
        "0.0.0|bin:/build/ah:1:2:3:4:5|tools:ssh=<missing>",
    );
    let runtime = resolve_current_managed_runtime("cli-spawned-daemon-session", "ah-runtime")
        .with_context(|| log.hint())?;
    assert!(runtime.store().is_none(), "{}", log.hint());
    assert!(runtime.payloads().is_empty(), "{}", log.hint());
    assert!(
        matches!(
            runtime.classification(),
            RuntimePayloadClassification::DevelopmentSource { .. }
        ),
        "{}",
        log.hint()
    );
    log.record("daemon payload identity alone resolves to a development runtime");
    Ok(())
}

#[test]
fn test_session_supervision_installed_runtime_marker_omission_fails_closed() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_installed_runtime_marker_omission_fails_closed");
    // Synchronous test: no runtime is active, so `blocking_lock` is the correct
    // accessor for the async-aware mutex the `#[tokio::test]` cases above hold
    // across their awaits.
    let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).blocking_lock();
    let _restore = RuntimeEnvironmentRestore::clear();
    RuntimeEnvironmentRestore::set("AH_RUNTIME_VERSION", "installed-v1");
    let error = resolve_current_managed_runtime("partial-installed-session", "ah-runtime")
        .expect_err("partial installed markers must not downgrade to development");
    assert!(error.to_string().contains("may not downgrade"), "{error:#}");
    log.record("partial installed marker set rejected without development fallback");
    Ok(())
}

#[test]
fn test_session_supervision_installed_runtime_requires_current_activation() -> Result<()> {
    let log =
        TestLog::new("test_session_supervision_installed_runtime_requires_current_activation");
    // Synchronous test: no runtime is active, so `blocking_lock` is the correct
    // accessor for the async-aware mutex the `#[tokio::test]` cases above hold
    // across their awaits.
    let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).blocking_lock();
    let _restore = RuntimeEnvironmentRestore::clear();
    let directory = tempfile::tempdir()?;
    RuntimeEnvironmentRestore::set("AH_ACTIVATION_STORE", directory.path());
    let error = resolve_current_managed_runtime("missing-current-session", "ah-runtime")
        .expect_err("an installed store without current runtime must fail closed");
    assert!(
        error.to_string().contains("no current runtime"),
        "{error:#}"
    );
    log.record("installed activation omission rejected without development fallback");
    Ok(())
}

/// Section 3.1 rule 8: the payload is the loaded runtime, not the current
/// pointer; the daemon payload fingerprint alone installs nothing.
#[test]
fn test_session_supervision_runtime_binds_loaded_version_not_current() -> Result<()> {
    let log = TestLog::new("test_session_supervision_runtime_binds_loaded_version_not_current");
    let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).blocking_lock();
    let _restore = RuntimeEnvironmentRestore::clear();

    // The fingerprint of a source-built daemon is not an installed marker.
    RuntimeEnvironmentRestore::set("AH_DAEMON_PAYLOAD_VERSION", "0.0.0|bin:/x:1:2:3:4:5");
    let source = resolve_current_managed_runtime("fingerprint-session", "ah-runtime")?;
    assert!(source.store().is_none() && source.payloads().is_empty());

    let directory = tempfile::tempdir()?;
    let store = ActivationStore::open(directory.path())?;
    let mut roots = Vec::new();
    for name in ["rt-v1", "rt-v2"] {
        let version = VersionId::new(name)?;
        roots.push(store.stage_version(version.clone())?.commit()?);
        store.activate_version(&version)?;
    }
    RuntimeEnvironmentRestore::set("AH_ACTIVATION_STORE", directory.path());
    // No loaded root: the current activation (v2).
    let current = resolve_current_managed_runtime("current-session", "ah-runtime")?;
    assert_eq!(current.payloads()[0].version, "rt-v2");
    // A loaded v1 while v2 is current pins v1.
    RuntimeEnvironmentRestore::set("AH_RUNTIME_ROOT", &roots[0]);
    let loaded = resolve_current_managed_runtime("loaded-session", "ah-runtime")?;
    assert_eq!(loaded.payloads().len(), 1);
    assert_eq!(loaded.payloads()[0].version, "rt-v1");
    assert_eq!(
        std::path::Path::new(&loaded.payloads()[0].root),
        roots[0].as_path()
    );
    // A loaded version the store does not hold is not silently replaced.
    RuntimeEnvironmentRestore::set("AH_RUNTIME_ROOT", directory.path().join("versions/ghost"));
    assert!(resolve_current_managed_runtime("ghost-session", "ah-runtime").is_err());
    log.record("loaded runtime bound; fingerprint alone is development");
    Ok(())
}

fn admission(
    session_id: &str,
    state: SessionObligationState,
    payloads: Vec<ActivationPayloadIdentity>,
) -> NewSessionObligation {
    NewSessionObligation {
        obligation_id: format!("obligation:{session_id}"),
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: Some(format!("branch:{session_id}")),
        owner_id: Some("developer:test".to_string()),
        launch_surface_id: "test:payload-pinned-start".to_string(),
        state,
        profile_generation: 1,
        agent_software: AgentSoftware::Codex,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=fixture".to_string(),
        capability_revision: completing_revision(),
        native_identities: NativeSessionIdentities {
            native_session_id: Some(format!("native:{session_id}")),
            provider_job_id: Some(format!("job:{session_id}")),
            ..NativeSessionIdentities::default()
        },
        launch_capsule: capsule(&format!("capsule:{session_id}"), payloads),
        start_effect_root_id: format!("start:{session_id}"),
        prerequisite: None,
        last_event_id: None,
    }
}

/// The revision of a real registry entry whose completion predicate accepts a
/// completion proof: the Cloud Codex entry, which accepts a provider terminal
/// job (no ACP entry accepts a completion proof since 2026-11-23, SS-16).
/// `commit_terminal` judges a completion proof again against the revision the
/// obligation recorded (Agent Session Supervision SS-14).
fn completing_revision() -> String {
    ah_recovery_capability::registry()
        .classification(
            AgentSoftware::CloudCodex,
            ah_recovery_capability::Backend::Cloud,
        )
        .expect("the registry classifies Cloud Codex")
        .revision_id()
}

fn completion_acceptance(session_id: &str, epoch: u64) -> CompletionAcceptance {
    let proof_id = format!("proof:{session_id}:{epoch}");
    CompletionAcceptance {
        ah_session_id: session_id.to_string(),
        accepted_execution_epoch: epoch,
        proof: CompletionProof::ProviderTerminalJob {
            proof_id: proof_id.clone(),
            job_identity: format!("job:{session_id}"),
            execution_epoch: epoch,
        },
        capability_revision: completing_revision(),
        capability_acceptance_id: format!("capability:{session_id}"),
        accepted_capability_revision: completing_revision(),
        accepted_proof_id: proof_id,
        capability_accepts_proof: true,
        durable_acceptance_event_id: format!("event:{session_id}"),
        result_history_durability_evidence_id: format!("durability:{session_id}"),
        result_and_history_writes_durable: true,
        staleness_decision_id: format!("staleness:{session_id}"),
        no_newer_claim_or_input: true,
        publisher_fencing_decision_id: format!("fence:{session_id}"),
        all_publishers_fenced_or_absent: true,
    }
}

struct CountingStart {
    allocations: AtomicUsize,
}

impl CountingStart {
    fn new() -> Self {
        Self {
            allocations: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl StartEffects for CountingStart {
    async fn allocate(&mut self, _key: &str) -> ah_local_db::Result<AllocatedStart> {
        self.allocations.fetch_add(1, Ordering::SeqCst);
        Ok(AllocatedStart {
            execution_id: "execution:test".to_string(),
            executor_id: "executor:test".to_string(),
            vm_id: None,
            container_id: Some("container:test".to_string()),
        })
    }

    async fn spawn(
        &mut self,
        _key: &str,
        allocation: &AllocatedStart,
        _capsule: &RedactedLaunchCapsule,
    ) -> ah_local_db::Result<ExecutionIdentity> {
        Ok(ExecutionIdentity {
            execution_id: allocation.execution_id.clone(),
            runner_manifest_id: "manifest:test".to_string(),
            native_execution_id: None,
            process_id: None,
            process_birth_identity: None,
            unix_process_group_id: None,
            unix_cgroup_id: None,
            vm_id: None,
            container_id: allocation.container_id.clone(),
            windows_creation_time: None,
            windows_job_object_id: None,
            executor_id: allocation.executor_id.clone(),
            daemon_boot_id: "daemon-boot:test".to_string(),
            host_boot_id: "host-boot:test".to_string(),
            execution_started_at: "2026-09-04T00:00:00.000Z".to_string(),
        })
    }

    async fn acknowledge(
        &mut self,
        _key: &str,
        _execution: &ExecutionIdentity,
    ) -> ah_local_db::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn test_session_supervision_runtime_payload_pinned_while_dormant() -> Result<()> {
    let log = TestLog::new("test_session_supervision_runtime_payload_pinned_while_dormant");
    let result: Result<()> = async {
        let database = Database::open_in_memory().await.context("open SQLite")?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let directory = tempfile::tempdir()?;
        let activations = ActivationStore::open(directory.path())?;
        let agent_version = VersionId::new("agent-v1")?;
        let staged = activations.stage_version(agent_version.clone())?;
        std::fs::write(staged.path().join("agent"), b"agent")?;
        let agent_root = staged.commit()?;
        let tool_version = VersionId::new("tool-v1")?;
        let staged = activations.stage_version(tool_version.clone())?;
        std::fs::write(staged.path().join("tool"), b"tool")?;
        let tool_root = staged.commit()?;
        let replacement_version = VersionId::new("agent-v2")?;
        let staged = activations.stage_version(replacement_version.clone())?;
        std::fs::write(staged.path().join("agent"), b"replacement")?;
        let replacement_root = staged.commit()?;
        let expected = vec![
            payload("agent", agent_version.as_str(), &agent_root),
            payload("tool", tool_version.as_str(), &tool_root),
        ];
        let coordinator = ManagedLaunchCoordinator::new(&obligations, &activations);

        let dormant_id = "dormant-session";
        obligations
            .admit_start(&admission(
                dormant_id,
                SessionObligationState::new(
                    dormant_id,
                    4,
                    DesiredProgress::AwaitingInput,
                    ObservedExecution::Absent,
                )?,
                expected.clone(),
            ))
            .await?;
        let first = coordinator.pin_persisted_payloads(dormant_id, &expected).await?;
        let retry = coordinator.pin_persisted_payloads(dormant_id, &expected).await?;
        assert_eq!(first.references(), retry.references());
        assert_eq!(first.references().len(), expected.len());
        assert!(matches!(
            activations.remove_live_reference(&first.references()[0].reference_id),
            Err(ActivationStoreError::CheckedObligationReferenceRequired)
        ));
        assert!(matches!(
            activations.cleanup_version(&agent_version),
            Err(ActivationStoreError::LiveReferences { .. })
        ));

        let ordinary = LiveReference::activation_version(
            "ordinary-test-reference",
            LiveReferenceKind::External,
            None,
            replacement_version.clone(),
            replacement_root.clone(),
        );
        activations.write_live_reference(&ordinary)?;
        activations.remove_live_reference(&ordinary.reference_id)?;

        for (label, resolved) in [
            ("omitted", expected[..1].to_vec()),
            (
                "substituted",
                vec![
                    // A genuinely consistent agent-v2 payload: the substitution
                    // must be rejected because it is not the payload the
                    // persisted capsule committed to, not because the pair is
                    // internally malformed.
                    payload("agent", replacement_version.as_str(), &replacement_root),
                    expected[1].clone(),
                ],
            ),
        ] {
            let session_id = format!("{label}-session");
            let launch = admission(
                &session_id,
                SessionObligationState::new(
                    &session_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                )?,
                expected.clone(),
            );
            assert!(
                coordinator.admit_launch(launch, &resolved).await.is_err(),
                "{label} payload resolution must fail closed"
            );
        }

        let unpinned_id = "admitted-without-receipt";
        obligations
            .admit_start(&admission(
                unpinned_id,
                SessionObligationState::new(
                    unpinned_id,
                    0,
                    DesiredProgress::Progressing,
                    ObservedExecution::Absent,
                )?,
                expected.clone(),
            ))
            .await?;
        let unpinned = obligations.get(unpinned_id).await?.expect("persisted intent");
        assert_eq!(unpinned.start_phase, ah_local_db::StartPhase::Planned);

        let fabricated_id = "fabricated-receipt-session";
        let fabricated_state = SessionObligationState::new(
            fabricated_id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        )?;
        let fabricated_admission =
            admission(fabricated_id, fabricated_state.clone(), expected.clone());
        obligations.admit_start(&fabricated_admission).await?;
        let fabricated_receipt = activations.pin_session_obligation_payloads(
            SessionObligationPayloadPinRequest::new(
                &fabricated_admission.obligation_id,
                &fabricated_admission.launch_capsule.revision,
                &fabricated_state,
                &expected,
                "caller-fabricated-release-authority",
            ),
        )?;
        let mut fabricated_effects = CountingStart::new();
        assert!(
            obligations
                .start_managed(
                    &fabricated_admission,
                    Some(&fabricated_receipt),
                    &mut fabricated_effects,
                )
                .await
                .is_err(),
            "a raw receipt with substituted release authority must not authorize allocation"
        );
        assert_eq!(fabricated_effects.allocations.load(Ordering::SeqCst), 0);

        let conflict_id = "conflicting-session";
        let conflict_state = SessionObligationState::new(
            conflict_id,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        )?;
        let conflict_admission = admission(conflict_id, conflict_state.clone(), expected.clone());
        obligations.admit_start(&conflict_admission).await?;
        // An out-of-band pin of a valid, committed, but different agent payload
        // (agent-v2 at agent-v2's own root) occupies this obligation's `agent`
        // reference. The pin itself must be legitimate so that the subsequent
        // admission failure can only be attributed to the pin conflict.
        let conflicting_payload = vec![payload(
            "agent",
            replacement_version.as_str(),
            &replacement_root,
        )];
        activations.pin_session_obligation_payloads(SessionObligationPayloadPinRequest::new(
            &conflict_admission.obligation_id,
            &conflict_admission.launch_capsule.revision,
            &conflict_state,
            &conflicting_payload,
            "caller-fabricated-conflict-authority",
        ))?;
        assert!(coordinator.admit_launch(conflict_admission, &expected).await.is_err());

        let success_id = "successful-session";
        let successful = admission(
            success_id,
            SessionObligationState::new(
                success_id,
                0,
                DesiredProgress::Progressing,
                ObservedExecution::Absent,
            )?,
            expected.clone(),
        );
        let mut success_effects = CountingStart::new();
        let capability = coordinator.admit_launch(successful.clone(), &expected).await?;
        let mut wrong = prepared(&successful);
        wrong.arguments.push("--substituted-after-admission".to_string());
        assert!(
            coordinator.attest_prepared_launch(capability, &wrong).await.is_err(),
            "post-admission command substitution must fail before spawn"
        );
        let capability = coordinator.admit_launch(successful.clone(), &expected).await?;
        let attested =
            coordinator.attest_prepared_launch(capability, &prepared(&successful)).await?;
        coordinator.start_attested(attested, &mut success_effects).await?;
        assert_eq!(success_effects.allocations.load(Ordering::SeqCst), 1);

        let mut terminal = SessionObligationState::new(
            dormant_id,
            4,
            DesiredProgress::AwaitingInput,
            ObservedExecution::Absent,
        )?;
        terminal.transition_desired_progress(
            DesiredProgress::Terminal,
            Some(TerminalTransitionEvidence::Completion {
                acceptance: completion_acceptance(dormant_id, 4),
            }),
        )?;
        let dormant = obligations.get(dormant_id).await?.expect("dormant obligation");
        assert!(coordinator.release_terminal_payloads(dormant_id).await.is_err());
        assert_eq!(
            activations
                .live_references()?
                .iter()
                .filter(|reference| {
                    reference.metadata.get("session_id").map(String::as_str) == Some(dormant_id)
                })
                .count(),
            expected.len(),
            "an open persisted obligation must retain every pin"
        );
        assert!(
            activations
                .release_authorized_session_obligation_payloads(
                    AuthorizedSessionObligationPayloadRelease::new(
                        &dormant.obligation_id,
                        dormant_id,
                        &dormant.launch_capsule.as_ref().expect("capsule").revision,
                        &expected,
                        "fabricated-terminal-release-authority",
                    ),
                )
                .is_err(),
            "a caller-fabricated release capability must fail closed"
        );
        assert!(obligations.commit_terminal(&terminal, dormant.claim_epoch).await?);
        let recovered_obligations =
            SessionObligationStore::new(database.pool(), &TenantContext::default());
        let recovered = ManagedLaunchCoordinator::new(&recovered_obligations, &activations);
        assert_eq!(
            recovered.release_terminal_payloads(dormant_id).await?,
            expected.len()
        );
        assert_eq!(recovered.release_terminal_payloads(dormant_id).await?, 0);
        assert!(coordinator.pin_persisted_payloads(dormant_id, &expected).await.is_err());
        log.record(
            "persisted capsule pins were complete before launch and protected until terminal",
        );
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}

/// The production admission sequence persists the redacted capsule and the
/// consumed launch fence *before* the spawn callback runs: the callback itself
/// reads the durable row and finds `launching` with a consumed fence. A planted
/// credential never reaches the stored capsule, and a failed spawn leaves the
/// outstanding fence that forbids a second launch.
#[tokio::test]
async fn test_session_supervision_local_launch_persists_capsule_before_spawn() -> Result<()> {
    let log = TestLog::new("test_session_supervision_local_launch_persists_capsule_before_spawn");
    let result: Result<()> = async {
        let _lock = RUNTIME_ENV_LOCK.get_or_init(|| Mutex::new(())).lock().await;
        let _restore = RuntimeEnvironmentRestore::clear();
        let secret = "sk-planted-launch-secret-7a6b5c4d3e2f";
        let runtime = resolve_current_managed_runtime("local-launch-session", "ah-runtime")?;
        let database = Database::open_in_memory().await.context("open SQLite")?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());
        let coordinator = ManagedLaunchCoordinator::for_development(&obligations);

        let mut intent = canonical_development_intent("local-launch-session", &runtime);
        intent.arguments = ah_session_supervision::redact_launch_arguments(&[
            "codex".to_string(),
            "--llm-api-key".to_string(),
            secret.to_string(),
            "--model".to_string(),
            "fixture".to_string(),
        ]);
        intent.environment_key_allowlist = ah_session_supervision::environment_key_allowlist([
            "OPENAI_API_KEY",
            "PATH",
            "OPENAI_API_KEY",
        ]);
        let admission = intent.build()?;
        assert_eq!(
            admission.launch_capsule.arguments,
            ["codex", "--model", "fixture"],
            "the credential option leaves the capsule with its value"
        );
        assert_eq!(
            admission.launch_capsule.environment_key_allowlist,
            ["OPENAI_API_KEY", "PATH"]
        );

        // A command substituted after admission is refused before any fence is consumed.
        let mut substituted = prepared(&admission);
        substituted.arguments.push("--substituted".to_string());
        assert!(
            coordinator
                .admit_local_launch(admission.clone(), &[], &substituted, "executor:local")
                .await
                .is_err()
        );
        let planned = obligations.get("local-launch-session").await?.expect("admitted intent");
        assert_eq!(planned.start_phase, ah_local_db::StartPhase::Allocated);
        assert!(
            planned.launch_fence.is_none(),
            "nothing may be consumed for a refused command"
        );

        let attested = coordinator
            .admit_local_launch(
                admission.clone(),
                &[],
                &prepared(&admission),
                "executor:local",
            )
            .await?;
        let observed_at_spawn = coordinator
            .run_attested_spawn_with_identity(attested, |authorization| {
                let obligations = &obligations;
                async move {
                    let row = obligations
                        .get("local-launch-session")
                        .await?
                        .context("the obligation must exist when the spawn runs")?;
                    let fence = row.launch_fence.clone().context("a durable launch fence")?;
                    assert_eq!(row.start_phase, ah_local_db::StartPhase::Launching);
                    assert!(fence.is_consumed() && fence.is_outstanding());
                    let capsule_json = serde_json::to_string(&row.launch_capsule)?;
                    assert!(!capsule_json.contains(secret));
                    let identity = ExecutionIdentity {
                        execution_id: authorization.allocation().execution_id.clone(),
                        runner_manifest_id: "manifest:test".to_string(),
                        native_execution_id: Some("native:test".to_string()),
                        process_id: None,
                        process_birth_identity: None,
                        unix_process_group_id: None,
                        unix_cgroup_id: None,
                        vm_id: None,
                        container_id: None,
                        windows_creation_time: None,
                        windows_job_object_id: None,
                        executor_id: authorization.allocation().executor_id.clone(),
                        daemon_boot_id: "daemon-boot:test".to_string(),
                        host_boot_id: "host-boot:test".to_string(),
                        execution_started_at: "2026-11-12T00:00:00.000Z".to_string(),
                    };
                    Ok((row.start_phase, identity))
                }
            })
            .await?;
        assert_eq!(observed_at_spawn, ah_local_db::StartPhase::Launching);
        let live = obligations.get("local-launch-session").await?.expect("live obligation");
        assert_eq!(live.start_phase, ah_local_db::StartPhase::Live);

        // A spawn that fails leaves the consumed, outstanding fence.
        let failing = canonical_development_intent("failing-launch-session", &runtime).build()?;
        let attested = coordinator
            .admit_local_launch(failing.clone(), &[], &prepared(&failing), "executor:local")
            .await?;
        let failed = coordinator
            .run_attested_spawn_with_identity(attested, |_authorization| async move {
                Err::<((), ExecutionIdentity), _>(anyhow::anyhow!("exec refused"))
            })
            .await;
        assert!(failed.is_err());
        let row = obligations.get("failing-launch-session").await?.expect("reconcilable intent");
        assert_eq!(row.start_phase, ah_local_db::StartPhase::Launching);
        let fence = row.launch_fence.expect("outstanding launch fence");
        assert!(fence.is_consumed() && fence.is_outstanding());
        let retry = coordinator
            .admit_local_launch(failing.clone(), &[], &prepared(&failing), "executor:local")
            .await?;
        let spawned_again = AtomicUsize::new(0);
        let second = coordinator
            .run_attested_spawn_with_identity(retry, |_authorization| async {
                spawned_again.fetch_add(1, Ordering::SeqCst);
                Err::<((), ExecutionIdentity), _>(anyhow::anyhow!("must not run"))
            })
            .await;
        assert!(second.is_err());
        assert_eq!(
            spawned_again.load(Ordering::SeqCst),
            0,
            "an ambiguous consumed fence must never authorize a second spawn"
        );
        log.record("capsule and consumed fence precede the spawn; failure leaves the fence");
        Ok(())
    }
    .await;
    result.with_context(|| log.hint())
}
