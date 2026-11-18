// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent Session Supervision M2 P4: a capability revision recorded in the
//! real obligation ledger is re-resolved at recovery
//! (`specs/Agent-Session-Supervision.md` §6, SS-7 and SS-8), and the
//! generated capability report never shows an entry that promises no
//! supervision as supported.
//!
//! An obligation is admitted through the production construction
//! (`admission_capability` → `CanonicalLaunchIntent::build` →
//! `SessionObligationStore::admit_start`) into a real SQLite ledger and read
//! back. Recovery then re-resolves what was stored: against the unchanged
//! registry it recovers; after the entry's recipe is bumped it is refused
//! until a compatible migration lists the pair; and the production migration
//! table admits the Claude Code revision `agents` builds recorded before
//! M2 P3 bumped it.
//!
//! No mocks. The probe outcomes are values (the real probe has its own tests
//! in `ah_agents::recovery_probe`); the bumped registry is the production
//! registry with one entry's recipe changed, which is exactly what a recipe
//! change produces.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;

use ah_domain_types::{AgentSoftware, AhrImportMode};
use ah_local_db::{
    Database, NativeSessionIdentities, RuntimePayloadClassification, SessionObligation,
    SessionObligationStore, TenantContext,
};
use ah_recovery_capability::{
    Backend, COMPATIBLE_MIGRATIONS, CompatibleMigration, Operation, ProbeOutcome, Refusal,
    Registry, registry,
};
use ah_session_supervision::{
    AGENT_EXECUTABLE_SETTING, CAPABILITY_SELECTION_SETTING, CanonicalLaunchIntent,
    CanonicalLaunchPolicyInputs, admission_capability, integration_kind, recovery_capability,
    recovery_capability_in,
};
use anyhow::{Context, Result};

const AGENT_DIGEST: &str =
    "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
const RUNTIME_DIGEST: &str =
    "sha256:fedcba9876543210fedcba9876543210fedcba9876543210fedcba9876543210";
/// The Claude Code revision production launches recorded between commits
/// c8c607caf6 and b7de599dbb (before M2 P3 bumped the entry to r3).
const CLAUDE_R2: &str = "claude/native_cli@2.1.312..=2.1.312#r2+sha256:2ade28b597f93a046314d9a558c780d1baad1684f93557f0c18efbe1bf8d301d";

struct TestLog(PathBuf);

impl TestLog {
    fn new(name: &str) -> Self {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-logs/ah-session-supervision/capability-selection");
        std::fs::create_dir_all(&directory).expect("create test log directory");
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos();
        let path = directory.join(format!("{name}-{}-{nonce}.log", std::process::id()));
        std::fs::write(&path, format!("test={name}\n")).expect("create test log");
        Self(path)
    }

    fn record(&self, message: impl AsRef<str>) {
        let mut file = OpenOptions::new().append(true).open(&self.0).expect("open test log");
        writeln!(file, "{}", message.as_ref()).expect("append test log");
    }

    fn hint(&self) -> String {
        let size = std::fs::metadata(&self.0).map(|metadata| metadata.len()).unwrap_or(0);
        format!("full log: {} ({size} bytes)", self.0.display())
    }
}

fn probe(version: &str) -> ProbeOutcome {
    ProbeOutcome::Succeeded {
        version_output: format!("{version} (Claude Code)"),
        executable_digest: AGENT_DIGEST.to_string(),
    }
}

