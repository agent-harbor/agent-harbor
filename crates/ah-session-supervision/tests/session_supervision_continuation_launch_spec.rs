// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision milestone M4, deliverable 8: the
//! `ContinuationLaunchSpec` a target launch reads from the ledger
//! (`specs/Agent-Session-Supervision.md` §3 "Launch capsules" and
//! "`ContinuationLaunchSpec`", both approved by the operator on 2026-12-18;
//! SS-7's `agentExecutablePath`; `specs/Live-Upgrades.md` § Terms).
//!
//! Every obligation is admitted through the production construction
//! (`admission_capability` → `CanonicalLaunchIntent::build` →
//! `SessionObligationStore::admit_start`) into a real SQLite ledger kept in a
//! file, advanced by the store's own `claim_recovery`, `record_launch_capsule`,
//! `admit_continuation` and `commit_terminal`, and the spec is read back with
//! `continuation_launch_spec`, as a target launch reads it. The ledger is
//! closed and reopened before the spec is read, so only committed state
//! counts.
//!
//! Test doubles, and why each is needed:
//!
//! - The probe outcomes are values (`ProbeOutcome::Succeeded` with a fixed
//!   digest): the real probe, run against real executables, is exercised by
//!   `ah_agents::recovery_probe`'s tests and by the REST test
//!   `test_session_supervision_target_launch_consumes_the_pinned_launch_spec`.
//!   What is under test here is what the ledger pins and what the check
//!   names, for which the outcome's values are the whole input.
//! - A prepared target launch is the capsule projection a target launch would
//!   record, changed field by field. No relaunch runs: the relaunch that
//!   prepares and spawns is milestone M5's (M5a "Relaunch as a recovery
//!   attempt"), and `ContinuationLaunchSpec::check` takes exactly this
//!   projection.
//! - Operations of a stale epoch or a skipped generation are the stored,
//!   admitted operation with that one field changed: the store refuses to
//!   admit either (its own tests prove that), so the ledger can never hold
//!   one, and the spec must still refuse it if a caller presents one.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ah_domain_types::{
    AgentSoftware, AhrImportMode, AuthorizedTerminalAcceptance, ContinuationOperationEvidence,
    ContinuationOperationKind, ContinuationOperationState, DesiredProgress, ExecutorSelector,
    ExecutorSessionAssignment, Initiator, InitiatorKind, ObservedExecution, RecoveryCause,
    SessionContinuationOperation, SessionObligationState, TargetExecutionProfile, TerminalAction,
    TerminalActionKind, TerminalTransitionEvidence,
};
use ah_local_db::{
    ContinuationAdmission, ContinuationEffectIds, Database, LaunchCapsuleKey,
    NativeSessionIdentities, PoolConfig, RedactedLaunchCapsule, ResourceIntentPlan,
    ResourceProvider, RuntimePayloadClassification, SessionObligation, SessionObligationStore,
    TenantContext,
};
use ah_recovery_capability::{Backend, ProbeOutcome};
use ah_session_supervision::{
    AGENT_EXECUTABLE_PATH_SETTING, AGENT_EXECUTABLE_SETTING, CanonicalLaunchIntent,
    CanonicalLaunchPolicyInputs, ContinuationLaunchBasis, ContinuationLaunchError,
    ContinuationLaunchSpec, PreparedTargetLaunch, TargetLaunchRefusal, admission_capability,
    continuation_launch_spec,
};
use anyhow::{Context, Result};

const AGENT_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const OTHER_DIGEST: &str =
    "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
const AGENT_PATH: &str = "/nix/store/0000-claude-code-2.1.312/bin/claude";
const RUNTIME_DIGEST: &str =
    "sha256:1111111111111111111111111111111111111111111111111111111111111111";

/// A file-backed SQLite ledger that a test closes and reopens.
struct Ledger {
    _directory: tempfile::TempDir,
    path: PathBuf,
    database: Database,
}

impl Ledger {
    async fn open() -> Result<Self> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("ledger.sqlite");
        let database = open_file(&path).await?;
        Ok(Self {
            _directory: directory,
            path,
            database,
        })
    }

    fn store(&self) -> SessionObligationStore {
        SessionObligationStore::new(self.database.pool(), &TenantContext::default())
    }

    /// Close the ledger and open the file again: only committed rows remain.
    async fn reopen(&mut self) -> Result<()> {
        self.database.pool().close().await;
        self.database = open_file(&self.path).await?;
        Ok(())
    }
}

