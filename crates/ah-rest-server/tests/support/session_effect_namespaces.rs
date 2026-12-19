// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The real signed, restricted request connection must preserve effect isolation.
use super::*;
use ah_domain_types::{
    AgentSoftware, AhrImportMode, ContinuationOperationEvidence, ContinuationOperationKind,
    ContinuationOperationState, DesiredProgress, ExecutorSelector, ExecutorSessionAssignment,
    Initiator, InitiatorKind, ObservedExecution, RecoveryCause, SessionContinuationOperation,
    SessionObligationState, TargetExecutionProfile,
};
use ah_local_db::{
    ContinuationAdmission, Database, NativeSessionIdentities, NewSessionObligation, PoolConfig,
    RedactedLaunchCapsule, RuntimePayloadClassification, SessionObligationStore, TenantContext,
    TenantId, TenantTransactionContext,
};
use anyhow::{Context, Result, ensure};
use async_trait::async_trait;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

#[derive(Debug)]
struct SignedContext(ah_platform_api::security::OrgContextSigner);

#[async_trait]
impl TenantTransactionContext for SignedContext {
    async fn establish(
        &self,
        tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        org_id: &str,
    ) -> std::result::Result<(), sqlx::Error> {
        ah_platform_api::security::set_org_context(tx, &self.0, org_id).await
    }
}

fn launch(session: &str, root: &str) -> Result<NewSessionObligation> {
    let digest = format!("sha256:{}", "a".repeat(64));
    Ok(NewSessionObligation {
        obligation_id: format!("obligation:{session}"),
        session_id: session.to_string(),
        task_id: None,
        branch_id: None,
        owner_id: None,
        launch_surface_id: "test:signed-request".to_string(),
        state: SessionObligationState::new(
            session,
            0,
            DesiredProgress::Progressing,
            ObservedExecution::Absent,
        )?,
        profile_generation: 0,
        agent_software: AgentSoftware::Codex,
        integration_kind: "native-cli".to_string(),
        agent_version_constraint: "fixture-v1".to_string(),
        capability_revision: "fixture-r1".to_string(),
        native_identities: NativeSessionIdentities::default(),
        launch_capsule: RedactedLaunchCapsule {
            revision: format!("capsule:{session}"),
            executable_identity: digest.clone(),
            runtime_identity: "test:development".to_string(),
            working_directory: std::env::current_dir()?.to_string_lossy().into_owned(),
            arguments: vec![],
            policy_settings: BTreeMap::new(),
            environment_key_allowlist: vec![],
            credential_references: vec![],
            sandbox_policy_digest: digest.clone(),
            approval_policy_digest: digest.clone(),
            tool_policy_digest: digest.clone(),
            network_policy_digest: digest.clone(),
            filesystem_policy_digest: digest.clone(),
            secret_policy_digest: digest.clone(),
            resource_policy_digest: digest.clone(),
            model: "fixture-model".to_string().into(),
            provider_account_reference: None,
            import_mode: AhrImportMode::Native,
            context_policy: "complete-ahr-prefix".to_string(),
            workspace_provider: "test".to_string(),
            activation_payloads: vec![],
            runtime_payload: RuntimePayloadClassification::DevelopmentSource {
                executable_path: std::env::current_exe()?.to_string_lossy().into_owned(),
                artifact_identity: digest,
            },
        },
        start_effect_root_id: root.to_string(),
        prerequisite: None,
        last_event_id: None,
    })
}

