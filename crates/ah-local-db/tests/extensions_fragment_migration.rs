// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261017000200_extensions_fragment` on **populated** databases,
//! SQLite and PostgreSQL (Enabled-Practices EP1).
//!
//! The `extras` configuration fragment becomes the `extensions` fragment: each
//! stored row is renamed in place, its `extras` subtree moves to `extensions`
//! (merged into an `extensions` subtree the document already holds, that side
//! winning) and its `extras.<rest>` pins become `extensions.<rest>`, keeping
//! version and audit columns. A row whose key already has an `extensions`
//! fragment is left untouched; other fragments are untouched.
//!
//! The revert (`.down.sql`) is run on the upgraded database and restores the
//! legacy spelling of every row it moved.
//!
//! Vacuity guards: the seeded rows are counted and every `extras` row is shown
//! to exist before the upgrade; after it, no row the migration should move is
//! still named `extras`.
//!
//! On PostgreSQL a legacy row left behind is reported with `RAISE WARNING`;
//! a second test asserts the warning is raised for that case and only then,
//! reading it where sqlx relays server notices (a `tracing` event).
//!
//! No mocks: real SQLite files and the ephemeral PostgreSQL the `just test-*`
//! recipes provide (`DATABASE_URL`). The warning capture is a `tracing` layer
//! observing sqlx's real notice handling, not a stand-in for it.

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, run_postgres_migrations, run_sqlite_migrations,
};
use serde_json::{Value, json};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{AnyConnection, ConnectOptions, Connection, Row};
use std::borrow::Cow;
use std::str::FromStr;
use test_log::TestLog;

const VERSION: i64 = 20261017000200;

const SQLITE_DOWN: &str = include_str!("../migrations/20261017000200_extensions_fragment.down.sql");
const POSTGRES_DOWN: &str =
    include_str!("../migrations/postgres/20261017000200_extensions_fragment.down.sql");

/// The embedded migration set of `migrator` up to, and excluding, `version`.
fn migrations_before(migrator: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(migrator.iter().filter(|m| m.version < version).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// One seeded `config_fragments` row.
struct Seed {
    scope: &'static str,
    key: &'static str,
    name: &'static str,
    document: Value,
    enforced: Value,
}

fn seeds() -> Vec<Seed> {
    vec![
        // An org-scope `extras` fragment: enablement, options, the admin
        // disabled marker and pins, beside another subsystem's key.
        Seed {
            scope: "org",
            key: "",
            name: "extras",
            document: json!({
                "extras": {
                    "figma": { "enabled": true, "options": { "window": "90d" } },
                    "legacy": { "disabled": true, "disabled-reason": "removed" }
                },
                "other": 1
            }),
            enforced: json!([
                "extras.figma.enabled",
                "extras.legacy.disabled",
                "unrelated.key"
            ]),
        },
        // A repo-scope document already holding both spellings: merged per
        // Extension, the `extensions` side's entry winning whole (`y` keeps no
        // field of its legacy entry, on both engines).
        Seed {
            scope: "repo",
            key: "7",
            name: "extras",
            document: json!({
                "extras": {
                    "x": { "enabled": false },
                    "y": { "enabled": false, "options": { "w": "1" } },
                    "repo-stats": { "enabled": true }
                },
                "extensions": { "y": { "enabled": true } }
            }),
            enforced: json!([]),
        },
        // A workspace key that already has an `extensions` fragment: the legacy
        // row is left exactly as it is, and so is the current one.
        Seed {
            scope: "workspace",
            key: "ws_A",
            name: "extras",
            document: json!({ "extras": { "stale": { "enabled": true } } }),
            enforced: json!(["extras.stale.enabled"]),
        },
        Seed {
            scope: "workspace",
            key: "ws_A",
            name: "extensions",
            document: json!({ "extensions": { "fresh": { "enabled": true } } }),
            enforced: json!([]),
        },
        // Another subsystem's fragment, with a key that merely looks similar.
        Seed {
            scope: "org",
            key: "",
            name: "org",
            document: json!({ "org": { "extras": { "x": 1 } } }),
            enforced: json!(["org.extras.x"]),
        },
    ]
}

fn insert_statement(seed: &Seed) -> String {
    format!(
        "INSERT INTO config_fragments (org_id, scope, scope_key, fragment_name, document, \
         enforced, version, updated_by, updated_at) VALUES ('org-a', '{}', '{}', '{}', '{}', \
         '{}', 3, 'admin@example.test', '2026-10-01T00:00:00Z')",
        seed.scope, seed.key, seed.name, seed.document, seed.enforced
    )
}

/// One row: (scope, key, name, document, enforced, version, updated_by, updated_at).
type FragmentRow = (String, String, String, Value, Value, String, String, String);

/// Every row, in key order, with JSON columns parsed so the two engines compare
/// equal however they spell the documents.
async fn rows(connection: &mut AnyConnection) -> Vec<FragmentRow> {
    let sql = "SELECT scope, scope_key, fragment_name, CAST(document AS TEXT) AS document, \
               CAST(enforced AS TEXT) AS enforced, CAST(version AS TEXT) AS version, \
               updated_by, updated_at FROM config_fragments \
               ORDER BY scope, scope_key, fragment_name";
    let mut out = Vec::new();
    for row in sqlx::query(sql).fetch_all(&mut *connection).await.expect(sql) {
        let text = |column: &str| row.try_get::<String, _>(column).expect(column);
        out.push((
            text("scope"),
            text("scope_key"),
            text("fragment_name"),
            serde_json::from_str(&text("document")).expect("document JSON"),
            serde_json::from_str(&text("enforced")).expect("enforced JSON"),
            text("version"),
            text("updated_by"),
            text("updated_at"),
        ));
    }
    out
}

fn row<'a>(rows: &'a [FragmentRow], scope: &str, key: &str, name: &str) -> &'a FragmentRow {
    rows.iter()
        .find(|r| r.0 == scope && r.1 == key && r.2 == name)
        .unwrap_or_else(|| panic!("no {scope}/{key}/{name} row in {rows:?}"))
}

