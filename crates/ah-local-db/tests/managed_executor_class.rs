// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The managed executor class in the store (Executor-Enrollment §3.1.1, "The
//! phased plan", K2, decisions D4 and D6; Batch K2b; migration
//! `20261102000200_managed_executor_class`).
//!
//! - an issuance round-trips its class, OS and binding, and a standard
//!   executor's reads back standard;
//! - the schema refuses a managed per-session identity, a managed row without
//!   an OS, a single-principal binding without a principal, and a class it
//!   does not know;
//! - the other-kind probe sees a live issuance of the other class;
//! - the managed-host admission predicate: standard executors are unaffected,
//!   a bound host takes its principal's work only, an unbound Windows host is
//!   refused, and an unbound host is admitted only with guest sessions or a
//!   session account that cannot become root; and the scoped matcher applies
//!   it.
//!
//! All against the SQLite store (full migration set on open); the
//! PostgreSQL schema is exercised by the production-shaped migration run.

use ah_domain_types::executor_features::{
    FeatureName, RequiredFeature,
    session_root::{SessionRootAccess, SessionRootReport},
    session_shape::SessionShape,
};
use ah_local_db::executor_features::ExecutorFeaturesStore;
use ah_local_db::placement::{
    ExecutorPlacementMatcher, ManagedHostAdmission, ManagedHostRefusal, PlacementError,
    PlacementScope, managed_host_admission_on,
};
use ah_local_db::{Database, IssuedSvidRow, IssuedSvidStore, ManagedExecutorClass, ManagedHostOs};
use sqlx::AnyPool;

const ORG: &str = "org-k2b";

fn row(serial: &str, vm_id: &str) -> IssuedSvidRow {
    IssuedSvidRow {
        serial_hex: serial.to_string(),
        tenant: ORG.to_string(),
        team_id: None,
        owner_user_id: None,
        project: None,
        vm_id: vm_id.to_string(),
        spiffe_id: format!("spiffe://ah.local/ah/executor/{vm_id}"),
        issued_at: 100,
        expires_at: 4_000_000_000,
        revoked_at: None,
        session: None,
        managed: None,
    }
}

fn managed(os: ManagedHostOs, single_principal: bool) -> Option<ManagedExecutorClass> {
    Some(ManagedExecutorClass {
        os,
        single_principal,
    })
}

async fn raw_insert(pool: &AnyPool, columns: &str, values: &str) -> Result<(), sqlx::Error> {
    sqlx::query(&format!(
        "INSERT INTO issued_svids (serial_hex, tenant, vm_id, spiffe_id, issued_at, expires_at, \
         {columns}) VALUES ('raw', '{ORG}', 'vm-raw', 'spiffe://x', 1, 2, {values})"
    ))
    .execute(pool)
    .await
    .map(|_| ())
}

#[tokio::test]
async fn an_issuance_round_trips_its_class() {
    let db = Database::open_in_memory().await.unwrap();
    let store = IssuedSvidStore::new(db.pool());
    let bound = IssuedSvidRow {
        owner_user_id: Some("user-alice".to_string()),
        managed: managed(ManagedHostOs::Windows, true),
        ..row("a1", "managed-bound")
    };
    for issued in [&bound, &row("c1", "byo")] {
        store.record_issued(issued).await.expect("record");
        assert_eq!(
            store.get_by_serial(&issued.serial_hex).await.unwrap().as_ref(),
            Some(issued),
            "the row reads back as written"
        );
    }
}