fn transition(
    launch: &NewSessionObligation,
    root: &str,
    ids: &ah_local_db::ContinuationEffectIds,
) -> Result<ContinuationAdmission> {
    let capsule = &launch.launch_capsule;
    let target = TargetExecutionProfile {
        agent_software: launch.agent_software,
        version_constraint: launch.agent_version_constraint.clone(),
        integration: launch.integration_kind.clone(),
        recovery_capability_revision: launch.capability_revision.clone(),
        model: "target-model".to_string(),
        provider_account_reference: None,
        sandbox_policy_digest: capsule.sandbox_policy_digest.clone(),
        approval_policy_digest: capsule.approval_policy_digest.clone(),
        tool_policy_digest: capsule.tool_policy_digest.clone(),
        network_policy_digest: capsule.network_policy_digest.clone(),
        filesystem_policy_digest: capsule.filesystem_policy_digest.clone(),
        secret_policy_digest: capsule.secret_policy_digest.clone(),
        resource_policy_digest: capsule.resource_policy_digest.clone(),
        activation_payloads: vec![ah_local_db::ActivationPayloadIdentity {
            component: "agent".to_string(),
            version: "target-v1".to_string(),
            root: std::env::current_dir()?.to_string_lossy().into_owned(),
            source: ah_local_db::ActivationPayloadSource::ActivationStoreVersion,
        }],
        executor: ExecutorSelector::Specific("target-executor".to_string()),
        import_mode: AhrImportMode::Native,
        context_policy: capsule.context_policy.clone(),
    };
    let initiator = Initiator {
        kind: InitiatorKind::Developer,
        principal_id: "test:developer".to_string(),
        session_id: Some(launch.session_id.clone()),
        granted_scope: "session.continue".to_string(),
        request_channel: "rest".to_string(),
        causation_event_id: format!("event:{}:continue", launch.session_id),
    };
    let mut operation = SessionContinuationOperation::new(
        ids.operation_id.clone(),
        &launch.session_id,
        0,
        ContinuationOperationKind::ProfileTransition,
        initiator,
        target,
    )?;
    operation.transition_to(
        ContinuationOperationState::Preflight,
        ContinuationOperationEvidence {
            resolved_target_executor_id: Some("target-executor".to_string()),
            target_assignment_intent_id: Some(ids.target_assignment_id.clone()),
            target_resource_intent_ids: ids.resource_intent_ids.clone(),
            ..Default::default()
        },
    )?;
    Ok(ContinuationAdmission {
        operation,
        approval: None,
        target_profile_generation: 1,
        root_idempotency_key: root.to_string(),
        target_assignment: Some(ExecutorSessionAssignment::new(
            &ids.target_assignment_id,
            &launch.session_id,
            "target-executor",
            1,
            1,
            ids.resource_intent_ids.clone(),
        )?),
        target_resource_plans: vec![ah_local_db::ResourceIntentPlan {
            branch_id: ids.branch_intent_id.clone(),
            provider: ah_local_db::ResourceProvider::Devcontainer,
            resource_kind: "target-runtime".to_string(),
            planned_name: ids.resource_intent_ids[0].clone(),
            idempotency_token: ids.resource_intent_ids[0].clone(),
        }],
        fork: None,
    })
}