/// What both engines must hold after the upgrade.
fn check_upgraded(log: &mut TestLog, backend: &str, before: &[FragmentRow], after: &[FragmentRow]) {
    log.record(format!("{backend} after: {after:#?}"));
    assert_eq!(
        after.len(),
        before.len(),
        "{backend}: no row is added or dropped"
    );

    let org = row(after, "org", "", "extensions");
    assert_eq!(
        org.3,
        json!({
            "extensions": {
                "figma": { "enabled": true, "options": { "window": "90d" } },
                "legacy": { "disabled": true, "disabled-reason": "removed" }
            },
            "other": 1
        }),
        "{backend}: the subtree moves and other keys stay"
    );
    assert_eq!(
        org.4,
        json!([
            "extensions.figma.enabled",
            "extensions.legacy.disabled",
            "unrelated.key"
        ]),
        "{backend}: pins are respelled in order"
    );
    assert_eq!(
        (&org.5[..], &org.6[..], &org.7[..]),
        ("3", "admin@example.test", "2026-10-01T00:00:00Z"),
        "{backend}: version and audit columns are kept"
    );

    let repo = row(after, "repo", "7", "extensions");
    assert_eq!(
        repo.3,
        json!({ "extensions": {
            "x": { "enabled": false },
            "y": { "enabled": true },
            "repo-stats": { "enabled": true }
        } }),
        "{backend}: both spellings merge per Extension, the current entry winning whole"
    );

    // The conflicting legacy row and its neighbour are untouched.
    assert_eq!(
        row(after, "workspace", "ws_A", "extras"),
        row(before, "workspace", "ws_A", "extras"),
        "{backend}: a key with an extensions fragment keeps its legacy row as it was"
    );
    assert_eq!(
        row(after, "workspace", "ws_A", "extensions"),
        row(before, "workspace", "ws_A", "extensions"),
        "{backend}: the existing extensions fragment is not overwritten"
    );
    assert_eq!(
        row(after, "org", "", "org"),
        row(before, "org", "", "org"),
        "{backend}: another subsystem's fragment is untouched"
    );
    let legacy_left: Vec<_> = after.iter().filter(|r| r.2 == "extras").collect();
    assert_eq!(
        legacy_left.len(),
        1,
        "{backend}: only the conflicting row keeps the legacy name"
    );
}

/// The revert restores the legacy spelling of every row the upgrade moved.
fn check_reverted(backend: &str, before: &[FragmentRow], reverted: &[FragmentRow]) {
    let org = row(reverted, "org", "", "extras");
    assert_eq!(
        org.3,
        row(before, "org", "", "extras").3,
        "{backend}: revert restores the document"
    );
    assert_eq!(
        org.4,
        row(before, "org", "", "extras").4,
        "{backend}: revert restores the pins"
    );
    let repo = row(reverted, "repo", "7", "extras");
    assert_eq!(
        repo.3,
        json!({ "extras": {
            "x": { "enabled": false },
            "y": { "enabled": true },
            "repo-stats": { "enabled": true }
        } }),
        "{backend}: a merged document reverts as merged"
    );
    assert_eq!(
        row(reverted, "workspace", "ws_A", "extensions"),
        row(before, "workspace", "ws_A", "extensions"),
        "{backend}: a key that still has its legacy row keeps its extensions fragment"
    );
}