/// The CHECK constraints keep the class coherent whatever writes the row.
#[tokio::test]
async fn the_schema_refuses_an_incoherent_class() {
    let db = Database::open_in_memory().await.unwrap();
    let pool = db.pool();
    for (columns, values, what) in [
        (
            "scope, session_id, executor_class, managed_os",
            "'session', 's1', 'managed', 'linux'",
            "a managed per-session identity",
        ),
        ("executor_class", "'managed'", "a managed row without an OS"),
        ("managed_os", "'linux'", "an OS on a standard row"),
        (
            "executor_class, managed_os",
            "'managed', 'plan9'",
            "an OS the schema does not know",
        ),
        ("executor_class", "'platinum'", "an unknown class"),
        (
            "executor_class, managed_os, single_principal",
            "'managed', 'windows', 1",
            "a single-principal binding without a principal",
        ),
        (
            "single_principal, owner_user_id",
            "1, 'user-alice'",
            "a single-principal binding on a standard row",
        ),
    ] {
        assert!(
            raw_insert(pool, columns, values).await.is_err(),
            "the schema must refuse {what}"
        );
    }
    raw_insert(
        pool,
        "executor_class, managed_os, single_principal, owner_user_id",
        "'managed', 'windows', 1, 'user-alice'",
    )
    .await
    .expect("a coherent managed row is accepted");
}

/// One executor id is one kind of identity: a live issuance of the other
/// class answers the other-kind probe, a revoked or expired one does not.
#[tokio::test]
async fn the_other_kind_probe_sees_a_live_issuance_of_the_other_class() {
    let db = Database::open_in_memory().await.unwrap();
    let store = IssuedSvidStore::new(db.pool());
    store
        .record_issued(&IssuedSvidRow {
            managed: managed(ManagedHostOs::Linux, false),
            ..row("m1", "host")
        })
        .await
        .unwrap();
    let mut conn = db.pool().acquire().await.unwrap();
    for (session_scoped, is_managed, now, expected) in [
        (false, false, 200, true),
        (false, true, 200, false),
        (true, false, 200, true),
        (false, false, 4_000_000_001, false),
    ] {
        assert_eq!(
            IssuedSvidStore::has_live_issuance_of_other_kind_on(
                &mut conn,
                ORG,
                "host",
                session_scoped,
                is_managed,
                now,
            )
            .await
            .unwrap(),
            expected,
            "session_scoped={session_scoped} managed={is_managed} now={now}"
        );
    }
}

async fn seed(
    db: &Database,
    serial: &str,
    executor_id: &str,
    class: Option<ManagedExecutorClass>,
    owner: Option<&str>,
    root: SessionRootAccess,
    shape: Option<SessionShape>,
) {
    IssuedSvidStore::new(db.pool())
        .record_issued(&IssuedSvidRow {
            owner_user_id: owner.map(str::to_string),
            managed: class,
            ..row(serial, executor_id)
        })
        .await
        .unwrap();
    let mut features = vec![
        SessionRootReport {
            access: root,
            ..SessionRootReport::default()
        }
        .to_feature(),
    ];
    if let Some(shape) = shape {
        features.push(shape.to_feature());
    }
    ExecutorFeaturesStore::new(db.pool())
        .replace_features_for_org(executor_id, ORG, &features)
        .await
        .unwrap();
}

/// One executor of the predicate's table: its id, class, owner, session-root
/// verdict and (when reported) session shape.
type Case = (
    &'static str,
    Option<ManagedExecutorClass>,
    Option<&'static str>,
    SessionRootAccess,
    Option<SessionShape>,
);

async fn admission(db: &Database, executor_id: &str, user: Option<&str>) -> ManagedHostAdmission {
    let mut conn = db.pool().acquire().await.unwrap();
    managed_host_admission_on(&mut conn, ORG, executor_id, user).await.unwrap()
}

