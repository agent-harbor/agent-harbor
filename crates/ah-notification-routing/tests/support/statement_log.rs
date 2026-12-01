// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The SQL statements sqlx logs, captured from its `tracing` events (target
//! `sqlx::query`), for the tests that assert a background poll logs none
//! (`background_polls_log_no_statements*.rs`).

use std::sync::{Arc, Mutex};

use tracing_subscriber::Layer as _;
use tracing_subscriber::layer::SubscriberExt as _;

/// Every statement sqlx logged, lowercased with whitespace collapsed.
#[derive(Clone, Default)]
pub struct Statements(Arc<Mutex<Vec<String>>>);

impl Statements {
    pub fn take(&self) -> Vec<String> {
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

/// Install `Statements` as the process's global subscriber, for `sqlx::query`
/// alone. Global, because statements are logged on the drivers' worker
/// threads; each test binary that uses it holds one test.
pub fn capture() -> Statements {
    let statements = Statements::default();
    tracing::subscriber::set_global_default(
        tracing_subscriber::registry().with(
            statements.clone().with_filter(
                tracing_subscriber::filter::Targets::new()
                    .with_target("sqlx::query", tracing::Level::TRACE),
            ),
        ),
    )
    .expect("the only subscriber");
    statements
}
