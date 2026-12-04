// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The routing crate's two background polls log no SQL statements.
//!
//! The daemon runs, for its lifetime, the foreign-queue-write watch
//! (`ForeignQueueWrites::watch`: `PRAGMA data_version` once a second) and
//! the escalation sweep (`Escalator::spawn`: `NotificationStore::due_escalations`
//! twice a second). Both used connections with sqlx's default statement
//! logging, so an idle hub logged several statements a second at DEBUG, and a
//! test that waits for a quiet statement log never saw one. Both now poll on
//! connections opened with statement logging disabled, as the startup facts'
//! watcher does (`crates/ah-rest-server/src/wait_facts_watch.rs`).
//!
//! The statements are counted as the database driver logs them, from sqlx's
//! `tracing` events (target `sqlx::query`), as
//! `crates/ah-rest-server/tests/inbox_read_independent_of_history.rs` counts
//! them. The control is an ordinary store read of the same table on the same
//! database, which must still be logged: the store's own statements keep
//! their logging, only the polls lose it.
//!
//! # Mocks
//!
//! None: a real SQLite file opened by the production `open_at_url`, the
//! production watch loop and the production sweep query.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use ah_notification_routing::NotificationStore;
use ah_notification_routing::queue_signal::{ForeignQueueWrites, QueueSignals};
use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

/// Every statement sqlx logged, lowercased with whitespace collapsed.
#[derive(Clone, Default)]
struct Statements(Arc<Mutex<Vec<String>>>);

impl Statements {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.0.lock().expect("statements"))
    }
}

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if matches!(field.name(), "summary" | "db.statement") {
            self.0.push(' ');
            self.0.push_str(value);
        }
    }

    fn record_debug(&mut self, _field: &tracing::field::Field, _value: &dyn std::fmt::Debug) {}
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut text = StatementText(String::new());
        event.record(&mut text);
        let normalized = text.0.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
        self.0.lock().expect("statements").push(normalized);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_foreign_write_watch_and_the_escalation_sweep_log_no_statements() {
    let statements = Statements::default();
    // Global: SQLite statements are logged on sqlx's worker threads. This
    // binary holds this one test.
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(
            statements.clone().with_filter(
                tracing_subscriber::filter::Targets::new()
                    .with_target("sqlx::query", tracing::Level::TRACE),
            ),
        ),
    )
    .expect("the only subscriber");

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("notifications.sqlite");
    let store = NotificationStore::open_at_url(&path.to_string_lossy())
        .await
        .expect("open the store");
    statements.take();

    // Control: the store's own read of the escalation table is logged.
    store
        .get_escalation("org", uuid::Uuid::now_v7())
        .await
        .expect("read an escalation");
    let control = statements.take();
    assert!(
        control.iter().any(|s| s.contains("notification_escalations")),
        "an ordinary store statement must still be logged, or this test proves nothing: {control:?}"
    );

    // The escalation sweep's query, a few times.
    for _ in 0..3 {
        store.due_escalations(chrono::Utc::now()).await.expect("the sweep's query");
    }
    // The foreign-write watch, for several ticks.
    let watch = tokio::spawn(async move {
        ForeignQueueWrites::watch(
            store.pool().clone(),
            QueueSignals::global(),
            Duration::from_millis(20),
        )
        .await;
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    watch.abort();

    let polled = statements.take();
    let logged: Vec<&String> = polled
        .iter()
        .filter(|s| {
            s.contains("data_version") || s.contains("from notification_escalations where deadline")
        })
        .collect();
    assert!(
        logged.is_empty(),
        "the polls logged their statements: {logged:?}"
    );
}