async fn seed_and_read(connection: &mut AnyConnection) -> Vec<FragmentRow> {
    for seed in seeds() {
        let statement = insert_statement(&seed);
        sqlx::query(&statement).execute(&mut *connection).await.expect(&statement);
    }
    let before = rows(connection).await;
    assert_eq!(
        before.len(),
        seeds().len(),
        "vacuity: every seeded row is read"
    );
    assert_eq!(
        before.iter().filter(|r| r.2 == "extras").count(),
        3,
        "vacuity: the legacy rows exist before the upgrade"
    );
    before
}

#[tokio::test]
async fn test_extensions_fragment_migration_renames_stored_fragments() {
    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("extensions-fragment-migration");

    // SQLite.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("daemon.sqlite");
    let options = SqliteConnectOptions::new().filename(&path).create_if_missing(true);
    let mut connection = options.connect().await.expect("open sqlite");
    run_sqlite_migrations(
        &mut connection,
        &migrations_before(&SQLITE_MIGRATOR, VERSION),
    )
    .await
    .expect("apply the migrations before the rename");
    connection.close().await.expect("close");
    let url = format!("sqlite://{}?mode=rw", path.display());
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    let before = seed_and_read(&mut any).await;
    log.record(format!("sqlite before: {before:#?}"));
    any.close().await.expect("close");

    let mut connection = options.connect().await.expect("reopen sqlite");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("upgrade sqlite");
    connection.close().await.expect("close");
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    let after = rows(&mut any).await;
    check_upgraded(&mut log, "sqlite", &before, &after);
    let mut tx = any.begin().await.expect("begin");
    sqlx::raw_sql(SQLITE_DOWN).execute(&mut *tx).await.expect("revert sqlite");
    let reverted = rows(&mut tx).await;
    tx.rollback().await.expect("rollback");
    check_reverted("sqlite", &before, &reverted);
    any.close().await.expect("close");

    // PostgreSQL, in a database of its own.
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("extensions_fragment_{}", uuid::Uuid::new_v4().simple());
    let mut admin_connection = admin.connect().await.expect("connect admin");
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut admin_connection)
        .await
        .expect("create database");
    {
        let options = admin.clone().database(&database);
        let mut connection = options.connect().await.expect("connect");
        run_postgres_migrations(
            &mut connection,
            &migrations_before(&POSTGRES_MIGRATOR, VERSION),
        )
        .await
        .expect("apply the migrations before the rename");
        let pg_url = options.to_url_lossy();
        let mut any = AnyConnection::connect(pg_url.as_str()).await.expect("connect as any");
        let pg_before = seed_and_read(&mut any).await;
        assert_eq!(pg_before, before, "the engines hold the same seeded rows");
        run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
            .await
            .expect("upgrade postgres");
        let pg_after = rows(&mut any).await;
        check_upgraded(&mut log, "postgres", &pg_before, &pg_after);
        assert_eq!(pg_after, after, "the engines migrate identically");
        let mut tx = any.begin().await.expect("begin");
        sqlx::raw_sql(POSTGRES_DOWN).execute(&mut *tx).await.expect("revert postgres");
        let pg_reverted = rows(&mut tx).await;
        tx.rollback().await.expect("rollback");
        check_reverted("postgres", &pg_before, &pg_reverted);
        any.close().await.expect("close");
        connection.close().await.expect("close");
    }
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
}

/// The PostgreSQL server notices sqlx relays while a capture is installed.
///
/// sqlx turns every `NoticeResponse` into a `tracing` event with target
/// `sqlx::postgres::notice`, at the level of its severity (`WARNING` → `WARN`)
/// and with the notice text as its `message` field
/// (`sqlx-postgres` `PgStream::recv`). That is the only place a `RAISE WARNING`
/// from a migration surfaces, so the test listens there rather than adding a
/// side channel to the migration under test.
#[derive(Clone, Default)]
struct PgWarnings(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

impl PgWarnings {
    /// Take everything captured so far, leaving the buffer empty.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().expect("warning buffer"))
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for PgWarnings {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _context: tracing_subscriber::layer::Context<'_, S>,
    ) {
        let metadata = event.metadata();
        if metadata.target() != "sqlx::postgres::notice"
            || *metadata.level() != tracing::Level::WARN
        {
            return;
        }
        struct Message(Option<String>);
        impl tracing::field::Visit for Message {
            fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                if field.name() == "message" {
                    self.0 = Some(value.to_owned());
                }
            }
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" && self.0.is_none() {
                    self.0 = Some(format!("{value:?}"));
                }
            }
        }
        let mut message = Message(None);
        event.record(&mut message);
        if let Some(text) = message.0 {
            self.0.lock().expect("warning buffer").push(text);
        }
    }
}

