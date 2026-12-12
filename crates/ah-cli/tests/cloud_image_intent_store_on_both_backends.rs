// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's durable cloud image intent store
//! (`ah_cli::gc::SqliteCloudImageIntentStore`, the intent AH persists before
//! each cloud image mutation: `specs/Session-Starting-Points.md` § Image
//! Artifact Cleanup) on both database backends a hub runs on.
//!
//! A hub on PostgreSQL in single-owner mode (`specs/One-Click-Cloud-Launchers.md`
//! § Database Profile Selection → Single-owner PostgreSQL mode) runs the
//! startup image-GC pass against the same store. Its statements once passed
//! raw `?` placeholders and bound `org_id` as text, so PostgreSQL refused the
//! very first read with `syntax error at or near "ORDER"` and the column's
//! `uuid` type would have refused the rest
//! (`issues/2026-12-07-the-cloud-image-intent-store-sends-sqlite-sql-to-a-postgresql-hub.org`).
//!
//! * `cloud_image_intents_round_trip_on_single_owner_postgres`: put, get,
//!   overwrite and list against a real PostgreSQL database owned by an
//!   ordinary role, opened the way the hub opens it.
//! * `cloud_image_intents_round_trip_on_sqlite`: the same steps on SQLite, so
//!   the two backends are held to one behaviour.
//!
//! Nothing is mocked. The PostgreSQL cluster is the throwaway one
//! `scripts/with-ephemeral-postgres.sh` starts and names in `DATABASE_URL`;
//! the PostgreSQL test refuses to pass when it is unset instead of skipping.

use std::collections::BTreeMap;
use std::time::Duration;

use ah_cli::gc::SqliteCloudImageIntentStore;
use ah_domain_types::starting_point::StartingPointRetentionClass;
use ah_local_db::{Database, PoolConfig, TenantContext};
use ah_starting_point::{
    CloudImageCreateRequest, CloudImageIntent, CloudImageIntentStatus, CloudImageIntentStore,
    CloudImageSource,
};
use chrono::{DateTime, TimeZone, Utc};

/// The cluster superuser's URL from `scripts/with-ephemeral-postgres.sh`.
fn admin_url() -> String {
    std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name a real PostgreSQL (scripts/with-ephemeral-postgres.sh); refusing \
         a vacuous pass",
    )
}

async fn connect(url: &str) -> sqlx::AnyPool {
    sqlx::any::install_default_drivers();
    sqlx::any::AnyPoolOptions::new()
        .max_connections(2)
        .acquire_timeout(Duration::from_secs(20))
        .connect(url)
        .await
        .unwrap_or_else(|e| panic!("connect to {url}: {e}"))
}

/// A database owned by a fresh ordinary (non-superuser) role of the same
/// name, as a single-owner hub's database is.
struct OwnedDatabase {
    name: String,
    url: String,
}

impl OwnedDatabase {
    async fn create() -> Self {
        let admin_url = admin_url();
        let name = format!("intents_{}", uuid::Uuid::new_v4().simple());
        let admin = connect(&admin_url).await;
        sqlx::query(&format!("CREATE ROLE {name} LOGIN NOSUPERUSER NOBYPASSRLS"))
            .execute(&admin)
            .await
            .expect("create the owner role");
        sqlx::query(&format!("CREATE DATABASE {name} OWNER {name}"))
            .execute(&admin)
            .await
            .expect("create the database");
        admin.close().await;
        // `postgres://postgres@127.0.0.1:<port>/<db>` -> as the owner role.
        let authority = admin_url
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('@'))
            .and_then(|(_, rest)| rest.split_once('/'))
            .map(|(authority, _)| authority.to_string())
            .expect("DATABASE_URL has the shape postgres://user@host:port/db");
        Self {
            url: format!("postgres://{name}@{authority}/{name}"),
            name,
        }
    }

    async fn drop_it(self) {
        let admin = connect(&admin_url()).await;
        let _ = sqlx::query(&format!(
            "DROP DATABASE IF EXISTS {} WITH (FORCE)",
            self.name
        ))
        .execute(&admin)
        .await;
        let _ = sqlx::query(&format!("DROP ROLE IF EXISTS {}", self.name)).execute(&admin).await;
    }
}

