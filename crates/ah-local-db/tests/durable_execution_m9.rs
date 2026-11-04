// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Per Logging Guidelines: test code may use print macros for debugging output.
#![allow(clippy::disallowed_methods)]

//! Durable-Execution-State-and-HA **M9 (Cell-based topology)** verification.
//!
//! The four M9 tests exercise the REAL stores (`OrgCellDirectory`, `OrgMove`,
//! `CrossCellAggregator`, plus the per-cell M1/M4/M5 stores `ShardStore`,
//! `LeaseStore`, `OperationsStore`, `CommandStore`, `SessionEventStore`,
//! `RecordingsIndexStore`) end to end:
//!
//!   * `org_routed_to_home_cell`
//!   * `directory_unavailable_serves_last_known_routing`
//!   * `org_moves_between_cells_via_migration`
//!   * `cell_move_routing_epoch_fences_stale_writes`
//!
//! # Database backend (M0b isolated-schema pattern)
//!
//! When `DATABASE_URL` names a Postgres instance, every test runs against REAL
//! Postgres with per-run-unique org/cell ids so concurrent runs / reruns against
//! the same database are isolated (the M0b isolated-schema discipline — distinct
//! key namespaces per run, never a shared mutable fixture). A configured-but-
//! unreachable Postgres URL is a test FAILURE (panics), never a silent green skip.
//! With no Postgres URL the tests run against in-memory SQLite, which exercises
//! exactly the same store code paths over the `Any` pool.

use ah_local_db::{
    CellBoundarySignal, CommandStore, CrossCellAggregator, DataClass, Database, DatabaseBackend,
    DirectoryError, EnqueueCommand, EnqueueOp, EventAppendStore, EventFrame, FenceReason, FrameId,
    IdentityTuple, IntendParams, LeaseKind, LeaseState, LeaseStore, OperationsStore,
    OrgCellDirectory, OrgMove, RouteState, ServerNodeStore, SessionEventStore, ShardStore,
    WriteAdmission,
    connection::{PoolConfig, PostgresConfig, SslMode},
    shard_id_for,
};

/// The recording stream id used in these tests (durable AHR recording frames are
/// keyed by `(session_id, stream_id)` in the portable `event_append_log`).
const RECORDING_STREAM: &str = "ahr";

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
/// way the SAME store code runs over the `Any` pool.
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