/// @spec specs/Agent-Session-Supervision.md#11-security-and-isolation
#[tokio::test]
async fn test_session_supervision_effect_namespaces_signed_request_role_pg() {
    let mut log = FailureLog::new("effect-namespaces-signed-request");
    let admin_url = admin_postgres_url().expect("canonical target must supply real PostgreSQL");
    let database_name = format!("effects_request_{}", uniq());
    let url = create_test_database(&admin_url, &database_name).await;
    let isolated_names = PgNames::with_suffix(&uniq());
    // RAII from here on: an abort below must not leave this fixture's owner in
    // the cluster-global crypto executor. See `guard_hosted_fixture`.
    let mut fixture = guard_hosted_fixture(&admin_url, &database_name, &isolated_names);
    let mut names = isolated_names.clone();
    // Only the data schema is production-shaped inside this owned database.
    // Security schema and every cluster-global role retain the exact isolated
    // identities. The fixture guard drops this database first and then releases
    // the roles through the untouched isolated authority, never `public`.
    names.schema = "public".to_string();
    let mut cleanup_binding = names.clone();
    cleanup_binding.schema.clone_from(&isolated_names.schema);
    assert_eq!(cleanup_binding, isolated_names);
    let result: Result<()> = async {
        run_migration(MigrationConfig { migration_database_url: url.clone(), org_context_key: test_support::org_context_key_for_tests(), phase: MigrationPhase::FullCurrent, platform_names: Some(names.clone()), hosted_migrator: test_support::hosted_migrator_for_tests() }).await?;
        let owner = admin_pool(&url).await;
        let tenants = [uuid::Uuid::new_v4().to_string(), uuid::Uuid::new_v4().to_string()];
        for id in &tenants {
            sqlx::query("INSERT INTO orgs (id, name, slug, status, plan) VALUES ($1::uuid, $2, $3, 'active', 'team')").bind(id).bind(id).bind(id).execute(&owner).await?;
        }
        let request_url = test_support::prepare_request_login(&owner, &url, &names).await;
        let database = Database::connect_existing_postgres(&request_url, &PoolConfig::default()).await?
            .with_tenant_transaction_context(Arc::new(SignedContext(test_support::org_context_signer_for_names(&names))));
        let identity: String = sqlx::query_scalar("SELECT session_user::text").fetch_one(database.pool()).await?;
        ensure!(identity == names.request && identity != names.owner, "must use actual restricted request login");
        let posture: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_roles WHERE rolname = session_user AND NOT rolsuper AND NOT rolbypassrls").fetch_one(database.pool()).await?;
        ensure!(posture == 1);
        let ledger_posture: Vec<String> = sqlx::query_scalar("SELECT relname::text || ':enabled=' || relrowsecurity::text || ':forced=' || relforcerowsecurity::text FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relname IN ('session_obligations','session_continuation_operations','session_recovery_attempts','executor_session_assignments') ORDER BY relname").fetch_all(&owner).await?;
        log.record(format!("ledger RLS posture: {ledger_posture:?}"));
        let forced: i64 = sqlx::query_scalar("SELECT count(*) FROM pg_class WHERE relnamespace = 'public'::regnamespace AND relname IN ('session_obligations','session_continuation_operations','session_recovery_attempts','executor_session_assignments') AND relrowsecurity AND relforcerowsecurity").fetch_one(&owner).await?;
        ensure!(forced == 4, "all ledger tables require real forced RLS; posture: {ledger_posture:?}");
        // Diagnostic only: the resource-table ownership/RLS gap is a separate
        // M1 correction. Do not mistake namespaced IDs for database isolation,
        // or encode today's missing policies as a required test outcome.
        let resource_posture: Vec<String> = sqlx::query_scalar("SELECT relname::text || ':enabled=' || relrowsecurity::text || ':forced=' || relforcerowsecurity::text FROM pg_class WHERE relnamespace='public'::regnamespace AND relname IN ('resource_branches','resource_intents') ORDER BY relname").fetch_all(&owner).await?;
        log.record(format!("resource RLS diagnostic (not namespace acceptance): {resource_posture:?}"));
        let contexts = tenants.iter().map(|id| Ok(TenantContext::new(TenantId::new(id)?))).collect::<Result<Vec<_>>>()?;
        let stores = contexts.iter().map(|tenant| SessionObligationStore::for_database(&database, tenant)).collect::<Vec<_>>();
        let mut keys = BTreeSet::new();
        for (index, store) in stores.iter().enumerate() {
            let session = uuid::Uuid::new_v4().to_string();
            let admission = launch(&session, "identical-start-root")?;
            store.admit_start(&admission).await?;
            let ids = store.continuation_effect_ids("identical-continuation-root", 1).await?;
            let request = transition(&admission, "identical-continuation-root", &ids)?;
            ensure!(!store.admit_continuation(&request).await?.replayed);
            ensure!(store.admit_continuation(&request).await?.replayed);
            ensure!(keys.insert(ids.operation_id.clone()) && keys.insert(ids.target_assignment_id.clone()));
            ensure!(stores[1-index].get(&session).await?.is_none());
            ensure!(stores[1-index].get_continuation(&ids.operation_id).await?.is_none());
            ensure!(stores[1-index].get_assignment(&ids.target_assignment_id).await?.is_none());
            ensure!(keys.insert(ids.resource_intent_ids[0].clone()));
            // The admission's resource-plan branch (the ledger's ownership
            // root) is committed owned by the admitting org, the column
            // forced RLS on `resource_branches` is keyed by.
            let branch_owner: Option<String> = sqlx::query_scalar("SELECT CAST(owner_org_id AS TEXT) FROM resource_branches WHERE id = $1").bind(&ids.branch_intent_id).fetch_optional(&owner).await?.flatten();
            ensure!(branch_owner.as_deref() == Some(contexts[index].org_id().as_str()), "resource-plan branch must be owned by the admitting org: {branch_owner:?}");
            let (_, fence) = store.issue_allocation_fence(&admission, None).await?;
            ensure!(keys.insert(fence.context("allocation fence")?.allocation_effect_id().to_string()));
            let recovery_session = uuid::Uuid::new_v4().to_string();
            store.admit_start(&launch(&recovery_session, "identical-recovery-start")?).await?;
            let authority = store.claim_recovery(&recovery_session, 0, "signed-owner", 60, RecoveryCause::AgentCrash).await?.authority.context("claim authority")?;
            // A recovery attempt persists the generation's instruction (SS-12).
            let instruction = ah_domain_types::session_supervision::RecoveryInstruction::new(
                ah_domain_types::session_supervision::RecoveryInstructionIdentity { session_id: recovery_session.clone(), recovery_generation: authority.recovery_attempt },
                ah_domain_types::session_supervision::RecoveryEvidence::new(ah_domain_types::session_supervision::RecoveryEvidenceRecord::Crash {
                    crash: ah_domain_types::session_supervision::CrashEvidence::AbnormalExit { code: 3 },
                })?,
                None,
            )?;
            // The instruction refers to its evidence's record, stored first
            // (Agent Session Supervision §5 "Persistence").
            store.record_recovery_evidence(&ah_local_db::NewRecoveryEvidence {
                evidence_record_id: format!("crash-evidence:{recovery_session}"),
                session_id: recovery_session.clone(),
                execution_epoch: 0,
                source: "test-supervisor".to_string(),
                evidence: instruction.evidence().clone(),
            }).await?;
            let attempt = store.record_recovery_attempt(&recovery_session, &authority, RecoveryCause::AgentCrash, "identical-provider-root", Some(&instruction)).await?;
            ensure!(attempt.provider_effect_id != "identical-provider-root");
            ensure!(keys.insert(attempt.recovery_attempt_id.clone()) && keys.insert(attempt.provider_effect_id.clone()));
            ensure!(store.record_recovery_attempt(&recovery_session, &authority, RecoveryCause::AgentCrash, "identical-provider-root", Some(&instruction)).await? == attempt);
            let mut tx = database.begin_tenant_tx(contexts[1-index].org_id().as_str()).await?;
            let leaked: i64 = sqlx::query_scalar("SELECT count(*) FROM session_obligations WHERE session_id = $1").bind(&session).fetch_one(&mut *tx).await?;
            ensure!(leaked == 0, "database RLS, not just store predicates, must deny cross-tenant reads");
            tx.commit().await?;
        }
        log.record(format!("signed non-owner request role: {} distinct persisted start, continuation, assignment and recovery/provider keys; replay and forced-RLS denial passed", keys.len()));
        database.pool().close().await;
        owner.close().await;
        Ok(())
    }.await;
    if let Err(error) = &result {
        log.record(format!("namespace proof failed before cleanup: {error:#}"));
    }
    fixture.release().await;
    if let Err(error) = result {
        panic!("signed request-role namespace regression failed: {error:#}");
    }
    log.record("owned database dropped and isolated roles released by the fixture guard");
}