async fn open_file(path: &Path) -> Result<Database> {
    Database::open_sqlite_path(path, &PoolConfig::default())
        .await
        .with_context(|| format!("open the ledger {}", path.display()))
}

fn probe(digest: &str) -> ProbeOutcome {
    ProbeOutcome::Succeeded {
        version_output: "2.1.312 (Claude Code)".to_string(),
        executable_digest: digest.to_string(),
    }
}

/// The policy settings a REST first launch records for Claude Code 2.1.312
/// probed with `AGENT_DIGEST`, whose resolution found `AGENT_PATH` holding
/// `path_digest`.
fn selected_settings(path_digest: &str) -> Result<BTreeMap<String, String>> {
    let decided = admission_capability(
        AgentSoftware::Claude,
        Backend::NativeCli,
        Ok(&probe(AGENT_DIGEST)),
        "latest",
    )
    .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
    .with_agent_executable_path(AGENT_PATH, path_digest);
    Ok(decided.policy_settings().into_iter().collect())
}

fn intent(session_id: &str, settings: BTreeMap<String, String>) -> CanonicalLaunchIntent {
    CanonicalLaunchIntent {
        session_id: session_id.to_string(),
        task_id: Some(format!("task:{session_id}")),
        branch_id: None,
        owner_id: None,
        launch_surface_id: "test:continuation-launch-spec".to_string(),
        agent_software: AgentSoftware::Claude,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "=2.1.312".to_string(),
        capability_revision: "claude/native_cli#test".to_string(),
        executable_identity: RUNTIME_DIGEST.to_string(),
        working_directory: "/workspace/project".to_string(),
        arguments: vec!["claude".to_string()],
        policy_settings: settings,
        environment_key_allowlist: vec!["PATH".to_string()],
        credential_references: vec!["vault://session/provider-key".to_string()],
        policies: CanonicalLaunchPolicyInputs {
            sandbox: serde_json::json!({"mode": "sandbox"}),
            approval: serde_json::json!({"mode": "ask"}),
            tools: serde_json::json!([]),
            network: serde_json::json!({"mode": "configured"}),
            filesystem: serde_json::json!({"workspace": "in-place"}),
            secrets: serde_json::json!({"referencesOnly": true}),
            resources: serde_json::json!({"executor": "local"}),
        },
        model: "recorded-model".to_string().into(),
        provider_account_reference: Some("credential-ref:provider-account".to_string()),
        import_mode: AhrImportMode::Native,
        context_policy: "fresh-start".to_string(),
        workspace_provider: "in-place".to_string(),
        runtime_payload: RuntimePayloadClassification::DevelopmentSource {
            executable_path: "/opt/ah/bin/ah".to_string(),
            artifact_identity: RUNTIME_DIGEST.to_string(),
        },
        activation_payloads: Vec::new(),
        native_identities: NativeSessionIdentities::default(),
    }
}

async fn admit(store: &SessionObligationStore, session_id: &str) -> Result<SessionObligation> {
    let admission = intent(session_id, selected_settings(AGENT_DIGEST)?).build()?;
    Ok(store.admit_start(&admission).await?)
}

/// The capsule a relaunch under `epoch` records: the pinned inputs of
/// `recorded`, the resume argv its recipe renders, and its own revision.
fn relaunch_capsule(recorded: &RedactedLaunchCapsule, epoch: u64) -> RedactedLaunchCapsule {
    let mut capsule = recorded.clone();
    capsule.revision = format!("{}:relaunch-epoch-{epoch}", recorded.revision);
    capsule.arguments.push("--resume".to_string());
    capsule
}

