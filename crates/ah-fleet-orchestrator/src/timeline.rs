// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Result timeline persistence for fleet orchestration sessions.
//!
//! The fleet orchestrator's `OrchestrationResult` and `FleetTestResult`
//! are returned to in-process callers, but the M28 REST API needs a
//! durable session-timeline that an HTTP handler can read off disk
//! without having to keep the orchestrator running. This module owns
//! that persistence: an append-only JSONL file with one event per line.
//!
//! # Wire format
//!
//! Each line is a JSON object matching [`TimelineEvent`]. The wire
//! format uses `#[serde(tag = "type", content = "data", rename_all = "kebab-case")]`
//! so the file can be tailed with `jq -c` and the JSON grammar matches
//! M22's RemoteExecEvent + M24's RemoteBuildEvent convention.
//!
//! # File layout
//!
//! ```text
//! <results_dir>/<session_id>/timeline.jsonl
//! <results_dir>/<session_id>/summary.json     (atomic write on finalize)
//! ```
//!
//! - `timeline.jsonl` is append-only — events arrive in wall-clock order
//!   as the orchestration progresses.
//! - `summary.json` is written exactly once at finalize and contains the
//!   serialized `FleetTestResult` (or whatever the session-level
//!   aggregate is); REST API consumers read it directly.
//!
//! # Concurrency
//!
//! [`TimelineWriter`] holds an internal `std::sync::Mutex<File>` so
//! `append()` is safe to call from multiple tokio tasks. The mutex is
//! held only for the duration of one `write_all` + `flush`, so
//! contention should be negligible for the event rate of a typical
//! orchestration (10s-1000s of events per session).

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::test_runner::HostTestResult;

/// One event in the session timeline.
///
/// The variant names mirror the M27 leader/followers, M22 remote-exec,
/// and M24 remote-build event vocabularies where they overlap, with
/// fleet-level additions (SessionStart, ShardStart, HostResult, etc.).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "kebab-case")]
pub enum TimelineEvent {
    /// Orchestration session has started.
    SessionStart {
        /// Stable session identifier (also the on-disk dir name).
        session_id: String,
        /// Fleet name from `FleetConfig::fleet.name`.
        fleet_name: String,
        /// Wall-clock start time.
        started_at: DateTime<Utc>,
        /// Number of hosts in scope for this session.
        host_count: usize,
        /// Optional leader name (None when fleet treats all hosts uniformly).
        leader: Option<String>,
    },
    /// A shard has been scheduled on a specific host.
    ///
    /// Emitted once per assignment when round-robin sharding is in use
    /// (see [`crate::sharding::round_robin_schedule`]).
    ShardScheduled {
        /// Host the shard was dispatched to.
        host_name: String,
        /// Command index in the original list.
        command_index: usize,
        /// The command string.
        command: String,
    },
    /// A shard has started executing on its assigned host.
    ShardStart {
        /// Host the shard runs on.
        host_name: String,
        /// Command index in the original list.
        command_index: usize,
        /// Wall-clock start time.
        started_at: DateTime<Utc>,
    },
    /// A shard has finished executing on its assigned host.
    ShardEnd {
        /// Host the shard ran on.
        host_name: String,
        /// Command index in the original list.
        command_index: usize,
        /// Exit code returned by the remote process.
        exit_code: i32,
        /// Duration in milliseconds.
        duration_ms: u64,
        /// Whether the exit code is 0.
        success: bool,
    },
    /// A per-host result is available (typically aggregated from one
    /// or more shards on that host).
    HostResult {
        /// Host name.
        host_name: String,
        /// Operating system tag.
        os: String,
        /// Aggregate exit code for this host (0 if all shards passed).
        exit_code: i32,
        /// Wall-clock duration for the host's queue in milliseconds.
        duration_ms: u64,
    },
    /// Orchestration session has completed.
    SessionEnd {
        /// Session identifier.
        session_id: String,
        /// Wall-clock end time.
        completed_at: DateTime<Utc>,
        /// Total wall-clock duration in milliseconds.
        total_duration_ms: u64,
        /// Number of hosts that succeeded.
        success_count: usize,
        /// Number of hosts that failed.
        failure_count: usize,
        /// Aggregate exit code for the session.
        aggregate_exit_code: i32,
    },
}

impl TimelineEvent {
    /// Convenience constructor for `HostResult` from a [`HostTestResult`].
    pub fn from_host_test_result(r: &HostTestResult) -> Self {
        let os = match r.os {
            ah_domain_types::OperatingSystem::Linux => "linux",
            ah_domain_types::OperatingSystem::Macos => "macos",
            ah_domain_types::OperatingSystem::Windows => "windows",
        };
        TimelineEvent::HostResult {
            host_name: r.hostname.clone(),
            os: os.to_string(),
            exit_code: r.exit_code,
            duration_ms: r.duration.as_millis() as u64,
        }
    }
}

