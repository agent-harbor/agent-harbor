// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's startup reconciliation logs each persisted session it marks
//! stopped (`specs/Auto-Daemonization.md` § AHR streaming upstream, "Logged
//! events"), besides the count.
//!
//! The test captures its own thread's tracing output (a current-thread
//! runtime), writes it to a log file, and prints the path and size only on
//! failure.

use std::io::Write as _;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use super::mark_stale_persisted_running_sessions_interrupted;

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("captured logs").extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

struct TestLog {
    path: PathBuf,
    captured: Captured,
}

impl TestLog {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.captured.0.lock().expect("captured logs")).into_owned()
    }
}

impl Drop for TestLog {
    fn drop(&mut self) {
        let _ = std::fs::write(&self.path, self.text());
        if std::thread::panicking() {
            let size = std::fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
            let _ = writeln!(
                std::io::stderr().lock(),
                "test log: {} ({size} bytes)",
                self.path.display()
            );
        }
    }
}

/// Two `running` rows and a `completed` one: one INFO line per row it stops,
/// naming the session, and none for the row it leaves alone.
#[tokio::test(flavor = "current_thread")]
async fn the_startup_pass_logs_each_persisted_session_it_stops() {
    let log = TestLog {
        path: std::env::temp_dir().join(format!(
            "ah-cli-daemon-reconciliation-logging-{}.log",
            std::process::id()
        )),
        captured: Captured::default(),
    };
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.captured.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);

    let db = ah_local_db::Database::open_in_memory().await.expect("open the database");
    let tenant = ah_local_db::TenantContext::default();
    let org_id = tenant.org_id().as_str().to_string();
    for id in ["sess-stale-a", "sess-stale-b", "sess-done"] {
        ah_local_db::test_insert_minimal_session_row(db.pool(), id, &org_id)
            .await
            .expect("insert a session row");
    }
    let store = ah_local_db::SessionStore::new(db.pool(), &tenant);
    store
        .update_status("sess-done", "completed", Some("2026-11-01T00:00:00Z"))
        .await
        .expect("end one session");

    let stopped = mark_stale_persisted_running_sessions_interrupted(
        db.pool(),
        &tenant,
        None,
        &std::collections::HashSet::new(),
        // The reconciliation begins after the rows started (they start now):
        // a row started after it began is left running (G7).
        &chrono::Utc::now().to_rfc3339(),
    )
    .await
    .expect("mark the stale sessions stopped");
    assert_eq!(stopped.interrupted.len(), 2);

    let text = log.text();
    let lines: Vec<&str> = text
        .lines()
        .filter(|line| {
            line.contains(" INFO ")
                && line.contains("event=\"daemon_startup_session_marked_stale\"")
                && line.contains("pass=\"persisted_rows\"")
                && line.contains("reason=")
        })
        .collect();
    assert_eq!(lines.len(), 2, "one line per stopped session: {lines:?}");
    for id in ["sess-stale-a", "sess-stale-b"] {
        assert!(
            lines.iter().any(|line| line.contains(&format!("session_id={id}"))),
            "{id} is named: {lines:?}"
        );
    }
    assert!(
        !text.contains("sess-done"),
        "an ended session is not touched"
    );
}

/// `daemon_started` (specs/Fleet-Observability.md § 3.2) is logged once with
/// what an operator needs to tell daemons apart: the version, the commit, the
/// executable, the pid and its parent, the log file, and whether this is the
/// machine's primary daemon. A value the build or the platform does not know
/// is logged as `not reported`.
#[test]
fn daemon_started_names_the_build_the_process_and_its_log() {
    let log = TestLog {
        path: std::env::temp_dir().join(format!(
            "ah-cli-daemon-started-logging-{}.log",
            std::process::id()
        )),
        captured: Captured::default(),
    };
    let subscriber = tracing_subscriber::fmt()
        .with_writer(log.captured.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .finish();
    let pid_file = ah_server::pidfile::DaemonPidFile {
        pid: 4242,
        version: "0.6.17".to_string(),
        started_at: "2026-11-07T00:00:00Z".to_string(),
        control_sock: PathBuf::from("/run/ah/control.sock"),
        commit: Some("abc1234".to_string()),
        ..Default::default()
    };
    tracing::subscriber::with_default(subscriber, || {
        super::log_daemon_started(&pid_file, true);
    });

    let text = log.text();
    let started: Vec<&str> = text
        .lines()
        .filter(|line| {
            line.contains("event=\"daemon_started\"") || line.contains("event=daemon_started")
        })
        .collect();
    assert_eq!(started.len(), 1, "logged once: {text}");
    let line = started[0];
    assert!(line.contains(" INFO "), "{line}");
    for field in [
        "version=0.6.17",
        "commit=abc1234",
        "pid=4242",
        "parent_pid=",
        "exe=",
        "log_file=not reported",
        "isolated=true",
    ] {
        assert!(line.contains(field), "{field} missing: {line}");
    }
}