/// A relaunch of `session_id`: claim recovery from `epoch` and record the
/// relaunch's capsule under the new epoch.
async fn relaunch(
    store: &SessionObligationStore,
    session_id: &str,
    epoch: u64,
) -> Result<(SessionObligation, RedactedLaunchCapsule)> {
    let claim = store
        .claim_recovery(
            session_id,
            epoch,
            "supervisor:test",
            60,
            RecoveryCause::AgentCrash,
        )
        .await?;
    anyhow::ensure!(claim.claimed(), "the recovery claim from epoch {epoch}");
    let obligation = store.get(session_id).await?.context("obligation")?;
    let current = store.current_launch_capsule(&obligation).await?.context("capsule")?;
    let capsule = relaunch_capsule(&current.capsule, obligation.execution_epoch);
    store
        .record_launch_capsule(
            session_id,
            LaunchCapsuleKey {
                profile_generation: obligation.profile_generation,
                execution_epoch: obligation.execution_epoch,
            },
            &capsule,
        )
        .await?;
    Ok((store.get(session_id).await?.context("obligation")?, capsule))
}

fn prepared(capsule: &RedactedLaunchCapsule) -> PreparedTargetLaunch<'_> {
    PreparedTargetLaunch {
        agent_software: AgentSoftware::Claude,
        integration_kind: "native-cli",
        agent_version_constraint: "=2.1.312",
        capsule,
    }
}

fn drifted(spec: &ContinuationLaunchSpec, capsule: &RedactedLaunchCapsule) -> Vec<&'static str> {
    match spec.check(&prepared(capsule)) {
        Ok(()) => Vec::new(),
        Err(drift) => drift.fields.into_iter().map(|field| field.field).collect(),
    }
}

/// The capability the REST first launch records names the executable's path
/// only when the file at that path has the probed digest (SS-7, amendment
/// approved by the operator on 2026-12-18), and the ledger's first capsule
/// record holds exactly what was decided.
#[tokio::test]
async fn test_session_supervision_admission_records_executable_path_only_for_the_probed_digest()
-> Result<()> {
    let matching = selected_settings(AGENT_DIGEST)?;
    assert_eq!(
        matching.get(AGENT_EXECUTABLE_PATH_SETTING).map(String::as_str),
        Some(AGENT_PATH)
    );
    assert_eq!(
        matching.get(AGENT_EXECUTABLE_SETTING).map(String::as_str),
        Some(AGENT_DIGEST)
    );
    let replaced = selected_settings(OTHER_DIGEST)?;
    assert_eq!(
        replaced.get(AGENT_EXECUTABLE_PATH_SETTING),
        None,
        "a file replaced between the probe and the path's digest is not recorded"
    );
    assert_eq!(
        replaced.get(AGENT_EXECUTABLE_SETTING).map(String::as_str),
        Some(AGENT_DIGEST)
    );
    assert_eq!(
        admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe(AGENT_DIGEST)),
            "latest",
        )
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
        .with_agent_executable_path("", AGENT_DIGEST)
        .agent_executable_path,
        None,
        "an empty path is never recorded"
    );

    let mut ledger = Ledger::open().await?;
    let store = ledger.store();
    let without = intent("path-not-recorded", replaced).build()?;
    store.admit_start(&without).await?;
    admit(&store, "path-recorded").await?;
    drop(store);
    ledger.reopen().await?;
    let store = ledger.store();
    for (session, expected) in [
        ("path-recorded", Some(AGENT_PATH)),
        ("path-not-recorded", None),
    ] {
        let records = store.list_launch_capsules(session).await?;
        assert_eq!(records.len(), 1, "{session}: one first-launch record");
        assert_eq!(
            records[0]
                .capsule
                .policy_settings
                .get(AGENT_EXECUTABLE_PATH_SETTING)
                .map(String::as_str),
            expected,
            "{session}"
        );
        let spec = continuation_launch_spec(&store, session, None).await?;
        assert_eq!(
            spec.agent_executable.as_ref().and_then(|pinned| pinned.path.as_deref()),
            expected,
            "{session}: the relaunch spec pins the recorded path, or none"
        );
    }
    Ok(())
}