/// Append-only writer for the session timeline.
///
/// The writer holds an open file descriptor and a mutex; create one
/// per orchestration session and drop it when the session ends (the
/// `File` flush is implicit via Drop).
pub struct TimelineWriter {
    path: PathBuf,
    file: Mutex<File>,
}

impl TimelineWriter {
    /// Create a new timeline writer, opening (and creating if needed)
    /// the file at `<session_dir>/timeline.jsonl`.
    ///
    /// The session directory itself must already exist; this matches
    /// the existing `run_tests` pattern of `create_dir_all(results_dir
    /// / <timestamp>)` before populating it.
    pub fn create(session_dir: &Path) -> std::io::Result<Self> {
        let path = session_dir.join("timeline.jsonl");
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        Ok(Self {
            path,
            file: Mutex::new(file),
        })
    }

    /// Append one event. Returns the byte count written.
    ///
    /// The format is one JSON object per line, terminated by `\n`. On
    /// serialization failure the call is a no-op + error.
    pub fn append(&self, event: &TimelineEvent) -> std::io::Result<usize> {
        let json =
            serde_json::to_string(event).map_err(|e| std::io::Error::other(e.to_string()))?;
        let mut file = self.file.lock().expect("timeline file mutex poisoned");
        let bytes = file.write(json.as_bytes())?;
        file.write_all(b"\n")?;
        file.flush()?;
        Ok(bytes + 1)
    }

    /// Path of the timeline file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// Read back a timeline from disk (typically from the M28 REST API).
///
/// Returns events in file order. Malformed lines are skipped with a
/// `tracing::warn!`; this matches the "best-effort observability" rule
/// from the campaign — a corrupted line shouldn't fail the read.
pub fn read_timeline(path: &Path) -> std::io::Result<Vec<TimelineEvent>> {
    let content = std::fs::read_to_string(path)?;
    let mut out = Vec::new();
    for (lineno, line) in content.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        match serde_json::from_str::<TimelineEvent>(line) {
            Ok(ev) => out.push(ev),
            Err(e) => {
                tracing::warn!(
                    "skipping malformed timeline line {} in {}: {}",
                    lineno + 1,
                    path.display(),
                    e
                );
            }
        }
    }
    Ok(out)
}

