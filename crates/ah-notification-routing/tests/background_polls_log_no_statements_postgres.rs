// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The background polls of a hub whose notification store is in PostgreSQL
//! log no SQL statements: the sibling of `background_polls_log_no_statements.rs`
//! for the single-owner PostgreSQL mode (FHA-M4).
//!
//! In that mode the foreign-queue-write watch (`ForeignQueueWrites::watch`)
//! reads the queue table's `seq` identity once a second, on a one-connection
//! pool opened from the PostgreSQL pool's connect options with statement
//! logging disabled, as the escalation sweep's `poll_pool` is for the inbox.
//! Logged, it would put a statement in the hub's log every second for its
//! lifetime, and keep a test that waits for a quiet statement log from ever
//! seeing one.
//!
//! The control is the same as in the SQLite test: an ordinary store read of
//! the same table on the same database must still be logged, so the test
//! proves the polls lost their logging rather than that nothing was captured.
//!
//! # Mocks
//!
//! None: a real PostgreSQL (`DATABASE_URL`, the throwaway cluster
//! `scripts/with-ephemeral-postgres.sh` starts; the test refuses to pass
//! without it), the production `open_postgres_hub`, watch loop and sweep query.

use std::time::Duration;

use ah_notification_routing::queue_signal::{ForeignQueueWrites, QueueSignals};
use ah_notification_routing::{
    AdmissionAllowlist, AdmissionClass, AgentEventQueue, NO_EVENT_SEEN, NotificationStore,
};

#[path = "support/agent_queue_harness.rs"]
mod harness;
#[path = "support/ephemeral_postgres.rs"]
mod pg;
#[path = "support/statement_log.rs"]
mod statement_log;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_postgres_hubs_watch_and_sweep_log_no_statements() {
    // Global: statements are logged on the drivers' tasks. This binary holds
    // this one test.
    let statements = statement_log::capture();
    let url = pg::fresh_database("nrquiet").await;
    let store = NotificationStore::open_postgres_hub(&url).await.expect("open the hub's store");
    let mut allowlist = AdmissionAllowlist::new();
    allowlist.register(
        harness::kind("session.finished"),
        AdmissionClass::SpawnedSessionProgress,
    );
    let queue = AgentEventQueue::new(store.queue_pool(), allowlist);
    statements.take();

    // Control: the store's own reads of the queue table and of the escalation
    // table are logged.
    queue
        .read_from("org", "ses_quiet", NO_EVENT_SEEN)
        .await
        .expect("read the queue");
    store
        .get_escalation("org", uuid::Uuid::now_v7())
        .await
        .expect("read an escalation");
    let control = statements.take();
    assert!(
        control.iter().any(|s| s.contains("from agent_session_events"))
            && control.iter().any(|s| s.contains("notification_escalations")),
        "ordinary store statements must still be logged, or this test proves nothing: \
         {control:?}"
    );

    // The escalation sweep's query, a few times.
    for _ in 0..3 {
        store.due_escalations(chrono::Utc::now()).await.expect("the sweep's query");
    }
    // The foreign-write watch, for several ticks, with a row written while it
    // runs so its range read has something to find.
    let watched = store.queue_pool();
    let watch = tokio::spawn(async move {
        ForeignQueueWrites::watch(watched, QueueSignals::global(), Duration::from_millis(20)).await;
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    queue
        .append(
            "org",
            "ses_quiet",
            harness::event("session.finished", "done"),
        )
        .await
        .expect("append");
    tokio::time::sleep(Duration::from_millis(300)).await;
    watch.abort();

    let polled = statements.take();
    assert!(
        polled.iter().any(|s| s.contains("insert into agent_session_events")),
        "the append itself is an ordinary store statement and is logged: {polled:?}"
    );
    let logged: Vec<&String> = polled
        .iter()
        .filter(|s| {
            s.contains("max(seq)")
                || s.contains("where seq >")
                || s.contains("from notification_escalations where deadline")
        })
        .collect();
    assert!(
        logged.is_empty(),
        "the polls logged their statements: {logged:?}"
    );
}
