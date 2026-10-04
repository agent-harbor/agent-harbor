// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared scaffolding for the agent-session-queue integration tests.
//!
//! Two responsibilities:
//!
//!   * the repository's test-output convention (each test writes a unique
//!     log file; on success nothing is printed, on failure the path and
//!     size are, so a failing run does not blow an AI reviewer's context);
//!   * a real, migrated SQLite file behind an [`AgentEventQueue`], because
//!     the property the queue exists to provide — "a reader attaching after
//!     an event was produced still sees it" — is a *persistence* property
//!     and an in-memory double would make every test on it vacuous.

#![allow(dead_code)]

use ah_notification_routing::{
    AdmissionAllowlist, AgentEventQueue, EventKind, EventSeverity, NewEvent, NotificationStore,
};
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

pub struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    pub fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join("ah-notification-routing-test-logs");
        std::fs::create_dir_all(&dir).expect("create agent queue test log directory");
        let path = dir.join(format!("{name}-{}.log", uuid::Uuid::new_v4()));
        let file = File::create(&path).expect("create agent queue test log");
        Self { path, file }
    }

    pub fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write agent queue test log");
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({} bytes)",
                self.path.display(),
                size
            );
        }
    }
}

/// A migrated SQLite file plus a queue over it.
pub struct QueueHarness {
    pub queue: AgentEventQueue,
    pub store: NotificationStore,
    directory: tempfile::TempDir,
}

impl QueueHarness {
    /// Open a fresh database and wrap it in a queue admitting exactly the
    /// kinds in `allowlist`.
    pub async fn with_allowlist(allowlist: AdmissionAllowlist) -> Self {
        let directory = tempfile::tempdir().expect("create agent queue tempdir");
        let store = open_store(&directory.path().join("notifications.sqlite")).await;
        let queue = AgentEventQueue::new(store.pool().clone(), allowlist);
        Self {
            queue,
            store,
            directory,
        }
    }

    /// Open a database admitting nothing — the default-deny ground state.
    pub async fn default_deny() -> Self {
        Self::with_allowlist(AdmissionAllowlist::new()).await
    }

    /// The database file backing this harness.
    pub fn database_path(&self) -> PathBuf {
        self.directory.path().join("notifications.sqlite")
    }

    /// A **separate** queue handle, with its own pool, over the same file.
    ///
    /// This is how the tests model "a reader that attaches after the events
    /// were produced": same rows, a connection that did not exist while
    /// they were appended.
    ///
    /// The reader does not re-run migrations — a second migrator racing the
    /// first for the `journal_mode` write lock is a property of the test
    /// harness, not of the queue, and a reader is not a schema owner anyway.
    pub async fn attach_new_reader(&self, allowlist: AdmissionAllowlist) -> AgentEventQueue {
        AgentEventQueue::new(open_reader_pool(&self.database_path()).await, allowlist)
    }
}

async fn open_store(path: &Path) -> NotificationStore {
    NotificationStore::open_at_url(&format!("sqlite:{}", path.display()))
        .await
        .expect("open + migrate the notification database")
}

async fn open_reader_pool(path: &Path) -> sqlx::SqlitePool {
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .busy_timeout(std::time::Duration::from_secs(5));
    sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .expect("open a reader pool over the notification database")
}

/// The kind the tests append, registered in class 2.
pub fn kind(raw: &str) -> EventKind {
    EventKind::new(raw).expect("valid event kind")
}

/// A substrate event with `summary`, and no correlation key.
pub fn event(raw_kind: &str, summary: &str) -> NewEvent {
    NewEvent::substrate(
        kind(raw_kind),
        EventSeverity::Info,
        "executor:builder-02",
        summary,
    )
}