/// Write the per-session `summary.json` atomically.
///
/// The serialization is the caller's choice — pass an already-rendered
/// JSON string. Atomic = `<dir>/.summary.json.tmp` + `rename`.
pub fn write_summary(session_dir: &Path, summary_json: &str) -> std::io::Result<PathBuf> {
    let final_path = session_dir.join("summary.json");
    let tmp_path = session_dir.join(".summary.json.tmp");
    std::fs::write(&tmp_path, summary_json)?;
    std::fs::rename(&tmp_path, &final_path)?;
    Ok(final_path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_domain_types::OperatingSystem;
    use std::time::Duration;
    use tempfile::TempDir;

    #[test]
    fn test_event_kebab_case_wire_format() {
        let ev = TimelineEvent::SessionStart {
            session_id: "s1".to_string(),
            fleet_name: "f".to_string(),
            started_at: Utc::now(),
            host_count: 3,
            leader: Some("leader-vm".to_string()),
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"type\":\"session-start\""));
        assert!(json.contains("\"session_id\":\"s1\""));
    }

    #[test]
    fn test_event_round_trip_all_variants() {
        let cases = vec![
            TimelineEvent::SessionStart {
                session_id: "s1".to_string(),
                fleet_name: "f".to_string(),
                started_at: Utc::now(),
                host_count: 1,
                leader: None,
            },
            TimelineEvent::ShardScheduled {
                host_name: "h".to_string(),
                command_index: 0,
                command: "x".to_string(),
            },
            TimelineEvent::ShardStart {
                host_name: "h".to_string(),
                command_index: 0,
                started_at: Utc::now(),
            },
            TimelineEvent::ShardEnd {
                host_name: "h".to_string(),
                command_index: 0,
                exit_code: 0,
                duration_ms: 42,
                success: true,
            },
            TimelineEvent::HostResult {
                host_name: "h".to_string(),
                os: "linux".to_string(),
                exit_code: 0,
                duration_ms: 100,
            },
            TimelineEvent::SessionEnd {
                session_id: "s1".to_string(),
                completed_at: Utc::now(),
                total_duration_ms: 200,
                success_count: 1,
                failure_count: 0,
                aggregate_exit_code: 0,
            },
        ];
        for ev in cases {
            let json = serde_json::to_string(&ev).unwrap();
            let parsed: TimelineEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(ev, parsed);
        }
    }

    #[test]
    fn test_writer_creates_jsonl_file() {
        let dir = TempDir::new().unwrap();
        let w = TimelineWriter::create(dir.path()).unwrap();
        assert!(dir.path().join("timeline.jsonl").exists());
        assert_eq!(w.path(), dir.path().join("timeline.jsonl"));
    }

    #[test]
    fn test_writer_append_writes_one_line_per_event() {
        let dir = TempDir::new().unwrap();
        let w = TimelineWriter::create(dir.path()).unwrap();
        let ev1 = TimelineEvent::ShardScheduled {
            host_name: "h".to_string(),
            command_index: 0,
            command: "x".to_string(),
        };
        let ev2 = TimelineEvent::ShardEnd {
            host_name: "h".to_string(),
            command_index: 0,
            exit_code: 0,
            duration_ms: 1,
            success: true,
        };
        w.append(&ev1).unwrap();
        w.append(&ev2).unwrap();

        let content = std::fs::read_to_string(w.path()).unwrap();
        assert_eq!(content.lines().count(), 2);
        assert!(content.lines().all(|l| serde_json::from_str::<TimelineEvent>(l).is_ok()));
    }

    #[test]
    fn test_read_timeline_round_trips() {
        let dir = TempDir::new().unwrap();
        let w = TimelineWriter::create(dir.path()).unwrap();
        let evs = vec![
            TimelineEvent::SessionStart {
                session_id: "s".to_string(),
                fleet_name: "f".to_string(),
                started_at: Utc::now(),
                host_count: 1,
                leader: None,
            },
            TimelineEvent::SessionEnd {
                session_id: "s".to_string(),
                completed_at: Utc::now(),
                total_duration_ms: 0,
                success_count: 0,
                failure_count: 0,
                aggregate_exit_code: 0,
            },
        ];
        for ev in &evs {
            w.append(ev).unwrap();
        }

        let read = read_timeline(w.path()).unwrap();
        assert_eq!(read.len(), 2);
        assert!(matches!(read[0], TimelineEvent::SessionStart { .. }));
        assert!(matches!(read[1], TimelineEvent::SessionEnd { .. }));
    }

    #[test]
    fn test_read_timeline_skips_malformed_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("timeline.jsonl");
        std::fs::write(
            &path,
            r#"{"type":"session-start","data":{"session_id":"s","fleet_name":"f","started_at":"2025-01-01T00:00:00Z","host_count":1,"leader":null}}
not valid json
{"garbage":true}
"#,
        )
        .unwrap();
        let read = read_timeline(&path).unwrap();
        // Only the well-formed line survives.
        assert_eq!(read.len(), 1);
    }

    #[test]
    fn test_write_summary_atomic() {
        let dir = TempDir::new().unwrap();
        let path = write_summary(dir.path(), r#"{"x":1}"#).unwrap();
        assert!(path.exists());
        assert_eq!(path, dir.path().join("summary.json"));
        // The .tmp file should be gone after rename.
        assert!(!dir.path().join(".summary.json.tmp").exists());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), r#"{"x":1}"#);
    }

    #[test]
    fn test_from_host_test_result_translates_os() {
        let r = HostTestResult::new(
            "h",
            OperatingSystem::Macos,
            0,
            Duration::from_millis(7),
            Utc::now(),
        );
        match TimelineEvent::from_host_test_result(&r) {
            TimelineEvent::HostResult { os, .. } => assert_eq!(os, "macos"),
            _ => panic!("unexpected"),
        }
    }

    #[tokio::test]
    async fn test_writer_concurrent_appends_dont_interleave() {
        // Sanity check: parallel appends from multiple tasks each
        // produce one valid JSON line.
        let dir = TempDir::new().unwrap();
        let w = std::sync::Arc::new(TimelineWriter::create(dir.path()).unwrap());

        let mut handles = Vec::new();
        for i in 0..20 {
            let w = w.clone();
            handles.push(tokio::spawn(async move {
                let ev = TimelineEvent::ShardScheduled {
                    host_name: format!("h{i}"),
                    command_index: i,
                    command: format!("c{i}"),
                };
                w.append(&ev).unwrap();
            }));
        }
        for h in handles {
            h.await.unwrap();
        }

        let read = read_timeline(w.path()).unwrap();
        assert_eq!(read.len(), 20);
    }
}
