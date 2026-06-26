// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Durable-Execution-State-and-HA **M11 (Team-actor shard ownership)**
//! verification.
//!
//! The two M11 tests exercise the REAL [`PostgresShardCoordinator`] +
//! [`ShardActor`] + the underlying M4 [`ShardStore`] end to end:
//!
//!   * `actor_ownership_optional_and_off_by_default`
//!   * `actor_failover_no_double_write`
//!
//! # Database backend (M0b isolated-schema pattern)
//!
//! When `DATABASE_URL` names a Postgres instance, every test runs against REAL
//! Postgres with per-run-unique org/cell/shard ids so concurrent runs / reruns
//! against the same database are isolated (the M0b isolated-schema discipline —
//! distinct key namespaces per run, never a shared mutable fixture). A
//! configured-but-unreachable Postgres URL is a test FAILURE (panics), never a
//! silent green skip. With no Postgres URL the tests run against in-memory
//! SQLite, which exercises exactly the same store code paths over the `Any`
//! pool.

use std::sync::Arc;

use ah_local_db::{
    CoordinatorConfig, CoordinatorError, Database, DatabaseBackend, PostgresShardCoordinator,
    ServerNodeStore, SessionEventStore, SessionWrite, ShardSessionApi, ShardStore,
    connection::{PoolConfig, PostgresConfig, SslMode},
    shard_id_for,
};

/// Process-unique suffix so reruns against the same Postgres database never
/// collide on primary keys.
fn uniq() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    format!("{nanos}-{}", N.fetch_add(1, Ordering::Relaxed))
}

/// Open the test database. Real Postgres when `DATABASE_URL` is a Postgres URL
/// (fail-not-skip on open/migration error); in-memory SQLite otherwise. Either
/// way the SAME coordinator/actor/store code runs over the `Any` pool.
async fn open_db() -> Database {
    match std::env::var("DATABASE_URL").ok() {
        Some(url) if url.starts_with("postgres://") || url.starts_with("postgresql://") => {
            let config = PostgresConfig {
                pool: PoolConfig {
                    min_connections: 1,
                    max_connections: 5,
                    connect_timeout: 10,
                    ..Default::default()
                },
                ssl_mode: SslMode::Prefer,
                require_ssl: false,
                ..Default::default()
            };
            let db = Database::open_postgres(&url, &config).await.unwrap_or_else(|e| {
                panic!(
                    "DATABASE_URL is set ({url}) but opening/migrating Postgres failed: {e}. \
                     A configured Postgres URL that cannot be opened/migrated is a test \
                     FAILURE, not a skip."
                )
            });
            assert_eq!(db.backend(), DatabaseBackend::Postgres);
            db
        }
        _ => Database::open_in_memory().await.expect("in-memory sqlite"),
    }
}