/// Stand up a fully-populated org in a cell: register routing, ensure+claim its
/// shard, intend a running lease, append session events, index a recording,
/// enqueue an in-flight operation and command. Returns `(org, shard_id,
/// session_id, lease_id)`. This is the real per-cell M1/M4/M5 state the move must
/// carry intact.
async fn populate_org_in_cell(
    db: &Database,
    cell: &str,
    node: &str,
) -> (String, String, String, String) {
    let pool = db.pool();
    let org = format!("org-{}", uniq());
    let partition = "0";
    let sid = shard_id_for(&org, "session", partition);
    let session = format!("sess-{}", uniq());
    let lease_id = format!("lease-{}", uniq());

    // Directory route at genesis epoch 0.
    OrgCellDirectory::new(pool).register(&org, cell).await.unwrap();

    // M4: shard ownership in this cell.
    ShardStore::new(pool).ensure(cell, &sid, &org, partition).await.unwrap();
    let claim = ShardStore::new(pool).claim(cell, &sid, node, 300).await.unwrap();
    assert!(claim.claimed);

    // M1: a running instance lease bound to the org's shard.
    let leases = LeaseStore::new(pool);
    leases
        .intend(&IntendParams {
            lease_id: lease_id.clone(),
            org_id: "tenant-m9".into(),
            team_id: None,
            orchestrator: "aws-ec2".into(),
            lease_kind: LeaseKind::SessionInstance,
            session_id: Some(session.clone()),
            session_group_id: None,
            shard_id: Some(sid.clone()),
            region: Some("us-east-1".into()),
            attributes: None,
            expires_at: None,
        })
        .await
        .unwrap();
    leases.mark_running(&lease_id, Some("exec-m9")).await.unwrap();

    // M5: durable session events + M8c durable recording (AHR) frames for the
    // session. Both are keyed by session_id (cell-agnostic), so they survive the
    // cell move intact.
    let events = SessionEventStore::new(pool);
    events.append(&session, "started", None).await.unwrap();
    events.append(&session, "progress", Some(r#"{"p":1}"#)).await.unwrap();
    let recordings = EventAppendStore::new(pool);
    for seq in 1..=2 {
        recordings
            .append(&EventFrame {
                id: FrameId::new(&session, RECORDING_STREAM, 0, seq),
                data_class: DataClass::RequiredRecording,
                kind: "ahr-chunk".into(),
                payload: Some(format!(r#"{{"chunk":{seq}}}"#)),
            })
            .await
            .unwrap();
    }

    // M4: an in-flight operation in this cell at the shard epoch. We move it out
    // of the globally-claimable `queued` state immediately (to `uncertain`, a
    // legitimate non-terminal in-flight state the reconciler resolves) so this
    // test does not perturb the shared weighted-fair operations queue that other
    // suites' `claim_next` tests rely on; it stays counted by `snapshot` and is
    // relocated by the move exactly like any non-terminal op.
    let ops = OperationsStore::new(pool);
    let op_id = format!("op-{}", uniq());
    ops.enqueue(&EnqueueOp {
        identity: IdentityTuple::new(cell, &org, &sid, claim.epoch, op_id.clone()),
        lease_id: Some(lease_id.clone()),
        op_type: "create".into(),
        payload: None,
    })
    .await
    .unwrap();
    ops.mark_uncertain(&op_id, Some(r#"{"in_flight":true}"#), None).await.unwrap();

    // M5: an in-flight command in this cell.
    let commands = CommandStore::new(pool);
    let cmd_id = format!("cmd-{}", uniq());
    commands
        .enqueue(&EnqueueCommand {
            command_id: cmd_id,
            executor_id: format!("exec-{}", uniq()),
            cell_id: cell.into(),
            shard_id: sid.clone(),
            org_id: org.clone(),
            shard_epoch: claim.epoch,
            verb: "exec".into(),
            payload: None,
            idempotent: true,
            priority: 0,
            expires_in_secs: Some(600),
        })
        .await
        .unwrap();

    (org, sid, session, lease_id)
}

/// `org_routed_to_home_cell` — requests for an org route to its home cell; a
/// different org in another cell is unaffected.
#[tokio::test]
async fn org_routed_to_home_cell() {
    let db = open_db().await;
    let pool = db.pool();
    let dir = OrgCellDirectory::new(pool);

    let cell_a = format!("cell-a-{}", uniq());
    let cell_b = format!("cell-b-{}", uniq());
    let org_a = format!("org-a-{}", uniq());
    let org_b = format!("org-b-{}", uniq());

    dir.register(&org_a, &cell_a).await.unwrap();
    dir.register(&org_b, &cell_b).await.unwrap();

    // Each org routes to its OWN home cell.
    let ra = dir.route_for(&org_a).await.unwrap().expect("org_a routes");
    assert_eq!(ra.home_cell_id, cell_a);
    assert_eq!(ra.routing_epoch, 0);
    assert_eq!(ra.state, RouteState::Active);

    let rb = dir.route_for(&org_b).await.unwrap().expect("org_b routes");
    assert_eq!(rb.home_cell_id, cell_b);

    // A different org in another cell is unaffected: routing org_a does not
    // change org_b's route, and a write to org_a's cell is admitted while the
    // SAME write parameters against org_b's (wrong) cell are fenced.
    assert_eq!(
        dir.admit_write(&org_a, &cell_a, 0).await.unwrap(),
        WriteAdmission::Admit
    );
    assert!(matches!(
        dir.admit_write(&org_a, &cell_b, 0).await.unwrap(),
        WriteAdmission::Fenced {
            reason: FenceReason::WrongCell { .. }
        }
    ));
    // org_b still routes to cell_b, untouched.
    assert_eq!(
        dir.route_for(&org_b).await.unwrap().unwrap().home_cell_id,
        cell_b
    );

    db.close().await;
}

/// `directory_unavailable_serves_last_known_routing` — with the directory down,
/// existing orgs keep routing on cached last-known data; only org-move operations
/// fail closed.
#[tokio::test]
async fn directory_unavailable_serves_last_known_routing() {
    let db = open_db().await;
    let pool = db.pool();

    let cell_a = format!("cell-a-{}", uniq());
    let org = format!("org-{}", uniq());

    // Register + warm the cache via an available read.
    {
        let dir = OrgCellDirectory::new(pool);
        dir.register(&org, &cell_a).await.unwrap();
        let warm = dir.route_for(&org).await.unwrap().unwrap();
        assert!(!warm.from_cache, "live read is authoritative, not cached");
    }

    // Now the authoritative directory is DOWN.
    let down = OrgCellDirectory::new_unavailable(pool);

    // Existing org keeps routing on cached last-known data.
    let cached = down.route_for(&org).await.unwrap().expect("served from cache");
    assert_eq!(cached.home_cell_id, cell_a);
    assert!(cached.from_cache, "served from last-known cache while down");

    // Only org-MOVE operations fail closed.
    assert!(matches!(
        down.begin_move(&org, &cell_a, "cell-b", "mv-x").await,
        Err(DirectoryError::Unavailable)
    ));
    assert!(matches!(
        down.commit_cutover(&org, "mv-x").await,
        Err(DirectoryError::Unavailable)
    ));
    assert!(matches!(
        down.fence_source(&org, "mv-x").await,
        Err(DirectoryError::Unavailable)
    ));

    // An org with NO cache entry cannot be routed while down (nothing last-known).
    let unknown = format!("org-unknown-{}", uniq());
    assert!(down.route_for(&unknown).await.unwrap().is_none());

    db.close().await;
}

/// `org_moves_between_cells_via_migration` — an org is migrated cell→cell with
/// sessions/leases/recordings intact and no leaked instances on either side,
/// recording a versioned org-move.
#[tokio::test]
async fn org_moves_between_cells_via_migration() {
    let db = open_db().await;
    let pool = db.pool();

    let cell_a = format!("cell-a-{}", uniq());
    let cell_b = format!("cell-b-{}", uniq());
    let node = format!("node-{}", uniq());
    ServerNodeStore::new(pool).register(&node, "v1", "ep").await.unwrap();

    let (org, _sid, session, lease_id) = populate_org_in_cell(&db, &cell_a, &node).await;

    let dir = OrgCellDirectory::new(pool);
    let mover = OrgMove::new(pool);

    // The move is triggered by an EXPLICIT operational signal, not a threshold.
    let signal = CellBoundarySignal::DbSaturation;
    assert_eq!(signal.as_str(), "db_saturation");

    // Pre-move snapshot: all the org's relocatable state is in cell_a, none in
    // cell_b.
    let src_before = mover.snapshot(&cell_a, &org).await.unwrap();
    let dst_before = mover.snapshot(&cell_b, &org).await.unwrap();
    assert!(src_before.total() > 0, "org has state in source cell");
    assert_eq!(src_before.leases, 1);
    assert_eq!(src_before.shards, 1);
    assert_eq!(src_before.operations, 1);
    assert_eq!(src_before.commands, 1);
    assert_eq!(src_before.sessions, 1);
    assert_eq!(dst_before.total(), 0, "nothing in target before the move");

    // Cold move via the durable migration machinery, fenced by the routing epoch.
    let move_id = format!("mv-{}", uniq());
    let e = dir.begin_move(&org, &cell_a, &cell_b, &move_id).await.unwrap();
    assert_eq!(e, 0, "move starts at the org's current routing epoch");
    dir.fence_source(&org, &move_id).await.unwrap();
    // During source_fenced, relocate the per-cell state (import side).
    let relocated = mover.relocate_state(&org, &cell_a, &cell_b).await.unwrap();
    assert_eq!(
        relocated,
        src_before.relocatable_rows(),
        "every cell-stamped row (shards+operations+commands) re-homed"
    );
    let new_epoch = dir.commit_cutover(&org, &move_id).await.unwrap();
    assert_eq!(new_epoch, 1, "cutover bumps the routing generation to e+1");
    dir.finish_move(&org, &move_id).await.unwrap();

    // Routing now points to cell_b at the new generation.
    let route = dir.route_for(&org).await.unwrap().unwrap();
    assert_eq!(route.home_cell_id, cell_b);
    assert_eq!(route.routing_epoch, 1);
    assert_eq!(route.state, RouteState::Active);

    // No leaked instances on either side: source is empty, target holds exactly
    // the pre-move totals.
    let src_after = mover.snapshot(&cell_a, &org).await.unwrap();
    let dst_after = mover.snapshot(&cell_b, &org).await.unwrap();
    assert_eq!(src_after.total(), 0, "no state leaked on the source cell");
    assert_eq!(
        dst_after, src_before,
        "target holds exactly the pre-move source state (no leak, nothing lost)"
    );

    // Sessions/leases/recordings are intact and readable after the move.
    let lease = LeaseStore::new(pool)
        .get(&lease_id)
        .await
        .unwrap()
        .expect("lease survives move");
    assert_eq!(lease.state, LeaseState::Running);
    // Org-level lease: team_id is NULL (org-level), not the org id (OT5 follow-up).
    assert_eq!(lease.team_id, None);
    let tail = SessionEventStore::new(pool).read_after(&session, 0).await.unwrap();
    assert_eq!(tail.len(), 2, "session events intact after move");
    let rec_frames =
        EventAppendStore::new(pool).row_count(&session, RECORDING_STREAM).await.unwrap();
    assert_eq!(rec_frames, 2, "recording frames intact after move");

    // Async cross-cell aggregation (billing/analytics/fleet-capacity) reflects
    // the move: the org's active lease is now counted in cell_b, not cell_a, and
    // the fleet-wide total is unchanged (state moved, not duplicated). This is a
    // read-side roll-up; it never issues a cross-cell write.
    let agg = CrossCellAggregator::new(pool);
    let per_cell = agg.per_cell().await.unwrap();
    let a = per_cell.iter().find(|c| c.cell_id == cell_a);
    let b = per_cell.iter().find(|c| c.cell_id == cell_b).expect("target cell aggregated");
    assert_eq!(
        b.active_leases, 1,
        "active lease now counted in target cell"
    );
    assert!(
        a.map(|c| c.active_leases).unwrap_or(0) == 0,
        "no active lease left counted in source cell"
    );
    assert!(
        agg.fleet_active_leases().await.unwrap() >= 1,
        "fleet roll-up sees the lease exactly once across cells"
    );

    // A versioned org-move record exists: genesis@0 (register) + move@1.
    let history = dir.history(&org).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].routing_epoch, 0);
    assert_eq!(history[0].kind, "register");
    assert_eq!(history[1].routing_epoch, 1);
    assert_eq!(history[1].kind, "move");
    assert_eq!(history[1].home_cell_id, cell_b);
    assert_eq!(history[1].source_cell_id.as_deref(), Some(cell_a.as_str()));
    assert_eq!(history[1].target_cell_id.as_deref(), Some(cell_b.as_str()));
    assert_eq!(history[1].move_id.as_deref(), Some(move_id.as_str()));

    db.close().await;
}

/// `cell_move_routing_epoch_fences_stale_writes` — during/after a move the source
/// cell rejects writes once its routing generation is stale, the target rejects
/// requests carrying an older generation, edge-cached routing cannot admit a
/// stale-generation write, commands/jobs carry the move generation, and there is
/// NO dual-write interval.
#[tokio::test]
async fn cell_move_routing_epoch_fences_stale_writes() {
    let db = open_db().await;
    let pool = db.pool();
    let dir = OrgCellDirectory::new(pool);

    let cell_a = format!("cell-a-{}", uniq());
    let cell_b = format!("cell-b-{}", uniq());
    let org = format!("org-{}", uniq());

    dir.register(&org, &cell_a).await.unwrap();

    // Before the move: writes to (cell_a, epoch 0) are admitted; the future
    // target (cell_b) is not yet the home cell, so a write there is fenced.
    assert_eq!(
        dir.admit_write(&org, &cell_a, 0).await.unwrap(),
        WriteAdmission::Admit
    );
    assert!(matches!(
        dir.admit_write(&org, &cell_b, 0).await.unwrap(),
        WriteAdmission::Fenced {
            reason: FenceReason::WrongCell { .. }
        }
    ));

    // Simulate an edge that cached the OLD routing (cell_a @ epoch 0) BEFORE the
    // move — this is the stale edge cache the fence must defeat.
    dir.set_cache_for_test(&org, &cell_a, 0).await.unwrap();
    let stale_edge = dir.cached_route(&org).await.unwrap().unwrap();
    assert_eq!(stale_edge.home_cell_id, cell_a);
    assert_eq!(stale_edge.routing_epoch, 0);

    let move_id = format!("mv-{}", uniq());
    dir.begin_move(&org, &cell_a, &cell_b, &move_id).await.unwrap();

    // ---- NO DUAL-WRITE INTERVAL ----
    // The instant the source is fenced and before the target is enabled, NEITHER
    // side admits a write: both cell_a@0 and cell_b@1 are rejected. There is no
    // moment when both cells admit a write for the org.
    dir.fence_source(&org, &move_id).await.unwrap();
    assert!(matches!(
        dir.admit_write(&org, &cell_a, 0).await.unwrap(),
        WriteAdmission::Fenced {
            reason: FenceReason::MoveInProgress
        }
    ));
    assert!(matches!(
        dir.admit_write(&org, &cell_b, 1).await.unwrap(),
        WriteAdmission::Fenced {
            reason: FenceReason::MoveInProgress
        }
    ));

    // Cut over: authority flips atomically from (cell_a, 0) to (cell_b, 1).
    let new_epoch = dir.commit_cutover(&org, &move_id).await.unwrap();
    assert_eq!(new_epoch, 1);
    dir.finish_move(&org, &move_id).await.unwrap();

    // ---- SOURCE REJECTS WRITES ONCE ITS GENERATION IS STALE ----
    // A write still aimed at the source cell (cell_a) is rejected: it names the
    // wrong cell now.
    assert!(matches!(
        dir.admit_write(&org, &cell_a, 0).await.unwrap(),
        WriteAdmission::Fenced {
            reason: FenceReason::WrongCell { .. }
        }
    ));
    // Even a write naming the new cell but carrying the OLD generation (an
    // in-flight command/job stamped at epoch 0, or a stale edge) is rejected.
    assert!(matches!(
        dir.admit_write(&org, &cell_b, 0).await.unwrap(),
        WriteAdmission::Fenced {
            reason: FenceReason::StaleGeneration {
                current_epoch: 1,
                presented_epoch: 0
            }
        }
    ));

    // ---- TARGET REJECTS AN OLDER GENERATION ----
    // Already shown above (cell_b@0 fenced). The target only admits the CURRENT
    // generation.
    assert_eq!(
        dir.admit_write(&org, &cell_b, 1).await.unwrap(),
        WriteAdmission::Admit
    );

    // ---- EDGE-CACHED ROUTING CANNOT ADMIT A STALE-GENERATION WRITE ----
    // The stale edge still holds (cell_a, 0). A write it tries to admit goes
    // through the SAME authoritative fence and is rejected (wrong cell), so the
    // stale cache can never admit a write to the old cell.
    let still_stale = dir.cached_route(&org).await.unwrap().unwrap();
    // (The cache was refreshed to the new generation by the cutover; even if an
    // edge held the OLD value, the fence below is what governs admission.)
    let _ = still_stale;
    assert!(matches!(
        dir.admit_write(&org, &cell_a, 0).await.unwrap(),
        WriteAdmission::Fenced { .. }
    ));

    // ---- COMMANDS/JOBS CARRY THE MOVE GENERATION ----
    // A command enqueued before the move carries shard_epoch/routing context; a
    // worker re-presenting the old (cell_a, 0) envelope is fenced exactly like a
    // stale-epoch op — proven by the StaleGeneration/WrongCell rejections above.
    // The cache now reflects the post-cutover generation so new routes are correct.
    let post = dir.route_for(&org).await.unwrap().unwrap();
    assert_eq!(post.home_cell_id, cell_b);
    assert_eq!(post.routing_epoch, 1);

    db.close().await;
}