/// An automatic relaunch's spec is the obligation's current capsule record:
/// the first launch's until a relaunch records its own, then the relaunch's
/// (§3 "Launch capsules": the obligation names its current capsule).
#[tokio::test]
async fn test_session_supervision_relaunch_spec_comes_from_the_current_generations_capsule()
-> Result<()> {
    let mut ledger = Ledger::open().await?;
    let store = ledger.store();
    let admitted = admit(&store, "relaunch-current").await?;
    let first = admitted.launch_capsule.clone().context("capsule")?;
    drop(store);
    ledger.reopen().await?;
    let store = ledger.store();

    let spec = continuation_launch_spec(&store, "relaunch-current", None).await?;
    assert_eq!(
        spec.basis,
        ContinuationLaunchBasis::RecordedCapsule {
            capsule_revision: first.revision.clone(),
            profile_generation: 0,
            execution_epoch: Some(0),
        }
    );
    assert_eq!(spec.profile_generation, 0);
    assert_eq!(spec.source_execution_epoch, 0);
    assert_eq!(drifted(&spec, &first), Vec::<&str>::new());

    let (relaunched, second) = relaunch(&store, "relaunch-current", 0).await?;
    assert_eq!(relaunched.execution_epoch, 1);
    drop(store);
    ledger.reopen().await?;
    let store = ledger.store();
    let spec = continuation_launch_spec(&store, "relaunch-current", None).await?;
    assert_eq!(
        spec.basis,
        ContinuationLaunchBasis::RecordedCapsule {
            capsule_revision: second.revision.clone(),
            profile_generation: 0,
            execution_epoch: Some(1),
        },
        "the spec is read from the record the obligation names, not the first launch's"
    );
    assert_eq!(spec.source_execution_epoch, 1);
    let pinned = spec.agent_executable.clone().context("a relaunch pins the executable")?;
    assert_eq!(pinned.digest, AGENT_DIGEST);
    assert_eq!(pinned.path.as_deref(), Some(AGENT_PATH));
    assert_eq!(spec.agent_version_constraint, "=2.1.312");
    assert_eq!(drifted(&spec, &second), Vec::<&str>::new());

    // A record of another generation than the obligation's, or of a later
    // epoch, is not the obligation's current capsule.
    let current = store.current_launch_capsule(&relaunched).await?.context("capsule")?;
    let mut other_generation = current.clone();
    other_generation.profile_generation = 1;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&relaunched, Some(&other_generation), None),
        Err(TargetLaunchRefusal::CapsuleOfAnotherGeneration {
            capsule_generation: 1,
            obligation_generation: 0,
            ..
        })
    ));
    let mut ahead = current.clone();
    ahead.execution_epoch = Some(2);
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&relaunched, Some(&ahead), None),
        Err(TargetLaunchRefusal::CapsuleAheadOfEpoch {
            capsule_epoch: 2,
            obligation_epoch: 1,
            ..
        })
    ));
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&relaunched, None, None),
        Err(TargetLaunchRefusal::RecordIncomplete { field, .. }) if field == "capsule"
    ));
    Ok(())
}

