// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Migration `20261114001000_session_obligation_provisional_capsule` on a
//! **populated** database, for both engines
//! (`specs/Agent-Session-Supervision.md` section 3.1, rule 7).
//!
//! The migration relaxes the database trigger that makes an obligation's launch
//! capsule immutable, for one replacement only: the provisional capsule of a
//! launch that allocates its own workspace, replaced once by the final capsule
//! while the obligation is progressing, `planned`, and has no fence and no
//! payload pin. The rule is enforced by the database itself, so this test
//! drives it with raw SQL (not through `SessionObligationStore`, whose own
//! checks would hide a hole in the trigger):
//!
//! - every migration before it is applied, obligations are seeded with the
//!   writer contract of that time, and the immutability the migration relaxes
//!   is shown to hold first (vacuity guard);
//! - after the upgrade the seeded rows are intact, the provisional capsule of
//!   a fresh obligation is replaced exactly once, and every other change is
//!   refused: a capsule already bound, a replacement that is itself
//!   provisional, a fence, a pin, a non-progressing obligation, a changed
//!   release authority or start-effect root, and a capsule that never was
//!   provisional;
//! - the down migration restores the strict trigger.
//!
//! No mocks: real SQLite files and the ephemeral PostgreSQL the `just test-*`
//! recipes provide (`DATABASE_URL`).

#[path = "support/test_log.rs"]
mod test_log;

use ah_local_db::migrations::{
    POSTGRES_MIGRATOR, SQLITE_MIGRATOR, run_postgres_migrations, run_sqlite_migrations,
};
use sqlx::migrate::Migrator;
use sqlx::postgres::PgConnectOptions;
use sqlx::sqlite::SqliteConnectOptions;
use sqlx::{AnyConnection, ConnectOptions, Connection};
use std::borrow::Cow;
use std::str::FromStr;
use test_log::TestLog;

const VERSION: i64 = 20261114001000;

const SQLITE_DOWN: &str =
    include_str!("../migrations/20261114001000_session_obligation_provisional_capsule.down.sql");
const POSTGRES_DOWN: &str = include_str!(
    "../migrations/postgres/20261114001000_session_obligation_provisional_capsule.down.sql"
);

/// The default tenant, the only organization the migrations seed.
const ORG: &str = ah_local_db::DEFAULT_TENANT_ID;

/// The embedded migration set of `migrator` up to, and excluding, `version`.
fn migrations_before(migrator: &Migrator, version: i64) -> Migrator {
    Migrator {
        migrations: Cow::Owned(migrator.iter().filter(|m| m.version < version).cloned().collect()),
        ..Migrator::DEFAULT
    }
}

/// A launch capsule document carrying `binding` (or none) in its policy
/// settings and `marker` so two capsules of one obligation differ.
fn capsule(binding: Option<&str>, marker: &str) -> String {
    let settings = match binding {
        Some(binding) => format!("{{\"workspaceBinding\":\"{binding}\"}}"),
        None => "{}".to_string(),
    };
    format!("{{\"revision\":\"{marker}\",\"policySettings\":{settings}}}")
}

/// An obligation row as the writer of the migrations before this one wrote it.
/// `extra` is `(column, literal)` pairs that override the planned, unpinned,
/// progressing defaults.
fn obligation(session: &str, binding: Option<&str>, extra: &[(&str, &str)]) -> String {
    let mut columns: Vec<(String, String)> = vec![
        ("obligation_id".into(), format!("'ob-{session}'")),
        ("org_id".into(), format!("'{ORG}'")),
        ("session_id".into(), format!("'{session}'")),
        ("launch_surface_id".into(), "'rest-task'".into()),
        ("desired_progress".into(), "'progressing'".into()),
        ("observed_execution".into(), "'absent'".into()),
        (
            "launch_capsule_revision".into(),
            format!("'{session}-provisional'"),
        ),
        (
            "launch_capsule_json".into(),
            format!("'{}'", capsule(binding, &format!("{session}-provisional"))),
        ),
        ("activation_payload_identity".into(), "'[]'".into()),
        ("payload_release_authority".into(), "'authority'".into()),
        ("payload_pin_state".into(), "'unpinned'".into()),
        ("start_effect_root_id".into(), "'root'".into()),
        ("admitted_at".into(), "'2026-11-14T00:00:00.000Z'".into()),
        ("updated_at".into(), "'2026-11-14T00:00:00.000Z'".into()),
        ("last_event_id".into(), "'event'".into()),
    ];
    for (column, literal) in extra {
        match columns.iter_mut().find(|(name, _)| name == column) {
            Some(slot) => slot.1 = (*literal).to_string(),
            None => columns.push(((*column).to_string(), (*literal).to_string())),
        }
    }
    format!(
        "INSERT INTO session_obligations ({}) VALUES ({})",
        columns.iter().map(|(c, _)| c.as_str()).collect::<Vec<_>>().join(", "),
        columns.iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>().join(", "),
    )
}

