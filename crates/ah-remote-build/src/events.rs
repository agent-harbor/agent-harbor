// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured progress events for remote build/test invocations.
//!
//! This module mirrors the convention established in M22 by `ah-remote-exec`'s
//! `events.rs` module: a serde-tagged enum delivered over a
//! `tokio::sync::mpsc::Sender` channel, with best-effort
//! `try_send` semantics so observability NEVER alters command timing.
//!
//! # Event grammar
//!
//! For each `build()` or `test()` invocation, events arrive in this order:
//!
//! ```text
//! BuildStart { host, os, command, kind }
//! SyncFlushStart { host }            (only if Mutagen flush runs)
//! SyncFlushEnd   { host, duration_ms }
//! BuildOutputLine { host, stream: stdout|stderr, line }   (zero or more)
//! BuildEnd  { host, exit_code, duration_ms, success }
//! ```
//!
//! The wire format uses `#[serde(tag = "type", content = "data", rename_all = "kebab-case")]`
//! so JSON output is one `{"type":"…","data":{…}}` object per event — consistent
//! with `ah_remote_exec::events::RemoteExecEvent`.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::Sender;

/// Kind of remote operation an event refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BuildKind {
    /// `cargo build` (or per-OS profile equivalent).
    Build,
    /// `cargo test` (or per-OS profile equivalent), possibly filtered.
    Test,
}

/// Output stream a `BuildOutputLine` came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum OutputStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// Structured progress event for a remote build / test invocation.
///
/// Designed for harness / UI consumption; emitted via
/// `tokio::sync::mpsc::Sender` per the EXECUTION POLICY rule 6 of the
/// Multi-OS-VM-Automation Campaign.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "kebab-case")]
pub enum RemoteBuildEvent {
    /// Build/test invocation has started.
    BuildStart {
        /// Remote host identifier (typically `user@host`).
        host: String,
        /// Operating system tag of the remote.
        os: String,
        /// Fully rendered command line that will be executed.
        command: String,
        /// Operation kind (build vs test).
        kind: BuildKind,
    },
    /// Mutagen flush is about to run.
    SyncFlushStart {
        /// Remote host identifier.
        host: String,
    },
    /// Mutagen flush completed.
    SyncFlushEnd {
        /// Remote host identifier.
        host: String,
        /// Wall-clock duration of the flush in milliseconds.
        duration_ms: u64,
    },
    /// A single output line from the remote process.
    BuildOutputLine {
        /// Remote host identifier.
        host: String,
        /// Source stream (stdout / stderr).
        stream: OutputStream,
        /// Line content (with the trailing newline stripped).
        line: String,
    },
    /// Build/test invocation finished.
    BuildEnd {
        /// Remote host identifier.
        host: String,
        /// Exit code returned by the remote process.
        exit_code: i32,
        /// Wall-clock duration of the command execution in milliseconds.
        duration_ms: u64,
        /// Whether the exit code is 0.
        success: bool,
    },
}

/// Channel sender alias used by `RemoteBuild` to publish events.
pub type RemoteBuildEventSender = Sender<RemoteBuildEvent>;

/// Best-effort emit of a build event over an optional sender.
///
/// - `None`: no-op.
/// - Channel full or closed: drop with a `tracing::debug!` (matches the
///   M22 `events::emit` contract — observability MUST NOT alter command
///   timing).
pub fn emit(tx: Option<&RemoteBuildEventSender>, event: RemoteBuildEvent) {
    if let Some(tx) = tx {
        if let Err(e) = tx.try_send(event) {
            tracing::debug!("dropping remote-build event: {e}");
        }
    }
}

/// Convenience helper for `SyncFlushEnd` events from a `Duration`.
pub fn sync_flush_end_event(host: impl Into<String>, duration: Duration) -> RemoteBuildEvent {
    RemoteBuildEvent::SyncFlushEnd {
        host: host.into(),
        duration_ms: duration.as_millis() as u64,
    }
}

/// Convenience helper for `BuildEnd` events from an exit code + duration.
pub fn build_end_event(
    host: impl Into<String>,
    exit_code: i32,
    duration: Duration,
) -> RemoteBuildEvent {
    RemoteBuildEvent::BuildEnd {
        host: host.into(),
        exit_code,
        duration_ms: duration.as_millis() as u64,
        success: exit_code == 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::sync::mpsc;

    #[test]
    fn test_event_kebab_case_tag_and_content() {
        let ev = RemoteBuildEvent::BuildStart {
            host: "user@vm".to_string(),
            os: "linux".to_string(),
            command: "cargo build".to_string(),
            kind: BuildKind::Build,
        };
        let json = serde_json::to_string(&ev).unwrap();
        assert!(json.contains("\"type\":\"build-start\""));
        assert!(json.contains("\"kind\":\"build\""));
        assert!(json.contains("\"host\":\"user@vm\""));
    }

    #[test]
    fn test_event_roundtrip_all_variants() {
        let cases = vec![
            RemoteBuildEvent::BuildStart {
                host: "h".to_string(),
                os: "macos".to_string(),
                command: "c".to_string(),
                kind: BuildKind::Test,
            },
            RemoteBuildEvent::SyncFlushStart {
                host: "h".to_string(),
            },
            RemoteBuildEvent::SyncFlushEnd {
                host: "h".to_string(),
                duration_ms: 42,
            },
            RemoteBuildEvent::BuildOutputLine {
                host: "h".to_string(),
                stream: OutputStream::Stderr,
                line: "warn: x".to_string(),
            },
            RemoteBuildEvent::BuildEnd {
                host: "h".to_string(),
                exit_code: 1,
                duration_ms: 100,
                success: false,
            },
        ];
        for ev in cases {
            let json = serde_json::to_string(&ev).unwrap();
            let parsed: RemoteBuildEvent = serde_json::from_str(&json).unwrap();
            assert_eq!(ev, parsed);
        }
    }

    #[tokio::test]
    async fn test_emit_drops_on_full_channel_without_blocking() {
        let (tx, mut rx) = mpsc::channel::<RemoteBuildEvent>(1);
        // Fill the channel.
        tx.try_send(RemoteBuildEvent::SyncFlushStart {
            host: "h".to_string(),
        })
        .unwrap();
        // Should NOT block; the event is dropped silently.
        let start = std::time::Instant::now();
        emit(
            Some(&tx),
            RemoteBuildEvent::SyncFlushStart {
                host: "h".to_string(),
            },
        );
        assert!(start.elapsed() < std::time::Duration::from_millis(50));
        // First event is still buffered.
        assert!(rx.recv().await.is_some());
    }

    #[tokio::test]
    async fn test_emit_with_none_is_noop() {
        emit(
            None,
            RemoteBuildEvent::SyncFlushStart {
                host: "h".to_string(),
            },
        );
    }

    #[test]
    fn test_helper_constructors() {
        let end = build_end_event("h", 0, Duration::from_millis(123));
        match end {
            RemoteBuildEvent::BuildEnd {
                exit_code,
                duration_ms,
                success,
                ..
            } => {
                assert_eq!(exit_code, 0);
                assert_eq!(duration_ms, 123);
                assert!(success);
            }
            _ => panic!("unexpected variant"),
        }

        let flush = sync_flush_end_event("h", Duration::from_millis(50));
        match flush {
            RemoteBuildEvent::SyncFlushEnd { duration_ms, .. } => {
                assert_eq!(duration_ms, 50);
            }
            _ => panic!("unexpected variant"),
        }
    }
}