/// K2b's placement predicate, executor by executor.
#[tokio::test]
async fn the_managed_host_admission_predicate() {
    use SessionRootAccess::{No, Unknown, Yes};
    let db = Database::open_in_memory().await.unwrap();
    let cases: [Case; 8] = [
        ("byo", None, None, Yes, None),
        (
            "bound",
            managed(ManagedHostOs::Windows, true),
            Some("user-alice"),
            Yes,
            None,
        ),
        (
            "windows",
            managed(ManagedHostOs::Windows, false),
            None,
            No,
            Some(SessionShape::Guest),
        ),
        (
            "bare-yes",
            managed(ManagedHostOs::Linux, false),
            None,
            Yes,
            Some(SessionShape::Bare),
        ),
        (
            "bare-unknown",
            managed(ManagedHostOs::Macos, false),
            None,
            Unknown,
            None,
        ),
        (
            "bare-no",
            managed(ManagedHostOs::Linux, false),
            None,
            No,
            None,
        ),
        (
            "guest-yes",
            managed(ManagedHostOs::Linux, false),
            None,
            Yes,
            Some(SessionShape::Guest),
        ),
        (
            "guest-unknown",
            managed(ManagedHostOs::Linux, false),
            None,
            Unknown,
            Some(SessionShape::Guest),
        ),
    ];
    for (index, (id, class, owner, root, shape)) in cases.into_iter().enumerate() {
        seed(&db, &format!("s{index}"), id, class, owner, root, shape).await;
    }
    for user in [Some("user-alice"), Some("user-bob"), None] {
        assert_eq!(
            admission(&db, "byo", user).await,
            ManagedHostAdmission::NotManaged
        );
        for id in ["bare-no", "guest-yes", "guest-unknown"] {
            assert_eq!(
                admission(&db, id, user).await,
                ManagedHostAdmission::Admitted,
                "{id}"
            );
        }
        for id in ["bare-yes", "bare-unknown"] {
            assert_eq!(
                admission(&db, id, user).await,
                ManagedHostAdmission::Refused(ManagedHostRefusal::SessionsNotIsolated),
                "{id}"
            );
        }
        assert_eq!(
            admission(&db, "windows", user).await,
            ManagedHostAdmission::Refused(ManagedHostRefusal::WindowsHostNotSinglePrincipal)
        );
    }
    assert_eq!(
        admission(&db, "bound", Some("user-alice")).await,
        ManagedHostAdmission::Admitted
    );
    for user in [Some("user-bob"), None] {
        assert_eq!(
            admission(&db, "bound", user).await,
            ManagedHostAdmission::OtherPrincipal,
            "{user:?}"
        );
    }

    // The scoped matcher applies it: of the managed hosts only the isolated
    // ones (and, for Alice, her own) are candidates; a refusal is named.
    let required: RequiredFeature = serde_json::from_value(serde_json::json!({
        "feature": "session.root_access"
    }))
    .unwrap();
    let mut conn = db.pool().acquire().await.unwrap();
    let candidates = ExecutorPlacementMatcher::new(db.pool())
        .with_owner_scope(PlacementScope::org(ORG).for_user("user-alice"))
        .find_candidates_on(&mut conn, std::slice::from_ref(&required))
        .await
        .unwrap();
    let mut ids: Vec<String> = candidates.into_iter().map(|c| c.executor_id).collect();
    ids.sort();
    assert_eq!(
        ids,
        ["bare-no", "bound", "byo", "guest-unknown", "guest-yes"]
    );

    let db = Database::open_in_memory().await.unwrap();
    seed(
        &db,
        "w",
        "windows",
        managed(ManagedHostOs::Windows, false),
        None,
        No,
        None,
    )
    .await;
    let mut conn = db.pool().acquire().await.unwrap();
    match ExecutorPlacementMatcher::new(db.pool())
        .with_owner_scope(PlacementScope::org(ORG).for_user("user-alice"))
        .find_candidates_on(&mut conn, std::slice::from_ref(&required))
        .await
    {
        Err(PlacementError::NoMatchingExecutor { unmet }) => {
            assert!(
                unmet.iter().any(|reason| reason.name
                    == FeatureName::new("session.shape").unwrap()
                    && reason.reason.starts_with("managed_windows_host_not_single_principal")),
                "{unmet:?}"
            );
        }
        other => panic!("an unbound Windows managed host is no candidate: {other:?}"),
    }
}