/// Whether `statement` succeeds; it is always rolled back.
async fn succeeds(connection: &mut AnyConnection, statement: &str) -> bool {
    let mut tx = connection.begin().await.expect("begin");
    let ok = sqlx::query(statement).execute(&mut *tx).await.is_ok();
    tx.rollback().await.expect("rollback");
    ok
}

async fn run(connection: &mut AnyConnection, statement: &str) {
    sqlx::query(statement)
        .execute(connection)
        .await
        .unwrap_or_else(|e| panic!("{statement}: {e}"));
}

/// `UPDATE` of the capsule of `session` to `capsule_json`, plus `set` clauses.
fn swap(session: &str, capsule_json: &str, set: &str) -> String {
    format!(
        "UPDATE session_obligations SET launch_capsule_json = '{capsule_json}', \
         launch_capsule_revision = '{session}-final'{set} WHERE session_id = '{session}'"
    )
}

/// A swap the trigger must refuse: what is wrong with it, the columns that make
/// its otherwise replaceable obligation unfit, and the `UPDATE` itself.
type RefusedSwap<'a> = (&'a str, Vec<(&'a str, &'a str)>, String);

const SEEDED: [&str; 2] = ["legacy-provisional", "legacy-bound"];

/// The rows every case starts from, as a stable `session|revision` listing.
async fn rows(connection: &mut AnyConnection) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT session_id || '|' || launch_capsule_revision FROM session_obligations \
         ORDER BY session_id",
    )
    .fetch_all(connection)
    .await
    .expect("read rows")
}

/// Seed the rows the upgrade must keep, with the writer contract of the
/// migrations before this one.
async fn seed(connection: &mut AnyConnection) {
    run(connection, &obligation(SEEDED[0], Some("provisional"), &[])).await;
    run(connection, &obligation(SEEDED[1], Some("bound"), &[])).await;
}

/// What the trigger must do after the upgrade.
async fn check_relaxed(log: &mut TestLog, connection: &mut AnyConnection) {
    let backend = connection.backend_name().to_string();
    let bound = capsule(Some("bound"), "final");
    let provisional_again = capsule(Some("provisional"), "again");
    let unmarked = capsule(None, "unmarked");

    // The seeded provisional capsule is replaced once, then it is final.
    assert!(
        succeeds(connection, &swap(SEEDED[0], &bound, "")).await,
        "{backend}: a provisional capsule of a planned obligation is replaced"
    );
    run(connection, &swap(SEEDED[0], &bound, "")).await;
    log.record(format!("{backend}: seeded provisional capsule replaced"));
    assert!(
        !succeeds(
            connection,
            &swap(SEEDED[0], &capsule(Some("bound"), "second"), "")
        )
        .await,
        "{backend}: the replacement happens once"
    );
    assert!(
        !succeeds(connection, &swap(SEEDED[0], &provisional_again, "")).await,
        "{backend}: a bound capsule is never made provisional again"
    );
    // A capsule that was bound from the start is immutable.
    assert!(
        !succeeds(
            connection,
            &swap(SEEDED[1], &capsule(Some("bound"), "other"), "")
        )
        .await,
        "{backend}: a capsule that never was provisional stays immutable"
    );

    // Each refusal below starts from a provisional, otherwise replaceable row.
    let refused: [RefusedSwap; 7] = [
        (
            "replacement that is itself provisional",
            vec![],
            swap("c-provisional", &provisional_again, ""),
        ),
        (
            "allocation fence",
            vec![
                ("allocation_fence_nonce", "'n'"),
                ("allocation_fence_epoch", "0"),
            ],
            swap("c-alloc-fence", &bound, ""),
        ),
        (
            "launch fence",
            vec![("launch_fence_nonce", "'n'"), ("launch_fence_epoch", "0")],
            swap("c-launch-fence", &bound, ""),
        ),
        (
            "payload pin",
            vec![("payload_pin_state", "'pinned'")],
            swap("c-pinned", &bound, ""),
        ),
        (
            "suspended obligation",
            vec![("desired_progress", "'suspended'")],
            swap("c-suspended", &bound, ""),
        ),
        (
            "started phase",
            vec![("start_phase", "'allocating'")],
            swap("c-phase", &bound, ""),
        ),
        (
            "changed release authority",
            vec![],
            swap(
                "c-authority",
                &bound,
                ", payload_release_authority = 'other'",
            ),
        ),
    ];
    for (what, extra, statement) in refused {
        let session = statement
            .rsplit("session_id = '")
            .next()
            .and_then(|tail| tail.strip_suffix('\''))
            .expect("session in statement")
            .to_string();
        run(
            connection,
            &obligation(&session, Some("provisional"), &extra),
        )
        .await;
        assert!(
            !succeeds(connection, &statement).await,
            "{backend}: refused: {what}"
        );
    }
    // The start-effect root is as fixed as the release authority.
    run(connection, &obligation("c-root", Some("provisional"), &[])).await;
    assert!(
        !succeeds(
            connection,
            &swap("c-root", &bound, ", start_effect_root_id = 'other'")
        )
        .await,
        "{backend}: refused: changed start-effect root"
    );
    // Vacuity: the same fixture without the offending condition is replaceable.
    run(
        connection,
        &obligation("c-control", Some("provisional"), &[]),
    )
    .await;
    assert!(
        succeeds(connection, &swap("c-control", &bound, "")).await,
        "{backend}: the refusals are not vacuous: the plain provisional row swaps"
    );
    assert!(
        succeeds(connection, &swap("c-control", &unmarked, "")).await,
        "{backend}: the trigger only requires the replacement not to be provisional"
    );
    // A row whose capsule has no marker at all (NULL under SQL three-valued
    // logic) is immutable, not silently unguarded.
    run(connection, &obligation("c-unmarked", None, &[])).await;
    assert!(
        !succeeds(connection, &swap("c-unmarked", &bound, "")).await,
        "{backend}: a capsule without the marker is immutable"
    );
}

