// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Structured progress events for `RemoteExecutor::exec_with_options`.
//!
//! When a caller supplies a `tokio::sync::mpsc::Sender<RemoteExecEvent>`
//! in [`ExecOptions::event_tx`](crate::ExecOptions::event_tx), the SSH
//! executor emits a documented sequence of events covering the
//! connection lifecycle and the per-command streams. Harness consumers
//! (e.g. the AH UI's live-exec view or a CI log streamer) subscribe to
//! the channel and render incremental progress without having to poll
//! the underlying `tokio::process::Child`.
//!
//! # Event order
//!
//! For a single `exec_with_options` call with a fresh connection:
//!
//! ```text
//! ConnectStart { host, port, username }
//! ConnectOk    { host, control_master: bool }
//! CommandStart { command }
//! CommandStdout { line: "..." }     (zero or more)
//! CommandStderr { line: "..." }     (zero or more, interleaved)
//! CommandEnd   { exit_code, duration }
//! ConnectClose { reason }           (only when ControlMaster is torn down)
//! ```
//!
//! For a ControlMaster-multiplexed connection the `ConnectStart` /
//! `ConnectOk` pair is emitted once (per executor) and subsequent
//! `exec_with_options` calls emit only the `Command*` events.
//!
//! # Serialisation
//!
//! Every variant is `Serialize` + `Deserialize` (serde, JSON-friendly
//! with adjacently-tagged enum representation). This matches the
//! `ah-vm-provision` step-event convention and lets the CLI binary
//! emit `--json` line-delimited events for shell pipelines without
//! any extra plumbing.
//!
//! # Backpressure
//!
//! The channel is `mpsc::Sender::try_send` semantics: events are
//! best-effort. If the consumer is slow and the channel fills, the
//! event is dropped (with a `tracing::debug!`) rather than blocking
//! the command. This matches the "observability MUST NOT alter
//! command timing" invariant from
//! `specs/Public/Existing-VM-Fleet-Setup.md` §3.

use serde::{Deserialize, Serialize};
use std::time::Duration;
use tokio::sync::mpsc;
use tracing::debug;

/// A single progress event emitted during a `exec_with_options` call.
///
/// The enum is `#[serde(tag = "type", content = "data")]` so a JSON
/// stream looks like:
///
/// ```json
/// {"type":"connect-start","data":{"host":"vm","port":22,"username":"agent"}}
/// {"type":"command-start","data":{"command":"uname -a"}}
/// {"type":"command-stdout","data":{"line":"Linux vm 6.8.0 ..."}}
/// {"type":"command-end","data":{"exit_code":0,"duration_ms":42}}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "kebab-case")]
pub enum RemoteExecEvent {
    /// SSH connection attempt started.
    ConnectStart {
        /// Remote host (hostname or IP).
        host: String,
        /// SSH port.
        port: u16,
        /// SSH username.
        username: String,
    },

    /// SSH connection established successfully.
    ///
    /// For ControlMaster-multiplexed connections, this fires once when
    /// the master socket comes up; subsequent commands reuse it
    /// without re-emitting `ConnectStart` / `ConnectOk`.
    ConnectOk {
        /// Remote host.
        host: String,
        /// Whether the connection was multiplexed through a
        /// previously-established ControlMaster.
        control_master: bool,
    },

    /// Command execution started on the remote host.
    CommandStart {
        /// The command string (already wrapped for the target OS).
        command: String,
    },

    /// A line of stdout from the running command.
    ///
    /// Lines are delivered with their trailing `\n` stripped. UTF-8
    /// is enforced via `String::from_utf8_lossy` on the wire.
    CommandStdout {
        /// A single line of stdout output.
        line: String,
    },

    /// A line of stderr from the running command.
    CommandStderr {
        /// A single line of stderr output.
        line: String,
    },

    /// Command finished (whether successfully or with a non-zero
    /// exit code). Timeouts and SSH-level errors emit `CommandEnd`
    /// with `exit_code = -1` and the appropriate `RemoteExecError`
    /// is returned from the call.
    CommandEnd {
        /// Exit code (-1 indicates abnormal termination — timeout,
        /// killed, or SSH transport failure).
        exit_code: i32,
        /// Wall-clock duration in milliseconds.
        duration_ms: u64,
    },