fn at(second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, second)
        .single()
        .expect("valid instant")
}

fn intent(id: &str, status: CloudImageIntentStatus, updated_at: DateTime<Utc>) -> CloudImageIntent {
    let mut intent = CloudImageIntent::new(
        CloudImageCreateRequest {
            logical_artifact_id: id.to_string(),
            provider: "aws-ec2".to_string(),
            source: CloudImageSource::Vm {
                vm_id: format!("vm-{id}"),
            },
            target_name: format!("image-{id}"),
            primary_region: "region-a".to_string(),
            replica_regions: Vec::new(),
            architecture: "x86_64".to_string(),
            idempotency_token: format!("token-{id}"),
            tags: BTreeMap::from([("ah-owner".to_string(), "test".to_string())]),
            retention_class: StartingPointRetentionClass::Cache,
        },
        updated_at,
    );
    intent.status = status;
    intent
}

/// Every store method, with the outcomes both backends must agree on.
async fn exercise(store: &SqliteCloudImageIntentStore) {
    use CloudImageIntentStatus::*;
    assert!(
        store
            .list_unfinished_intents()
            .await
            .expect("list on an empty table")
            .is_empty(),
        "a fresh database holds no intent"
    );
    assert!(store.get_intent("missing").await.expect("get a missing intent").is_none());

    // "b" and "a" share an update time, so the artifact id breaks the tie;
    // "c" is older; "ready" and "gone" are finished and never listed.
    for intent in [
        intent("b", RemoteCreateInFlight, at(2)),
        intent("a", CreateIntentRecorded, at(2)),
        intent("c", AwaitingRemoteOperation, at(1)),
        intent("ready", Ready, at(0)),
        intent("gone", Deleted, at(0)),
    ] {
        store.put_intent(intent).await.expect("put an intent");
    }
    let got = store.get_intent("a").await.expect("get an intent").expect("intent a");
    assert_eq!(got.status, CreateIntentRecorded);
    assert_eq!(got.updated_at, at(2));

    let listed: Vec<String> = store
        .list_unfinished_intents()
        .await
        .expect("list unfinished intents")
        .into_iter()
        .map(|intent| intent.logical_artifact_id)
        .collect();
    assert_eq!(
        listed,
        vec!["c", "a", "b"],
        "oldest update first, then artifact id"
    );

    // A put for an existing artifact replaces its intent: "c" moves on to
    // the newest update and finishes "a".
    store.put_intent(intent("c", Deleting, at(3))).await.expect("overwrite c");
    store.put_intent(intent("a", Failed, at(3))).await.expect("finish a");
    let c = store.get_intent("c").await.expect("get c").expect("intent c");
    assert_eq!((c.status, c.updated_at), (Deleting, at(3)));
    let listed: Vec<String> = store
        .list_unfinished_intents()
        .await
        .expect("list after the overwrite")
        .into_iter()
        .map(|intent| intent.logical_artifact_id)
        .collect();
    assert_eq!(listed, vec!["b", "c"]);
}

#[tokio::test]
async fn cloud_image_intents_round_trip_on_single_owner_postgres() {
    let database = OwnedDatabase::create().await;
    let db = Database::open_single_owner_postgres(&database.url, &PoolConfig::default())
        .await
        .expect("open the database in single-owner mode, as the hub does");
    let tenant = TenantContext::default();
    let store = SqliteCloudImageIntentStore::new(&db, &tenant);
    exercise(&store).await;
    db.pool().close().await;
    database.drop_it().await;
}

#[tokio::test]
async fn cloud_image_intents_round_trip_on_sqlite() {
    let db = Database::open_in_memory().await.expect("open an in-memory database");
    let tenant = TenantContext::default();
    let store = SqliteCloudImageIntentStore::new(&db, &tenant);
    exercise(&store).await;
}