/// What the trigger must do before the upgrade and after the down migration:
/// the capsule of a provisional-looking row is immutable.
async fn check_strict(backend: &str, connection: &mut AnyConnection, session: &str) {
    run(connection, &obligation(session, Some("provisional"), &[])).await;
    assert!(
        !succeeds(
            connection,
            &swap(session, &capsule(Some("bound"), "final"), "")
        )
        .await,
        "{backend}: the capsule is immutable"
    );
}

#[tokio::test]
async fn test_session_obligation_provisional_capsule_migration_upgrades_a_populated_database() {
    let mut log = TestLog::new("session-obligation-provisional-capsule-migration");
    sqlx::any::install_default_drivers();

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
    .expect("apply the migrations before the provisional capsule");
    connection.close().await.expect("close");
    let url = format!("sqlite://{}?mode=rw", path.display());
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    seed(&mut any).await;
    check_strict("sqlite", &mut any, "pre-upgrade").await;
    let before = rows(&mut any).await;
    assert_eq!(before.len(), 3, "vacuity: the seeded rows are read");
    any.close().await.expect("close");

    let mut connection = options.connect().await.expect("reopen sqlite");
    run_sqlite_migrations(&mut connection, &SQLITE_MIGRATOR)
        .await
        .expect("upgrade sqlite");
    connection.close().await.expect("close");
    let mut any = AnyConnection::connect(&url).await.expect("open sqlite as any");
    assert_eq!(
        rows(&mut any).await,
        before,
        "sqlite: the upgrade keeps every row"
    );
    check_relaxed(&mut log, &mut any).await;
    sqlx::raw_sql(SQLITE_DOWN).execute(&mut any).await.expect("revert sqlite");
    check_strict("sqlite after down", &mut any, "post-down").await;
    any.close().await.expect("close");

    // PostgreSQL, in a database of its own.
    let admin_url = std::env::var("DATABASE_URL").expect(
        "DATABASE_URL must name the ephemeral PostgreSQL the `just test-*` recipes provide; \
         refusing a vacuous pass",
    );
    let admin = PgConnectOptions::from_str(&admin_url).expect("parse DATABASE_URL");
    let database = format!("provisional_capsule_{}", uuid::Uuid::new_v4().simple());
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
        .expect("apply the migrations before the provisional capsule");
        let pg_url = options.to_url_lossy();
        let mut any = AnyConnection::connect(pg_url.as_str()).await.expect("connect as any");
        seed(&mut any).await;
        check_strict("postgres", &mut any, "pre-upgrade").await;
        let before = rows(&mut any).await;
        assert_eq!(before.len(), 3, "vacuity: the seeded rows are read");
        run_postgres_migrations(&mut connection, &POSTGRES_MIGRATOR)
            .await
            .expect("upgrade postgres");
        assert_eq!(
            rows(&mut any).await,
            before,
            "postgres: the upgrade keeps every row"
        );
        check_relaxed(&mut log, &mut any).await;
        sqlx::raw_sql(POSTGRES_DOWN).execute(&mut any).await.expect("revert postgres");
        check_strict("postgres after down", &mut any, "post-down").await;
        any.close().await.expect("close");
        connection.close().await.expect("close");
    }
    sqlx::query(&format!("DROP DATABASE {database} WITH (FORCE)"))
        .execute(&mut admin_connection)
        .await
        .expect("drop database");
}