/// The prepared launch that differs from the spec is refused, naming every
/// field it drifted on and only those: the executable's digest and path, each
/// alone and together, and with the model and working directory.
#[tokio::test]
async fn test_session_supervision_target_launch_check_names_every_drifted_field() -> Result<()> {
    let ledger = Ledger::open().await?;
    let store = ledger.store();
    let (_, recorded) = {
        admit(&store, "drift").await?;
        relaunch(&store, "drift", 0).await?
    };
    let spec = continuation_launch_spec(&store, "drift", None).await?;
    let with = |change: &dyn Fn(&mut RedactedLaunchCapsule)| {
        let mut capsule = recorded.clone();
        change(&mut capsule);
        drifted(&spec, &capsule)
    };
    let path = |capsule: &mut RedactedLaunchCapsule| {
        capsule.policy_settings.insert(
            AGENT_EXECUTABLE_PATH_SETTING.into(),
            "/usr/local/bin/claude".into(),
        );
    };
    let digest = |capsule: &mut RedactedLaunchCapsule| {
        capsule
            .policy_settings
            .insert(AGENT_EXECUTABLE_SETTING.into(), OTHER_DIGEST.into());
    };
    assert_eq!(with(&|_| {}), Vec::<&str>::new());
    assert_eq!(with(&path), vec![AGENT_EXECUTABLE_PATH_SETTING]);
    assert_eq!(with(&digest), vec![AGENT_EXECUTABLE_SETTING]);
    assert_eq!(
        with(&|capsule| {
            capsule.policy_settings.remove(AGENT_EXECUTABLE_PATH_SETTING);
        }),
        vec![AGENT_EXECUTABLE_PATH_SETTING],
        "a launch that resolved no recorded path is not the pinned launch"
    );
    assert_eq!(
        with(&|capsule| {
            digest(capsule);
            path(capsule);
            capsule.model = "ambient-model".to_string().into();
            capsule.working_directory = "/elsewhere".into();
        }),
        vec![
            AGENT_EXECUTABLE_SETTING,
            AGENT_EXECUTABLE_PATH_SETTING,
            "model",
            "workingDirectory"
        ]
    );
    let drift = spec
        .check(&PreparedTargetLaunch {
            agent_version_constraint: "=2.1.320",
            ..prepared(&recorded)
        })
        .expect_err("another version is refused");
    assert_eq!(
        drift.fields.iter().map(|field| field.field).collect::<Vec<_>>(),
        vec!["agentVersionConstraint"]
    );
    assert!(drift.agent_identity_drifted());
    let mut both = recorded.clone();
    digest(&mut both);
    path(&mut both);
    let drift = spec.check(&prepared(&both)).expect_err("another executable is refused");
    let message = drift.to_string();
    assert!(
        message.contains(AGENT_PATH)
            && message.contains("/usr/local/bin/claude")
            && message.contains("only an admitted profile or version transition"),
        "{message}"
    );
    Ok(())
}

/// Admit an in-place profile transition of `obligation` to the next profile
/// generation, as SS-13 admits one (`preflight`), returning its operation id.
async fn admit_transition(
    store: &SessionObligationStore,
    obligation: &SessionObligation,
    capsule: &RedactedLaunchCapsule,
) -> Result<String> {
    let session_id = obligation.session_id.as_str();
    let executor_id = "executor:transition-target".to_string();
    let target_profile = TargetExecutionProfile {
        agent_software: AgentSoftware::Claude,
        version_constraint: ">=2.1.300, <2.2.0".to_string(),
        integration: "native-cli".to_string(),
        recovery_capability_revision: obligation.capability_revision.clone().unwrap_or_default(),
        model: "transition-model".to_string(),
        provider_account_reference: capsule.provider_account_reference.clone(),
        sandbox_policy_digest: capsule.sandbox_policy_digest.clone(),
        approval_policy_digest: capsule.approval_policy_digest.clone(),
        tool_policy_digest: capsule.tool_policy_digest.clone(),
        network_policy_digest: capsule.network_policy_digest.clone(),
        filesystem_policy_digest: capsule.filesystem_policy_digest.clone(),
        secret_policy_digest: capsule.secret_policy_digest.clone(),
        resource_policy_digest: capsule.resource_policy_digest.clone(),
        activation_payloads: vec![ah_local_db::ActivationPayloadIdentity {
            component: "ah-runtime".to_string(),
            version: "m4-d8-target".to_string(),
            root: "/activation/versions/m4-d8-target".to_string(),
            source: ah_local_db::ActivationPayloadSource::ActivationStoreVersion,
        }],
        executor: ExecutorSelector::Specific(executor_id.clone()),
        import_mode: capsule.import_mode,
        context_policy: capsule.context_policy.clone(),
    };
    let root = format!("m4-d8-transition-{session_id}");
    let effects = ContinuationEffectIds::derive(&TenantContext::default(), &root, 1)?;
    let initiator = Initiator {
        kind: InitiatorKind::Developer,
        principal_id: "developer:test".to_string(),
        session_id: Some(session_id.to_string()),
        granted_scope: "session.continue".to_string(),
        request_channel: "rest".to_string(),
        causation_event_id: format!("event:{session_id}:transition"),
    };
    let mut operation = SessionContinuationOperation::new(
        effects.operation_id.clone(),
        session_id,
        obligation.execution_epoch,
        ContinuationOperationKind::ProfileTransition,
        initiator,
        target_profile,
    )?;
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: Some(executor_id.clone()),
            target_assignment_intent_id: Some(effects.target_assignment_id.clone()),
            target_resource_intent_ids: effects.resource_intent_ids.clone(),
            ..Default::default()
        },
    )?;
    store
        .admit_continuation(&ContinuationAdmission {
            operation,
            approval: None,
            target_profile_generation: obligation.profile_generation + 1,
            root_idempotency_key: root.clone(),
            target_assignment: Some(ExecutorSessionAssignment::new(
                effects.target_assignment_id.clone(),
                session_id,
                &executor_id,
                obligation.profile_generation + 1,
                obligation.execution_epoch + 1,
                effects.resource_intent_ids.clone(),
            )?),
            target_resource_plans: vec![ResourceIntentPlan {
                branch_id: format!("branch-m4-d8-{session_id}"),
                provider: ResourceProvider::Devcontainer,
                resource_kind: "replacement-runtime".to_string(),
                planned_name: format!("m4-d8-target-{session_id}"),
                idempotency_token: effects.resource_intent_ids[0].clone(),
            }],
            fork: None,
        })
        .await?;
    Ok(effects.operation_id)
}