    /// SSH connection closed (only fires when ControlMaster is
    /// explicitly stopped — for transient connections the close
    /// happens after `CommandEnd` implicitly).
    ConnectClose {
        /// Remote host.
        host: String,
        /// Why the connection was closed (e.g. "ControlMaster stop").
        reason: String,
    },
}

impl RemoteExecEvent {
    /// Convenience: build a `CommandEnd` from a `Duration`.
    pub fn command_end(exit_code: i32, duration: Duration) -> Self {
        Self::CommandEnd {
            exit_code,
            duration_ms: duration.as_millis() as u64,
        }
    }
}

/// Best-effort send to the optional event channel.
///
/// If the channel is closed (consumer dropped) or full (consumer too
/// slow), the event is dropped silently with a `debug!` log. This
/// keeps observability strictly non-blocking — the spec's invariant
/// that progress reporting MUST NOT alter command timing.
pub(crate) fn emit(tx: &Option<mpsc::Sender<RemoteExecEvent>>, event: RemoteExecEvent) {
    if let Some(tx) = tx {
        match tx.try_send(event) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(dropped)) => {
                debug!("event channel full, dropping: {:?}", dropped);
            }
            Err(mpsc::error::TrySendError::Closed(dropped)) => {
                debug!("event channel closed, dropping: {:?}", dropped);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_exec_event_serde_round_trip_connect_start() {
        let e = RemoteExecEvent::ConnectStart {
            host: "vm-1".into(),
            port: 22,
            username: "agent".into(),
        };
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"connect-start\""));
        assert!(json.contains("\"host\":\"vm-1\""));
        let back: RemoteExecEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(e, back);
    }

    #[test]
    fn remote_exec_event_serde_round_trip_command_end() {
        let e = RemoteExecEvent::command_end(0, Duration::from_millis(123));
        let json = serde_json::to_string(&e).unwrap();
        assert!(json.contains("\"type\":\"command-end\""));
        assert!(json.contains("\"duration_ms\":123"));
        let back: RemoteExecEvent = serde_json::from_str(&json).unwrap();
        assert_eq!(e, back);
    }

    #[test]
    fn remote_exec_event_kebab_case_for_all_variants() {
        // Smoke check all variants serialize with kebab-case discriminator.
        let cases = vec![
            (
                RemoteExecEvent::ConnectStart {
                    host: "h".into(),
                    port: 22,
                    username: "u".into(),
                },
                "connect-start",
            ),
            (
                RemoteExecEvent::ConnectOk {
                    host: "h".into(),
                    control_master: true,
                },
                "connect-ok",
            ),
            (
                RemoteExecEvent::CommandStart {
                    command: "x".into(),
                },
                "command-start",
            ),
            (
                RemoteExecEvent::CommandStdout { line: "x".into() },
                "command-stdout",
            ),
            (
                RemoteExecEvent::CommandStderr { line: "x".into() },
                "command-stderr",
            ),
            (
                RemoteExecEvent::command_end(0, Duration::ZERO),
                "command-end",
            ),
            (
                RemoteExecEvent::ConnectClose {
                    host: "h".into(),
                    reason: "stop".into(),
                },
                "connect-close",
            ),
        ];
        for (event, tag) in cases {
            let json = serde_json::to_string(&event).unwrap();
            assert!(
                json.contains(&format!("\"type\":\"{}\"", tag)),
                "missing {}: {}",
                tag,
                json
            );
        }
    }

    #[tokio::test]
    async fn emit_drops_event_silently_when_channel_full() {
        let (tx, mut rx) = mpsc::channel::<RemoteExecEvent>(1);
        // Fill the channel.
        tx.send(RemoteExecEvent::CommandStart {
            command: "first".into(),
        })
        .await
        .unwrap();
        // The next emit() should not block / panic; it logs at debug
        // and drops the event.
        emit(
            &Some(tx.clone()),
            RemoteExecEvent::CommandStart {
                command: "second".into(),
            },
        );
        // Only the first event made it through.
        let first = rx.recv().await.unwrap();
        assert!(matches!(first, RemoteExecEvent::CommandStart { command } if command == "first"));
        // No second event was queued.
        let opt = rx.try_recv();
        assert!(opt.is_err());
    }

    #[tokio::test]
    async fn emit_does_nothing_when_channel_is_none() {
        // None sender means observability is off; emit() returns immediately.
        emit(
            &None,
            RemoteExecEvent::CommandStart {
                command: "noop".into(),
            },
        );
    }
}