/// A development-source launch intent of Claude Code's native CLI that
/// records `capability_revision`, `version` and `settings`, as the REST
/// launch adapter builds one.
fn intent(
    session_id: &str,
    capability_revision: &str,
    version: &str,
    settings: Vec<(String, String)>,
) -> CanonicalLaunchIntent {
    let mut policy_settings = BTreeMap::new();
    policy_settings.extend(settings);
    CanonicalLaunchIntent {
        session_id: session_id.to_string(),
        task_id: None,
        branch_id: None,
        owner_id: None,
        launch_surface_id: "test:capability-migration".to_string(),
        agent_software: AgentSoftware::Claude,
        integration_kind: integration_kind(Backend::NativeCli).to_string(),
        agent_version_constraint: version.to_string(),
        capability_revision: capability_revision.to_string(),
        executable_identity: RUNTIME_DIGEST.to_string(),
        working_directory: "/workspace/project".to_string(),
        arguments: vec!["claude".to_string(), "--no-record".to_string()],
        policy_settings,
        environment_key_allowlist: vec!["PATH".to_string()],
        credential_references: Vec::new(),
        policies: CanonicalLaunchPolicyInputs {
            sandbox: serde_json::json!({"mode": "development"}),
            approval: serde_json::Value::Null,
            tools: serde_json::json!([]),
            network: serde_json::Value::Null,
            filesystem: serde_json::json!({"workspaceProvider": "in-place"}),
            secrets: serde_json::json!({"referencesOnly": true}),
            resources: serde_json::json!({"executor": "local"}),
        },
        model: ah_local_db::LaunchModelSelection::AgentDefault,
        provider_account_reference: None,
        import_mode: AhrImportMode::Native,
        context_policy: "fresh-start".to_string(),
        workspace_provider: "in-place".to_string(),
        runtime_payload: RuntimePayloadClassification::DevelopmentSource {
            executable_path: "/opt/agent-harbor/bin/ah".to_string(),
            artifact_identity: RUNTIME_DIGEST.to_string(),
        },
        activation_payloads: Vec::new(),
        native_identities: NativeSessionIdentities::default(),
    }
}

async fn admit(
    obligations: &SessionObligationStore,
    intent: CanonicalLaunchIntent,
) -> Result<SessionObligation> {
    let session_id = intent.session_id.clone();
    obligations.admit_start(&intent.build()?).await?;
    obligations
        .get(&session_id)
        .await?
        .with_context(|| format!("no obligation was stored for {session_id}"))
}

/// The production registry with Claude Code's resume recipe changed and its
/// revision bumped: what a recipe change makes of the registry.
fn bumped_registry() -> (Registry, String) {
    let current = registry()
        .classification(AgentSoftware::Claude, Backend::NativeCli)
        .expect("claude entry");
    let mut bumped = current.clone();
    match &mut bumped.operations.resume {
        Operation::Launch { recipe } => recipe.argv.reverse(),
        other => panic!("claude resumes by a launch, not {other:?}"),
    }
    bumped.revision += 1;
    let bumped_id = bumped.revision_id();
    let entries = registry()
        .entries()
        .iter()
        .map(|entry| {
            if std::ptr::eq(entry, current) {
                bumped.clone()
            } else {
                entry.clone()
            }
        })
        .collect();
    (Registry::from_entries(entries), bumped_id)
}

fn tag(result: &Result<ah_recovery_capability::RecoverySelection<'_>, Refusal>) -> String {
    match result {
        Ok(selected) if selected.migrated => "migrated".to_string(),
        Ok(_) => "unchanged".to_string(),
        Err(refusal) => ah_session_supervision::capability_selection::refusal_tag(refusal),
    }
}