/// An admitted, open, in-place profile transition of the obligation's epoch
/// and next generation resolves to its target generation's profile (§3
/// "`ContinuationLaunchSpec`": "the admitted, open operation's target profile
/// (§7.3) at the next profile generation"); one of a stale epoch or a skipped
/// generation is refused, by name.
#[tokio::test]
async fn test_session_supervision_transition_spec_resolves_the_target_generation() -> Result<()> {
    let mut ledger = Ledger::open().await?;
    let store = ledger.store();
    admit(&store, "transition").await?;
    let (obligation, current_capsule) = relaunch(&store, "transition", 0).await?;
    let operation_id = admit_transition(&store, &obligation, &current_capsule).await?;
    drop(store);
    ledger.reopen().await?;
    let store = ledger.store();

    let spec = continuation_launch_spec(&store, "transition", Some(&operation_id)).await?;
    assert_eq!(spec.profile_generation, 1, "the next profile generation");
    assert_eq!(spec.source_execution_epoch, 1);
    assert_eq!(
        spec.basis,
        ContinuationLaunchBasis::AdmittedProfileTransition {
            operation_id: operation_id.clone(),
            state: ContinuationOperationState::Preflight,
            source_capsule_revision: current_capsule.revision.clone(),
        },
        "the source is the obligation's current capsule record"
    );
    assert_eq!(spec.agent_version_constraint, ">=2.1.300, <2.2.0");
    assert!(
        spec.agent_executable.is_none(),
        "the target's own probe selects it"
    );
    assert!(spec.workspace.is_none() && spec.credential_references.is_none());
    // The target launch of the transition: another model and executable,
    // the target's payload, a version inside the constraint.
    let mut target = current_capsule.clone();
    target.model = "transition-model".to_string().into();
    target
        .policy_settings
        .insert(AGENT_EXECUTABLE_SETTING.into(), OTHER_DIGEST.into());
    target.activation_payloads = spec.activation_payloads.clone().context("payloads")?;
    spec.check(&PreparedTargetLaunch {
        agent_version_constraint: "=2.1.320",
        ..prepared(&target)
    })
    .map_err(|drift| anyhow::anyhow!("{drift}"))?;
    let relaunch_spec = continuation_launch_spec(&store, "transition", None).await?;
    assert!(
        relaunch_spec.check(&prepared(&target)).is_err(),
        "without the transition the target launch is refused"
    );

    let obligation = store.get("transition").await?.context("obligation")?;
    let current = store.current_launch_capsule(&obligation).await?;
    let stored = store.get_continuation(&operation_id).await?.context("operation")?;
    let mut skipped = stored.clone();
    skipped.target_profile_generation = obligation.profile_generation + 2;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&obligation, current.as_ref(), Some(&skipped)),
        Err(TargetLaunchRefusal::WrongTargetGeneration {
            target: 2,
            expected: 1,
            ..
        })
    ));
    let mut same = stored.clone();
    same.target_profile_generation = obligation.profile_generation;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&obligation, current.as_ref(), Some(&same)),
        Err(TargetLaunchRefusal::WrongTargetGeneration {
            target: 0,
            expected: 1,
            ..
        })
    ));
    let mut advanced = obligation.clone();
    advanced.execution_epoch += 1;
    assert!(matches!(
        ContinuationLaunchSpec::resolve(&advanced, current.as_ref(), Some(&stored)),
        Err(TargetLaunchRefusal::StaleOperationEpoch {
            operation_epoch: 1,
            obligation_epoch: 2,
            ..
        })
    ));
    assert!(matches!(
        continuation_launch_spec(&store, "transition", Some("no-such-operation")).await,
        Err(ContinuationLaunchError::Refused(
            TargetLaunchRefusal::UnknownOperation { .. }
        ))
    ));
    Ok(())
}