/// **M11 verification 1: `actor_ownership_optional_and_off_by_default`.**
///
/// Proves the cutover is API-transparent:
///
/// 1. With actor ownership **disabled** (the default — a freshly constructed
///    [`PostgresShardCoordinator`] claims no lease, spawns no actor), a session
///    write runs via the M4 DB-claimed path: any replica applies it through the
///    stable [`ShardSessionApi::submit`], fenced on the live shard epoch. The
///    shard remains unowned (no `owner_node`).
/// 2. **Enabling** actor ownership for the shard does NOT change the API
///    surface: the caller still constructs a `SessionWrite` and calls
///    `.submit(..)` on a `dyn ShardSessionApi` — the SAME type, method, request
///    and result. The only difference is which component owns the write (an
///    in-memory single-writer actor instead of the DB-claimed path).
/// 3. Both paths produce the same observable result via the same API: the
///    durable per-session event `seq` is a single gap-free monotonic stream
///    spanning the disabled and enabled writes, read back via the same
///    [`SessionEventStore`] cursor either replica would serve.
#[tokio::test]
async fn actor_ownership_optional_and_off_by_default() {
    let db = open_db().await;
    let pool = db.pool();

    let node = format!("node-{}", uniq());
    ServerNodeStore::new(pool).register(&node, "v1", "ep").await.unwrap();

    let cell = format!("cell-{}", uniq());
    let org = format!("org-{}", uniq());
    let partition = "0";
    let sid = shard_id_for(&org, "session", partition);
    let session = format!("sess-{}", uniq());

    ShardStore::new(pool).ensure(&cell, &sid, &org, partition).await.unwrap();

    let coord = PostgresShardCoordinator::new(pool.clone(), CoordinatorConfig::new(&node));

    // ---- (1) DISABLED (default): the M4 DB-claimed path. No lease is claimed;
    //          the shard stays unowned. The write goes through the SAME stable
    //          API trait object. ----
    assert_eq!(
        ShardStore::new(pool).get(&cell, &sid).await.unwrap().unwrap().owner_node,
        None,
        "off by default: no actor owns the shard"
    );
    let disabled_api: Arc<dyn ShardSessionApi> = coord.db_claimed_executor(&cell, &sid, 0);
    let seq_disabled = disabled_api
        .submit(SessionWrite::new(session.clone(), "started", None))
        .await
        .expect("DB-claimed write applies via the stable API");
    assert_eq!(seq_disabled, 1);
    // Still unowned: enabling was never invoked, so the M4 path is unchanged.
    assert_eq!(
        ShardStore::new(pool).get(&cell, &sid).await.unwrap().unwrap().owner_node,
        None,
        "the DB-claimed path never claims a shard lease"
    );

    // ---- (2) ENABLE actor ownership: identical API surface. The cutover bumps
    //          the epoch (claim at e+1) and now an in-memory actor owns the
    //          shard, but the caller's API is byte-for-byte the same trait. ----
    let actor = coord
        .enable_actor_ownership(&cell, &sid, &org, partition)
        .await
        .expect("enable actor ownership for the shard");
    let owned = ShardStore::new(pool).get(&cell, &sid).await.unwrap().unwrap();
    assert_eq!(owned.owner_node.as_deref(), Some(node.as_str()));
    assert_eq!(owned.epoch, 1, "cutover claimed at epoch e+1");
    assert_eq!(actor.owned_epoch(), 1);

    let enabled_api: Arc<dyn ShardSessionApi> = Arc::new(actor);
    let seq_enabled = enabled_api
        .submit(SessionWrite::new(
            session.clone(),
            "progress",
            Some(r#"{"p":1}"#.into()),
        ))
        .await
        .expect("actor write applies via the SAME stable API");

    // ---- (3) SAME observable result via the SAME API: one gap-free monotonic
    //          stream spanning both paths, read via the shared cursor. ----
    assert_eq!(
        seq_enabled, 2,
        "the actor write continues the same session-event stream the DB-claimed write started"
    );
    let stream = SessionEventStore::new(pool).read_after(&session, 0).await.unwrap();
    assert_eq!(stream.len(), 2);
    assert_eq!(stream[0].seq, 1);
    assert_eq!(stream[0].kind, "started");
    assert_eq!(stream[1].seq, 2);
    assert_eq!(stream[1].kind, "progress");

    db.close().await;
}

/// **M11 verification 2: `actor_failover_no_double_write`.**
///
/// Proves the epoch cutover on owner death has no double-write window:
///
/// 1. Node A enables actor ownership and becomes the single writer at epoch
///    `e = 1`; it applies a write.
/// 2. Node A "dies": its DB-time lease is expired (modelled via the §4 DB-time
///    `set_deadline_for_test`, never a host clock). A peer (node B) fails the
///    shard over — claiming it via [`ShardStore::claim`], which succeeds only
///    because the lease has expired and **bumps the epoch to `e+1 = 2`**.
/// 3. The dead owner's actor submits a **late** write. It is **fenced** at its
///    now-stale epoch 1 (the live shard epoch is 2): the write is rejected with
///    [`CoordinatorError::Fenced`] and never appended — the §4 stale-owner
///    fence, exactly as the M4 operations worker fences a stale-owner op.
/// 4. The peer at epoch 2 applies its write successfully. The durable
///    session-event stream therefore contains the original owner's write and
///    the peer's write but NOT the fenced late write — **no double write across
///    the cutover**, and exactly one owner's writes survive at any epoch.
#[tokio::test]
async fn actor_failover_no_double_write() {
    let db = open_db().await;
    let pool = db.pool();

    let node_a = format!("nodeA-{}", uniq());
    let node_b = format!("nodeB-{}", uniq());
    ServerNodeStore::new(pool).register(&node_a, "v1", "epA").await.unwrap();
    ServerNodeStore::new(pool).register(&node_b, "v1", "epB").await.unwrap();

    let cell = format!("cell-{}", uniq());
    let org = format!("org-{}", uniq());
    let partition = "0";
    let sid = shard_id_for(&org, "session", partition);
    let session = format!("sess-{}", uniq());

    ShardStore::new(pool).ensure(&cell, &sid, &org, partition).await.unwrap();

    let coord_a = PostgresShardCoordinator::new(pool.clone(), CoordinatorConfig::new(&node_a));
    let coord_b = PostgresShardCoordinator::new(pool.clone(), CoordinatorConfig::new(&node_b));

    // ---- (1) Node A owns the shard at epoch 1 and writes. ----
    let owner = coord_a
        .enable_actor_ownership(&cell, &sid, &org, partition)
        .await
        .expect("node A enables actor ownership");
    assert_eq!(owner.owned_epoch(), 1);
    let seq1 = owner
        .submit(SessionWrite::new(session.clone(), "owner-write", None))
        .await
        .expect("the live owner writes at epoch 1");
    assert_eq!(seq1, 1);

    // ---- (2) Node A dies: expire its lease in DB time, then node B fails the
    //          shard over — claiming at epoch e+1 = 2. ----
    ShardStore::new(pool).set_deadline_for_test(&cell, &sid, -10).await.unwrap();
    let peer = coord_b
        .failover_shard(&cell, &sid)
        .await
        .expect("failover query")
        .expect("node B claims the dead owner's shard");
    assert_eq!(peer.owned_epoch(), 2, "the peer claims at epoch+1");
    assert_eq!(
        ShardStore::new(pool).current_epoch(&cell, &sid).await.unwrap(),
        Some(2)
    );

    // ---- (3+4) Drive BOTH writes CONCURRENTLY (no hand-sequencing of the
    //            fence vs the append): the dead owner's write at the stale epoch
    //            1 and the peer's write at epoch 2 race. Fix #5 makes the fence +
    //            append a SINGLE atomic operation, so the stale one is rejected
    //            by the append guard itself (`Fenced`) and the current-epoch one
    //            commits — exactly one durable write for the contended position,
    //            no double write across the cutover. ----
    let late_fut = owner.submit(SessionWrite::new(session.clone(), "dead-owner-late", None));
    let peer_fut = peer.submit(SessionWrite::new(session.clone(), "peer-write", None));
    let (late, peer_res) = tokio::join!(late_fut, peer_fut);
    match late {
        Err(CoordinatorError::Fenced {
            attempted, current, ..
        }) => {
            assert_eq!(attempted, 1, "the dead owner attempted at its stale epoch");
            assert_eq!(current, 2, "the live epoch had moved to the peer's epoch");
        }
        other => panic!("the dead owner's late write MUST be fenced, got {other:?}"),
    }
    let seq2 = peer_res.expect("the new owner writes at epoch 2");
    assert_eq!(
        seq2, 2,
        "no double write: the fenced attempt did not consume a seq"
    );

    let stream = SessionEventStore::new(pool).read_after(&session, 0).await.unwrap();
    assert_eq!(
        stream.len(),
        2,
        "exactly two durable writes survive: the original owner's and the peer's"
    );
    assert_eq!(stream[0].kind, "owner-write");
    assert_eq!(stream[1].kind, "peer-write");
    assert!(
        stream.iter().all(|e| e.kind != "dead-owner-late"),
        "the fenced late write must NOT appear in the durable stream"
    );

    db.close().await;
}
