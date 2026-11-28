// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session references on a PostgreSQL store (`specs/Session-Handles.md`
//! SH-AREQ7, `specs/REST-Service/API.md` § Resolve a Session Reference): a
//! server whose store claims no handles still resolves exact ids and id
//! prefixes, so `GET /api/v1/sessions/resolve` answers there too.
//!
//! The resolver ([`ah_rest_server::session_handles::resolve_reference`]) runs
//! against the real migrated PostgreSQL schema, where `sessions.org_id` is a
//! `uuid`: what this proves is that every statement it issues is typed for
//! PostgreSQL. PostgreSQL is mandatory (`DATABASE_URL`, provided by the
//! ephemeral cluster of `scripts/with-ephemeral-postgres.sh`): its absence
//! fails the test rather than skipping it.
//!
//! # Mocks
//!
//! One: the tenant transaction context establishes nothing. The ephemeral
//! cluster's `DATABASE_URL` is its superuser, which row-level security does
//! not bind, and tenant isolation under the request role is proven by the
//! `*_request_role_pg` suites; a signed context here would add the platform
//! provisioning to a test about SQL typing. Each test uses a fresh
//! organization and fresh session ids, so tests sharing the cluster's
//! database never see each other's rows.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use ah_local_db::{
    Database, PoolConfig, PostgresConfig, SessionRecord, SessionStore, SslMode, TenantContext,
    TenantId, TenantTransactionContext,
};
use ah_rest_server::session_handles::{SessionResolution, resolve_reference};

/// A tenant transaction context that establishes nothing (see the module
/// documentation).
#[derive(Debug)]
struct SuperuserContext;

#[async_trait::async_trait]
impl TenantTransactionContext for SuperuserContext {
    async fn establish(
        &self,
        _tx: &mut sqlx::Transaction<'_, sqlx::Any>,
        _org_id: &str,
    ) -> Result<(), sqlx::Error> {
        Ok(())
    }
}

/// What the test resolved, for a failure to be read against.
struct TestLog {
    path: PathBuf,
    file: std::fs::File,
}

impl TestLog {
    fn new(name: &str) -> Self {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("session-handles-pg");
        std::fs::create_dir_all(&dir).expect("create the test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = std::fs::File::create(&path).expect("create the test log");
        Self { path, file }
    }

    fn line(&mut self, text: &str) {
        let _ = writeln!(self.file, "{text}");
    }

    fn hint(&self) -> String {
        format!("test log: {}", self.path.display())
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

async fn open_postgres() -> Database {
    let url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the test recipes provide; \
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
    Database::open_postgres(&url, &config)
        .await
        .expect("postgres opens and migrates")
        .with_tenant_transaction_context(Arc::new(SuperuserContext))
}

/// SH-AREQ7 on PostgreSQL: an exact id (a UUID, and one that is not), a
/// unique id prefix (an abbreviated UUID in either case), an ambiguous one
/// and an unknown reference each resolve as on SQLite. A handle names
/// nothing there: the store claims none.
#[tokio::test(flavor = "multi_thread")]
async fn sh_areq7_resolve_on_postgres_reads_exact_ids_and_prefixes() {
    let mut log = TestLog::new("sh-areq7-resolve-postgres");
    let db = open_postgres().await;
    let org_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO orgs (id, name, slug, status, plan) \
         VALUES (CAST($1 AS uuid), $2, $3, 'active', 'team')",
    )
    .bind(&org_id)
    .bind("Session references")
    .bind(format!("session-refs-{}", &org_id[..8]))
    .execute(db.pool())
    .await
    .expect("seed the organization");
    let tenant = TenantContext::new(TenantId::new(org_id.clone()).expect("a tenant id"));

    let uuid_id = uuid::Uuid::new_v4().to_string();
    let base = format!("pg{}", &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let first = format!("{base}-first");
    let second = format!("{base}-second");
    let child = format!("{first}.reviewer");
    for id in [&uuid_id, &first, &second, &child] {
        let mut record = SessionRecord::new(id, "running", "2026-11-06T08:00:00Z");
        record.runtime_config = Some(r#"{"session_name":"pg-named"}"#.to_string());
        SessionStore::for_database(&db, &tenant)
            .insert(&record)
            .await
            .unwrap_or_else(|error| panic!("write {id}: {error}; {}", log.hint()));
    }

    let found = |id: &str| SessionResolution::Found {
        session_id: id.to_string(),
        superseded: false,
    };
    let uuid_head = uuid_id[..8].to_ascii_uppercase();
    let first_prefix = format!("{base}-f");
    let child_prefix = format!("{base}-f.rev");
    for (reference, expected) in [
        (uuid_id.as_str(), found(&uuid_id)),
        (first.as_str(), found(&first)),
        (child.as_str(), found(&child)),
        (uuid_head.as_str(), found(&uuid_id)),
        (first_prefix.as_str(), found(&first)),
        (child_prefix.as_str(), found(&child)),
        ("@pg-named", SessionResolution::NotFound),
        ("zzzz-no-such-session", SessionResolution::NotFound),
    ] {
        let resolution = resolve_reference(&db, &tenant, reference)
            .await
            .unwrap_or_else(|error| panic!("resolve {reference}: {error}; {}", log.hint()));
        log.line(&format!("{reference} -> {resolution:?}"));
        assert_eq!(resolution, expected, "{reference}; {}", log.hint());
    }

    let resolution = resolve_reference(&db, &tenant, &base)
        .await
        .unwrap_or_else(|error| panic!("resolve {base}: {error}; {}", log.hint()));
    log.line(&format!("{base} -> {resolution:?}"));
    let SessionResolution::Ambiguous(candidates) = resolution else {
        panic!("an ambiguous prefix: {}", log.hint());
    };
    let mut ids: Vec<(String, bool)> = candidates
        .into_iter()
        .map(|candidate| (candidate.id, candidate.handle.is_some()))
        .collect();
    ids.sort();
    assert_eq!(
        ids,
        [(first.clone(), false), (second.clone(), false)],
        "both top-level sessions, with no handle read: {}",
        log.hint()
    );

    // Another organization's session is not one of this tenant's.
    let other = TenantContext::new(TenantId::new(uuid::Uuid::new_v4().to_string()).unwrap());
    let resolution = resolve_reference(&db, &other, &first)
        .await
        .unwrap_or_else(|error| panic!("resolve in another org: {error}; {}", log.hint()));
    assert_eq!(resolution, SessionResolution::NotFound, "{}", log.hint());
}