fn cancelled(session_id: &str, epoch: u64) -> Result<SessionObligationState> {
    let authorization_id = format!("authorization:{session_id}:{epoch}");
    let mut state = SessionObligationState::new(
        session_id,
        epoch,
        DesiredProgress::Progressing,
        ObservedExecution::Recovering,
    )?;
    state.transition_desired_progress(
        DesiredProgress::Terminal,
        Some(TerminalTransitionEvidence::AuthorizedAction {
            acceptance: AuthorizedTerminalAcceptance {
                ah_session_id: session_id.to_string(),
                accepted_execution_epoch: epoch,
                action: TerminalAction {
                    kind: TerminalActionKind::Cancel,
                    action_id: format!("action:{session_id}:{epoch}"),
                    authorization_id: authorization_id.clone(),
                    initiator: Initiator {
                        kind: InitiatorKind::Developer,
                        principal_id: "developer:test".to_string(),
                        session_id: Some(session_id.to_string()),
                        granted_scope: "session.cancel".to_string(),
                        request_channel: "rest".to_string(),
                        causation_event_id: format!("event:{session_id}:cancel"),
                    },
                    source_execution_fenced: true,
                },
                authorization_acceptance_id: format!("authorization-acceptance:{session_id}"),
                accepted_authorization_id: authorization_id,
                authorization_confirmed: true,
                durable_acceptance_event_id: format!("event:{session_id}:authorized-terminal"),
                staleness_decision_id: format!("staleness:{session_id}"),
                no_newer_claim_or_input: true,
                publisher_fencing_decision_id: format!("publisher-fence:{session_id}"),
                all_publishers_fenced_or_absent: true,
            },
        }),
    )?;
    Ok(state)
}

/// A closed (terminal) obligation has no target launch: neither a relaunch
/// nor a transition resolves a spec for it, and no capsule is recorded for
/// it; an unknown session has none either.
#[tokio::test]
async fn test_session_supervision_closed_obligation_has_no_continuation_launch_spec() -> Result<()>
{
    let mut ledger = Ledger::open().await?;
    let store = ledger.store();
    admit(&store, "closed").await?;
    let (obligation, capsule) = relaunch(&store, "closed", 0).await?;
    let operation_id = admit_transition(&store, &obligation, &capsule).await?;
    continuation_launch_spec(&store, "closed", None).await?;
    continuation_launch_spec(&store, "closed", Some(&operation_id)).await?;
    assert!(
        store
            .commit_terminal(
                &cancelled("closed", obligation.execution_epoch)?,
                obligation.claim_epoch
            )
            .await?,
        "the cancel commits"
    );
    drop(store);
    ledger.reopen().await?;
    let store = ledger.store();
    for operation in [None, Some(operation_id.as_str())] {
        assert!(
            matches!(
                continuation_launch_spec(&store, "closed", operation).await,
                Err(ContinuationLaunchError::Refused(
                    TargetLaunchRefusal::Terminal { .. }
                ))
            ),
            "{operation:?}"
        );
    }
    let refused = store
        .record_launch_capsule(
            "closed",
            LaunchCapsuleKey {
                profile_generation: 0,
                execution_epoch: obligation.execution_epoch,
            },
            &relaunch_capsule(&capsule, 9),
        )
        .await;
    assert!(
        refused.is_err(),
        "no capsule for a closed obligation: {refused:?}"
    );
    assert!(matches!(
        continuation_launch_spec(&store, "never-admitted", None).await,
        Err(ContinuationLaunchError::Refused(
            TargetLaunchRefusal::NoObligation { .. }
        ))
    ));
    Ok(())
}