#[tokio::test]
async fn test_session_supervision_capability_revision_round_trip_requires_migration() -> Result<()>
{
    let log =
        TestLog::new("test_session_supervision_capability_revision_round_trip_requires_migration");
    let result: Result<()> = async {
        let database = Database::open_in_memory().await.context("open SQLite")?;
        let obligations = SessionObligationStore::new(database.pool(), &TenantContext::default());

        // Admission: an in-range probe selects the entry, and the ledger
        // keeps exactly what was selected.
        let selected = admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe("2.1.312")),
            "latest",
        )
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        let recorded = admit(
            &obligations,
            intent(
                "session-current",
                &selected.capability_revision,
                &selected.agent_version_constraint,
                selected.policy_settings(),
            ),
        )
        .await?;
        let current_id = registry()
            .classification(AgentSoftware::Claude, Backend::NativeCli)
            .map_err(|refusal| anyhow::anyhow!("{refusal}"))?
            .revision_id();
        log.record(format!("recorded {:?}", recorded.capability_revision));
        assert_eq!(
            recorded.capability_revision.as_deref(),
            Some(current_id.as_str())
        );
        assert_eq!(
            recorded.agent_version_constraint.as_deref(),
            Some("=2.1.312")
        );
        assert_eq!(recorded.integration_kind.as_deref(), Some("native-cli"));
        let settings = &recorded.launch_capsule.as_ref().context("capsule")?.policy_settings;
        assert_eq!(
            settings.get(CAPABILITY_SELECTION_SETTING).map(String::as_str),
            Some("selected")
        );
        assert_eq!(
            settings.get(AGENT_EXECUTABLE_SETTING).map(String::as_str),
            Some(AGENT_DIGEST)
        );

        // Recovery against the unchanged registry recovers it, and a fresh
        // probe outside the range is still refused.
        let unchanged = recovery_capability(&recorded, &probe("2.1.312"));
        log.record(format!("unchanged: {unchanged:?}"));
        assert_eq!(tag(&unchanged), "unchanged");
        assert_eq!(
            tag(&recovery_capability(&recorded, &probe("2.1.313"))),
            "version_outside_range"
        );
        assert_eq!(
            tag(&recovery_capability(
                &recorded,
                &ProbeOutcome::Failed {
                    reason: "claude: not found".to_string()
                }
            )),
            "probe_failed"
        );

        // The recipe is bumped: the stored revision no longer recovers ...
        let (bumped, bumped_id) = bumped_registry();
        assert_ne!(bumped_id, current_id);
        let refused = recovery_capability_in(&bumped, &[], &recorded, &probe("2.1.312"));
        log.record(format!("bumped, no migration: {refused:?}"));
        match &refused {
            Err(Refusal::RevisionNotMigrated {
                recorded: from,
                current,
            }) => {
                assert_eq!(from, &current_id);
                // The refusal lists the current revision of every Claude Code
                // entry, one per tested range, in registry order: the bumped
                // revision of the entry the record's range selects, and no
                // longer the recorded one.
                let listed: Vec<&str> = current.split(", ").collect();
                let expected: Vec<String> = bumped
                    .entries_of(AgentSoftware::Claude, Backend::NativeCli)
                    .iter()
                    .map(|entry| entry.revision_id())
                    .collect();
                assert_eq!(listed, expected);
                assert!(
                    listed.contains(&bumped_id.as_str()),
                    "{current} does not list {bumped_id}"
                );
                assert!(
                    !listed.contains(&current_id.as_str()),
                    "{current} still lists the recorded {current_id}"
                );
            }
            other => panic!("a bumped recipe recovered without a migration: {other:?}"),
        }
        assert_eq!(
            tag(&recovery_capability_in(
                &bumped,
                COMPATIBLE_MIGRATIONS,
                &recorded,
                &probe("2.1.312")
            )),
            "revision_not_migrated",
            "the production table does not admit an unlisted bump"
        );
        // ... until a compatible migration lists the pair.
        let pair = [CompatibleMigration {
            from: &current_id,
            to: &bumped_id,
            justification: "test: the bumped recipe is declared compatible for this check",
        }];
        let admitted = recovery_capability_in(&bumped, &pair, &recorded, &probe("2.1.312"));
        log.record(format!("bumped, migration: {admitted:?}"));
        let admitted = admitted.map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        assert!(admitted.migrated);
        assert_eq!(admitted.recorded_revision, current_id);
        assert_eq!(admitted.selection.revision_id, bumped_id);

        // The production table admits the revision `agents` recorded before
        // M2 P3 bumped Claude Code to r3, read back from the ledger.
        let upstream = admit(
            &obligations,
            intent("session-upstream-r2", CLAUDE_R2, "latest", Vec::new()),
        )
        .await?;
        let migrated = recovery_capability(&upstream, &probe("2.1.312"));
        log.record(format!("upstream r2: {migrated:?}"));
        assert_eq!(tag(&migrated), "migrated");
        // The same record under another integration is refused: a revision
        // migrates only to the entry of its own key.
        let mut through_acp = upstream.clone();
        through_acp.integration_kind = Some(integration_kind(Backend::AcpAdapter).to_string());
        assert_eq!(
            tag(&recovery_capability(&through_acp, &probe("2.1.312"))),
            "revision_not_migrated"
        );

        // A launch whose admission refused the selection was never promised
        // supervision, so recovery refuses it even when a later probe would
        // select the entry.
        let refused_at_admission = admission_capability(
            AgentSoftware::Claude,
            Backend::NativeCli,
            Ok(&probe("2.1.313")),
            "latest",
        )
        .map_err(|refusal| anyhow::anyhow!("{refusal}"))?;
        assert!(refused_at_admission.refusal.is_some());
        let refused_record = admit(
            &obligations,
            intent(
                "session-refused",
                &refused_at_admission.capability_revision,
                &refused_at_admission.agent_version_constraint,
                refused_at_admission.policy_settings(),
            ),
        )
        .await?;
        let after_refusal = recovery_capability(&refused_record, &probe("2.1.312"));
        log.record(format!("refused at admission: {after_refusal:?}"));
        match &after_refusal {
            Err(Refusal::SelectionRefusedAtAdmission { selection }) => {
                assert_eq!(selection, "refused:version_outside_range");
            }
            other => panic!("a launch refused at admission was recovered: {other:?}"),
        }

        // A record without what recovery needs is refused, never defaulted.
        let mut incomplete = recorded.clone();
        incomplete.capability_revision = None;
        assert_eq!(
            tag(&recovery_capability(&incomplete, &probe("2.1.312"))),
            "record_incomplete"
        );
        let mut unknown_kind = recorded.clone();
        unknown_kind.integration_kind = Some("cloud-job".to_string());
        assert_eq!(
            tag(&recovery_capability(&unknown_kind, &probe("2.1.312"))),
            "unknown_integration_kind"
        );
        Ok(())
    }
    .await;
    match &result {
        Err(error) => log.record(format!("FAIL: {error:#}")),
        Ok(()) => log.record("status=passed"),
    }
    // A failure names the log and its size, not its content.
    result.map_err(|error| error.context(log.hint()))
}