/// The prefix of the migration's own warning (`RAISE WARNING 'extensions
/// fragment: …'`), so a notice from any other migration is not mistaken for it.
const LEFT_BEHIND_WARNING: &str = "extensions fragment: ";

/// Upgrade a fresh PostgreSQL database holding `seeds` across the rename and
/// return the warnings this migration raised doing it, plus the rows after.
async fn pg_upgrade_warnings(
    admin: &PgConnectOptions,
    admin_connection: &mut sqlx::PgConnection,
    warnings: &PgWarnings,
    seeds: &[Seed],
) -> (Vec<String>, Vec<FragmentRow>) {
    let database = format!("extensions_fragment_warn_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {database}"))
        .execute(&mut *admin_connection)
        .await
        .expect("create database");
    let options = admin.clone().database(&database);
    let mut connection = options.connect().await.expect("connect");
    run_postgres_migrations(
        &mut connection,
        &migrations_before(&POSTGRES_MIGRATOR, VERSION),
    )
    .await
    .expect("apply the migrations before the rename");
    for seed in seeds {
        let statement = insert_statement(seed);
        sqlx::query(&statement).execute(&mut connection).await.expect(&statement);
    }
    // Only what the rename (and anything after it) raises is under test.
    warnings.take();
    run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
        .await
        .expect("upgrade postgres");
    let raised: Vec<String> = warnings
        .take()
        .into_iter()
        .filter(|w| w.starts_with(LEFT_BEHIND_WARNING))
        .collect();
    let pg_url = options.to_url_lossy();
    let mut any = AnyConnection::connect(pg_url.as_str()).await.expect("connect as any");
    let after = rows(&mut any).await;
    any.close().await.expect("close");
    connection.close().await.expect("close");
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut *admin_connection)
        .await
        .expect("drop database");
    (raised, after)
}

/// Regression (Enabled-Practices EP1 review): the PostgreSQL migration leaves a
/// legacy `extras` row in place when its key already has an `extensions`
/// fragment, and that row is never read again — so the operator must be told.
/// The `RAISE WARNING` naming how many were left is emitted when there are such
/// rows, and not when every legacy row could be moved.
///
/// Vacuity guards: the warning case runs first in the same capture, so the "no
/// warning" case cannot pass merely because nothing was captured; and each case
/// checks the rows it expects to be left behind (one, then none).
#[tokio::test]
async fn test_extensions_fragment_migration_warns_of_legacy_rows_left_behind() {
    use tracing_subscriber::layer::SubscriberExt as _;

    sqlx::any::install_default_drivers();
    let mut log = TestLog::new("extensions-fragment-migration-warning");
    let warnings = PgWarnings::default();
    // Thread-scoped: `#[tokio::test]` runs on a current-thread runtime, so
    // every connection future of this test is polled on this thread.
    let _capture =
        tracing::subscriber::set_default(tracing_subscriber::registry().with(warnings.clone()));

    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let mut admin_connection = admin.connect().await.expect("connect admin");

    // The conflicting `workspace/ws_A` legacy row is the one left behind.
    let all = seeds();
    let (raised, after) = pg_upgrade_warnings(&admin, &mut admin_connection, &warnings, &all).await;
    log.record(format!(
        "with a conflicting legacy row: {raised:#?}\n{after:#?}"
    ));
    assert_eq!(
        after.iter().filter(|r| r.2 == "extras").count(),
        1,
        "vacuity: exactly one legacy row is left behind"
    );
    assert_eq!(
        raised.len(),
        1,
        "the left-behind legacy row is reported once; got {raised:?}"
    );
    assert!(
        raised[0].contains("1 legacy extras fragment(s) were left unchanged"),
        "the warning names how many rows were left: {raised:?}"
    );

    // Without it every legacy row moves, and nothing is reported.
    let movable: Vec<Seed> = seeds()
        .into_iter()
        .filter(|s| !(s.scope == "workspace" && s.key == "ws_A" && s.name == "extras"))
        .collect();
    assert_eq!(movable.len(), all.len() - 1, "vacuity: one seed is dropped");
    let (raised, after) =
        pg_upgrade_warnings(&admin, &mut admin_connection, &warnings, &movable).await;
    log.record(format!(
        "without a conflicting legacy row: {raised:#?}\n{after:#?}"
    ));
    assert_eq!(
        after.iter().filter(|r| r.2 == "extras").count(),
        0,
        "vacuity: every legacy row moved"
    );
    assert!(
        raised.is_empty(),
        "no warning when no legacy row is left behind; got {raised:?}"
    );
}
