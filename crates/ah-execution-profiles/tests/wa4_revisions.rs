// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! WA4: published execution profile revisions are immutable and pinnable
//! (`specs/Execution-Profiles.md` § "Configuration and revisions").
//!
//! Publishing stores a normalized revision — a orkspace given by name is
//! stored as its `ws_` identity, the sandbox profile is pinned to the
//! catalog's normalized revision (SBP-M2). Editing the profile's
//! configuration makes a draft: the published revision and the bindings
//! pinned to it are unchanged, and the database refuses to change either.
//! Activating the draft records a new binding revision.
//!
//! # Mocks
//!
//! None. Profiles are configuration layers through the real loader; the
//! workspace is a real row of the workspace catalog; revisions and bindings
//! are rows of the real migrated schema, on SQLite and on PostgreSQL.
//! PostgreSQL is mandatory (`DATABASE_URL`, provided by the `just test-*`
//! recipes' ephemeral cluster): its absence fails the test rather than
//! skipping half of it.
//!
//! One stand-in, justified: the PostgreSQL half runs on the migrated genesis
//! schema without the hosted floor `ah-migrate` converges (forced row-level
//! security and request-role grants), so its tenant transactions need no
//! signed organization context, and [`UnsignedOrgContext`] establishes none.
//! The hosted posture of these tables (forced RLS, SELECT/INSERT-only request
//! grants) is verified against a converged hosted database by
//! `ah-rest-server`'s `hosted_rls_boot` and `wa4_execution_profiles_hosted`.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use ah_config_types::sandbox_profiles::SandboxProfileCatalog;
use ah_execution_profiles::db::{CatalogWorkspaces, StoredRevisions, publish};
use ah_execution_profiles::revision::verify_stored;
use ah_execution_profiles::{
    ExecutionProfileCatalog, LaunchSettings, RevisionSource, WorkspaceDirectory,
    normalize_revision, resolve_contract,
};
use ah_local_db::connection::{PoolConfig, PostgresConfig, SslMode};
use ah_local_db::{
    ActivationConflict, Database, ExecutionProfileRevisions, NewBinding, WorkspaceCatalog,
};
use ah_rest_api_contract::{PinnedSandboxProfile, PreviewWorkspace};
use config_core::{InjectedLayer, Scope, load_all_with_injected, paths::Paths};
use serde_json::json;

/// A fresh 48-bit number, unique per call within this process.
fn uniq() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64;
    (nanos ^ (NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) << 40)) & 0xFFFF_FFFF_FFFF
}

/// A fresh `ws_<ULID>` identity (Crockford base32, 26 characters).
fn workspace_uid() -> String {
    const ALPHABET: &[u8] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";
    let mut value = (u128::from(uniq()) << 64) | u128::from(uniq());
    let mut out = vec![b'0'; 26];
    for slot in out.iter_mut().rev() {
        *slot = ALPHABET[(value & 31) as usize];
        value >>= 5;
    }
    format!("ws_{}", String::from_utf8(out).expect("ascii"))
}

/// See the module documentation: the genesis-only PostgreSQL schema has no
/// tenant floor to sign for.
#[derive(Debug)]
struct UnsignedOrgContext;

#[async_trait::async_trait]
impl ah_local_db::TenantTransactionContext for UnsignedOrgContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

fn no_files() -> Paths {
    Paths {
        system: PathBuf::from("/nonexistent/agent-harbor/system.toml"),
        user: PathBuf::from("/nonexistent/agent-harbor/user.toml"),
        repo: None,
        repo_user: None,
        cli_config: None,
    }
}

/// The team's `triage` profile with this `max-runtime`, as the database team
/// layer's `execution-profiles` fragment.
fn team_layer(max_runtime: &str) -> InjectedLayer {
    InjectedLayer::with_fragment(
        Scope::DbTeam,
        json!({ "execution-profiles": { "triage": {
            "description": "issue triage",
            "workspace": "product",
            "projects": ["frontend"],
            "repositories": ["shared", "frontend"],
            "sandbox-profile": "local",
            "agent": "claude",
            "model": "sonnet",
            "capabilities": ["issues.comment", "issues.read"],
            "credential-refs": ["tracker-bot"],
            "max-runtime": max_runtime,
        } } }),
        "execution-profiles",
    )
}