/// §6 and §13: the generated capability report (`ah-session-supervision-
/// capabilities`) renders an entry as supported only when it promises
/// supervision (`Supported` with an evidence test). Every `Unproven` and
/// `Blocked` entry renders as such, so no row of the generated document can
/// read as a passing cell for an entry that has no proof.
#[test]
fn test_session_supervision_capability_report_never_passes_unproven() {
    let log = TestLog::new("test_session_supervision_capability_report_never_passes_unproven");
    let report = ah_session_supervision::render_capability_report_markdown();
    let rows = ah_session_supervision::registry_capability_rows();
    let mut failures = Vec::new();
    assert_eq!(rows.len(), registry().entries().len());
    let mut promised = 0;
    for (row, entry) in rows.iter().zip(registry().entries()) {
        let says_supported = row.disposition.starts_with("supported by ");
        if says_supported != entry.supervision_promised() {
            failures.push(format!(
                "{}: rendered {:?} but supervision_promised={}",
                row.key,
                row.disposition,
                entry.supervision_promised()
            ));
        }
        let expected_prefix = match &entry.disposition {
            ah_recovery_capability::TestDisposition::Supported { .. } => "supported by ",
            ah_recovery_capability::TestDisposition::Unproven { .. } => "unproven: ",
            ah_recovery_capability::TestDisposition::Blocked { .. } => "blocked: ",
        };
        if !row.disposition.starts_with(expected_prefix) {
            failures.push(format!("{}: rendered {:?}", row.key, row.disposition));
        }
        // The cell shows the disposition as the row records it.
        if !report.contains(&format!(
            "{}: {}",
            row.key,
            row.disposition.replace('|', "\\|")
        )) {
            failures.push(format!(
                "{}: the report does not show its disposition",
                row.key
            ));
        }
        promised += usize::from(entry.supervision_promised());
        log.record(format!("{} {}", row.key, row.disposition));
    }
    // Nothing else in the document claims support.
    let claims = report.matches("supported by ").count();
    if claims != promised {
        failures.push(format!(
            "the report claims support {claims} times for {promised} promised entries"
        ));
    }
    if !failures.is_empty() {
        for failure in &failures {
            log.record(format!("FAIL: {failure}"));
        }
        panic!("{} failures; {}", failures.len(), log.hint());
    }
    log.record("status=passed");
}