/// Resolve `triage` and normalize it for publication against the catalog.
async fn normalized(
    database: &Database,
    org: &str,
    max_runtime: &str,
) -> ah_execution_profiles::NormalizedRevision {
    let config = load_all_with_injected(&no_files(), None, &[team_layer(max_runtime)])
        .expect("layers load")
        .sandbox_effective_config();
    let profile = ExecutionProfileCatalog::from_config(&config)
        .resolve("triage")
        .expect("defined");
    let contract = resolve_contract(&LaunchSettings {
        profile: Some(profile),
        ..LaunchSettings::default()
    });
    assert!(contract.is_launchable(), "{:?}", contract.diagnostics);
    let workspace = CatalogWorkspaces::new(database, org, None)
        .find("product")
        .await
        .expect("the workspace resolves by name");
    let sandbox = SandboxProfileCatalog::from_config(&config)
        .normalize("local")
        .expect("built-in");
    normalize_revision(
        &contract,
        Some(&PreviewWorkspace {
            id: workspace.id,
            name: workspace.name,
        }),
        Some(&PinnedSandboxProfile {
            name: "local".into(),
            revision: sandbox.revision.to_string(),
            kind: sandbox.kind().as_str().into(),
        }),
    )
    .expect("normalizes")
}

async fn exercise(database: &Database, backend: &str) {
    let org = format!("00000000-0000-4000-8000-{:012x}", uniq());
    let uid = workspace_uid();
    if backend == "postgres" {
        // The hosted catalog references its organization.
        sqlx::query(&format!(
            "INSERT INTO orgs (id, name, slug) VALUES ('{org}', 'wa4', 'wa4-{org}')"
        ))
        .execute(database.pool())
        .await
        .expect("organization row");
    }
    let mut tx = database.begin_tenant_tx(&org).await.expect("tx");
    WorkspaceCatalog::create(tx.as_mut(), &org, None, &uid, "product")
        .await
        .expect("catalog row");
    tx.commit().await.expect("commit");

    // Publishing stores the normalized revision: the workspace by identity,
    // the sandbox profile pinned to its catalog revision, sorted grants.
    let first = normalized(database, &org, "30m").await;
    let fields = &first.document.fields;
    assert_eq!(
        fields.workspace.as_deref(),
        Some(uid.as_str()),
        "{backend}: name stored as ID"
    );
    let pin = first.document.pins.sandbox_profile.as_ref().expect("pinned");
    assert!(pin.revision.starts_with("sha256:") && pin.name == "local");
    assert_eq!(
        fields.repositories,
        Some(vec!["frontend".into(), "shared".into()])
    );
    assert_eq!(
        fields.description, None,
        "description is not part of a revision"
    );
    assert!(
        !first.canonical_json.contains("\"product\""),
        "{}",
        first.canonical_json
    );

    let (stored, created) =
        publish(database, &org, None, "triage", &first, "alice").await.expect("publish");
    assert!(created);
    assert_eq!(stored.revision, first.revision);
    let (again, created_again) =
        publish(database, &org, None, "triage", &first, "bob").await.expect("republish");
    assert!(
        !created_again,
        "{backend}: an identical publication is the same revision"
    );
    assert_eq!(again, stored, "and the stored row is returned unchanged");

    // A binding pins it.
    let binding_id = format!("binding-{:x}", uniq());
    let mut tx = database.begin_tenant_tx(&org).await.expect("tx");
    let binding = ExecutionProfileRevisions::create_binding(
        tx.as_mut(),
        &org,
        &NewBinding {
            binding_id: &binding_id,
            team_key: "",
            consumer_kind: "trigger",
            consumer_id: "new-issue",
            profile_name: "triage",
            profile_revision: &first.revision,
            created_by: "alice",
        },
    )
    .await
    .expect("binding");
    tx.commit().await.expect("commit");
    assert_eq!(binding.binding_revision, 1);

    // Editing the profile creates a draft with another revision...
    let draft = normalized(database, &org, "45m").await;
    assert_ne!(
        draft.revision, first.revision,
        "{backend}: an edit is a new revision"
    );
    // ...and the published revision and the binding are unchanged.
    let revisions = StoredRevisions::new(database, &org, None);
    let row = revisions.get(&first.revision).await.expect("read").expect("still published");
    assert_eq!(
        row, stored,
        "{backend}: the published revision is unchanged"
    );
    let (name, document) =
        revisions.revision(&first.revision).await.expect("verified").expect("present");
    assert_eq!(name, "triage");
    assert_eq!(document.fields.max_runtime.as_deref(), Some("30m"));
    assert!(
        revisions.revision(&draft.revision).await.expect("read").is_none(),
        "unpublished"
    );
    let mut tx = database.begin_tenant_tx(&org).await.expect("tx");
    let pinned = ExecutionProfileRevisions::binding(tx.as_mut(), &org, &binding_id)
        .await
        .expect("read")
        .expect("binding");
    tx.commit().await.expect("commit");
    assert_eq!(
        (pinned.binding_revision, pinned.profile_revision.as_str()),
        (1, first.revision.as_str())
    );

    // The database refuses to change a published revision or a binding
    // revision, whoever writes.
    for statement in [
        format!("UPDATE execution_profile_revisions SET document = '{{}}' WHERE org_id = '{org}'"),
        format!("DELETE FROM execution_profile_revisions WHERE org_id = '{org}'"),
        format!(
            "UPDATE execution_profile_binding_revisions SET profile_revision = 'x' \
             WHERE org_id = '{org}'"
        ),
        format!("DELETE FROM execution_profile_binding_revisions WHERE org_id = '{org}'"),
    ] {
        let mut tx = database.begin_tenant_tx(&org).await.expect("tx");
        let outcome = sqlx::query(&statement).execute(tx.as_mut()).await;
        assert!(outcome.is_err(), "{backend}: `{statement}` must be refused");
        drop(tx);
    }
    let row = revisions.get(&first.revision).await.expect("read").expect("present");
    verify_stored(&row.revision, &row.document).expect("still its content address");

    // Negative control: activating the draft records a new binding revision.
    let (draft_row, _) = publish(database, &org, None, "triage", &draft, "alice")
        .await
        .expect("publish draft");
    let mut tx = database.begin_tenant_tx(&org).await.expect("tx");
    let moved = ExecutionProfileRevisions::activate(
        tx.as_mut(),
        &org,
        &binding_id,
        1,
        &draft_row.revision,
        "alice",
    )
    .await
    .expect("activate")
    .expect("not stale");
    assert_eq!(
        (moved.binding_revision, moved.profile_revision.as_str()),
        (2, draft.revision.as_str())
    );
    // A writer that read binding revision 1 cannot move it again.
    let stale = ExecutionProfileRevisions::activate(
        tx.as_mut(),
        &org,
        &binding_id,
        1,
        &first.revision,
        "bob",
    )
    .await
    .expect("activate");
    assert_eq!(stale, Err(ActivationConflict::Stale { current: 2 }));
    // An unpublished revision cannot be pinned.
    let unknown = ExecutionProfileRevisions::activate(
        tx.as_mut(),
        &org,
        &binding_id,
        2,
        "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        "bob",
    )
    .await
    .expect("activate");
    assert_eq!(unknown, Err(ActivationConflict::UnknownRevision));
    let history = ExecutionProfileRevisions::binding_history(tx.as_mut(), &org, &binding_id)
        .await
        .expect("history");
    tx.commit().await.expect("commit");
    let pins: Vec<(i64, &str)> = history
        .iter()
        .map(|r| (r.binding_revision, r.profile_revision.as_str()))
        .collect();
    assert_eq!(
        pins,
        vec![(1, first.revision.as_str()), (2, draft.revision.as_str())],
        "{backend}: the history keeps the earlier pin"
    );
    assert_eq!(
        revisions.get(&first.revision).await.expect("read").expect("present"),
        stored,
        "{backend}: the first revision outlives the activation"
    );
}

/// Publishing stores a normalized revision, with a workspace given by name
/// stored as its ID. Editing the profile creates a draft; the published
/// revision and the bindings pinned to it are unchanged. Negative control:
/// activating the draft records a new binding revision.
#[tokio::test]
async fn test_published_profile_revision_is_immutable() {
    let sqlite = Database::open_in_memory().await.expect("sqlite");
    exercise(&sqlite, "sqlite").await;
    sqlite.close().await;

    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    assert!(
        url.starts_with("postgres"),
        "DATABASE_URL must be PostgreSQL, got {url}"
    );
    let config = PostgresConfig {
        pool: PoolConfig {
            min_connections: 1,
            max_connections: 4,
            connect_timeout: 10,
            ..Default::default()
        },
        ssl_mode: SslMode::Prefer,
        require_ssl: false,
        ..Default::default()
    };
    let pg = Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
        .with_tenant_transaction_context(std::sync::Arc::new(UnsignedOrgContext));
    exercise(&pg, "postgres").await;
    pg.close().await;
}
