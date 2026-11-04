// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Fleet-Connect M11: the terminal side of `ah session attach`.
//!
//! What makes an attach feel like `tmux attach` rather than a log tail is all
//! here, and all of it is transport-independent: the terminal goes raw so the
//! session sees the user's keys rather than a line-buffered echo, window
//! changes propagate so the remote PTY matches the local window, and a detach
//! key leaves without killing anything.
//!
//! Every piece is applied around [`crate::show_execution::run_follower_with_options`]
//! rather than inside it, so a local attach and a fleet attach differ in
//! exactly one thing: which stream they are handed.

use std::io::IsTerminal;
use std::time::Duration;

use ah_passthrough_protocol::FollowerToServer;
use anyhow::{Context, Result};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};

use crate::show_execution::{
    FollowerOptions, FollowerStdio, PredictionMode, PredictionTransport, run_follower_with_options,
};

/// The default detach prefix — Ctrl-b, as in tmux and screen's `C-b`.
pub const DETACH_PREFIX: u8 = 0x02;
/// The key that, after the prefix, detaches.
pub const DETACH_KEY: u8 = b'd';

/// Splits a keystroke stream into "send this on" and "the user detached".
///
/// A two-key sequence rather than a single key because a single one could
/// never be typed INTO the session — and an attach that cannot transmit some
/// byte is a subtly broken terminal. Pressing the prefix twice sends one
/// literal prefix through, which is how a user types a real Ctrl-b.
#[derive(Debug, Default)]
pub struct DetachScanner {
    prefix_seen: bool,
}

/// What a chunk of local input amounted to.
#[derive(Debug, PartialEq, Eq)]
pub struct ScanOutcome {
    /// Bytes to forward to the session.
    pub forward: Vec<u8>,
    /// Whether the user asked to detach. Bytes after the detach key in the
    /// same chunk are discarded: the attachment is over.
    pub detach: bool,
}

impl DetachScanner {
    pub fn scan(&mut self, input: &[u8]) -> ScanOutcome {
        let mut forward = Vec::with_capacity(input.len());
        for (index, byte) in input.iter().copied().enumerate() {
            if self.prefix_seen {
                self.prefix_seen = false;
                match byte {
                    DETACH_KEY => {
                        return ScanOutcome {
                            forward,
                            detach: true,
                        };
                    }
                    // Prefix twice: the user meant a literal prefix byte.
                    DETACH_PREFIX => forward.push(DETACH_PREFIX),
                    // Any other key: the prefix was not a command after all,
                    // so both bytes belong to the session. Swallowing the
                    // prefix here would make Ctrl-b unusable inside e.g. an
                    // editor that binds it.
                    other => {
                        forward.push(DETACH_PREFIX);
                        forward.push(other);
                    }
                }
                let _ = index;
                continue;
            }
            if byte == DETACH_PREFIX {
                self.prefix_seen = true;
                continue;
            }
            forward.push(byte);
        }
        ScanOutcome {
            forward,
            detach: false,
        }
    }
}

/// Restores the terminal on the way out, however the attach ends.
///
/// A panic, a dropped connection and an ordinary detach all leave the terminal
/// as they found it: an attach that exits in raw mode leaves the user with a
/// shell that does not echo, which looks like their machine broke.
pub struct RawModeGuard {
    engaged: bool,
}

impl RawModeGuard {
    /// Enter raw mode when there is a real terminal to put into it.
    ///
    /// Not an error when there is not: `ah session attach` piped into
    /// something is a legitimate way to capture a session, and it simply has
    /// no terminal modes to change.
    pub fn engage() -> Self {
        if !std::io::stdin().is_terminal() {
            return Self { engaged: false };
        }
        match crossterm::terminal::enable_raw_mode() {
            Ok(()) => Self { engaged: true },
            Err(_) => Self { engaged: false },
        }
    }
}

impl Drop for RawModeGuard {
    fn drop(&mut self) {
        if self.engaged {
            let _ = crossterm::terminal::disable_raw_mode();
        }
    }
}

/// The local window size, when there is a terminal to ask.
pub fn current_viewport() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((80, 24))
}

/// How an attachment ended, which is the difference the user cares about.
#[derive(Debug, PartialEq, Eq)]
pub enum AttachExit {
    /// The user pressed the detach key. The session keeps running.
    Detached,
    /// The session itself ended. `status` is the recorded command's exit
    /// status when the recorder reported one (`None` when it reported the
    /// unknown-status sentinel, or ended without reporting).
    SessionEnded { status: Option<u32> },
}

/// Run an attached terminal over `stream` until the user detaches or the
/// session ends.
///
/// `read_only` suppresses the input path entirely rather than filtering it:
/// a viewer has nothing to send, and not opening the path at all is one fewer
/// place for a bypass to hide. The executor enforces this again regardless.
pub async fn run_attached_terminal<S>(
    stream: S,
    read_only: bool,
    prediction_mode: PredictionMode,
    prediction_threshold: Duration,
    prediction_transport: PredictionTransport,
) -> Result<AttachExit>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let _raw = RawModeGuard::engage();

    // The follower reads its "stdin" from here; we feed it the user's keys
    // minus the detach sequence.
    let (follower_stdin, mut stdin_writer) = tokio::io::duplex(8192);
    let (control_tx, control_rx) = tokio::sync::mpsc::unbounded_channel::<FollowerToServer>();

    // Tell the session our size immediately, so it can join the
    // smallest-viewport negotiation before the first frame is drawn.
    let (cols, rows) = current_viewport();
    let _ = control_tx.send(FollowerToServer::Resize { cols, rows });
    let resize_task = spawn_resize_forwarder(control_tx.clone());

    let (detach_tx, detach_rx) = tokio::sync::oneshot::channel::<()>();
    let input_task = if read_only {
        None
    } else {
        Some(tokio::spawn(async move {
            use tokio::io::AsyncReadExt;
            let mut stdin = tokio::io::stdin();
            let mut scanner = DetachScanner::default();
            let mut buf = [0u8; 1024];
            let mut detach_tx = Some(detach_tx);
            loop {
                let n = match stdin.read(&mut buf).await {
                    Ok(0) | Err(_) => return,
                    Ok(n) => n,
                };
                let outcome = scanner.scan(&buf[..n]);
                if !outcome.forward.is_empty()
                    && stdin_writer.write_all(&outcome.forward).await.is_err()
                {
                    return;
                }
                if outcome.detach {
                    if let Some(tx) = detach_tx.take() {
                        let _ = tx.send(());
                    }
                    return;
                }
            }
        }))
    };

    let (exit_tx, exit_rx) = crossbeam_channel::bounded::<u32>(1);
    let follower = tokio::spawn(run_follower_with_options(
        stream,
        FollowerStdio {
            stdin: follower_stdin,
            stdout: tokio::io::stdout(),
        },
        FollowerOptions {
            prediction_mode,
            prediction_transport,
            prediction_threshold,
            control_rx: Some(control_rx),
            exit_status_tx: Some(exit_tx),
            ..FollowerOptions::default()
        },
    ));

    let exit = tokio::select! {
        // Detaching wins the race deliberately: if both happen at once, the
        // user pressed a key and deserves to be told what THEY did.
        _ = detach_rx => AttachExit::Detached,
        _ = follower => AttachExit::SessionEnded {
            // The recorder sends its status before it closes the stream, so it
            // is already in the channel when the follower has finished.
            status: exit_rx
                .try_recv()
                .ok()
                .filter(|code| *code != ah_passthrough_protocol::UNKNOWN_EXIT_CODE),
        },
    };

    if let Some(task) = input_task {
        task.abort();
    }
    resize_task.abort();
    Ok(exit)
}

/// Forward window-size changes to the session for as long as the attach lasts.
#[cfg(unix)]
fn spawn_resize_forwarder(
    control_tx: tokio::sync::mpsc::UnboundedSender<FollowerToServer>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let Ok(mut signals) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())
        else {
            return;
        };
        while signals.recv().await.is_some() {
            let (cols, rows) = current_viewport();
            if control_tx.send(FollowerToServer::Resize { cols, rows }).is_err() {
                return;
            }
        }
    })
}

/// Windows has no SIGWINCH; the size is fixed for the life of the attach.
#[cfg(not(unix))]
fn spawn_resize_forwarder(
    _control_tx: tokio::sync::mpsc::UnboundedSender<FollowerToServer>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async {})
}

/// Connect to a local session socket. The attach forwards the user's
/// keystrokes and paints what it receives, so a listener a sandboxed process
/// bound at the path is refused.
pub async fn connect_local(
    socket_path: &std::path::Path,
) -> Result<ah_core::task_manager_ipc::BoxedIpcStream> {
    ah_core::task_manager_ipc::connect_trusted(socket_path)
        .await
        .with_context(|| format!("connecting to session socket {}", socket_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn ordinary_input_passes_through_untouched() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(b"ls -la\r");
        assert_eq!(outcome.forward, b"ls -la\r");
        assert!(!outcome.detach);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_then_d_detaches_without_forwarding_either_byte() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[DETACH_PREFIX, DETACH_KEY]);
        assert!(outcome.detach);
        // Neither byte may reach the session: a detach that also typed `d`
        // into the agent would be a destructive surprise.
        assert!(outcome.forward.is_empty(), "{outcome:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_spans_chunks() {
        // Terminals deliver bytes when they feel like it; a two-key sequence
        // split across two reads is the common case, not the exotic one.
        let mut scanner = DetachScanner::default();
        let first = scanner.scan(&[DETACH_PREFIX]);
        assert!(!first.detach && first.forward.is_empty());
        let second = scanner.scan(&[DETACH_KEY]);
        assert!(second.detach, "{second:?}");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_twice_sends_one_literal_prefix() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[DETACH_PREFIX, DETACH_PREFIX]);
        assert!(!outcome.detach);
        assert_eq!(outcome.forward, vec![DETACH_PREFIX]);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_prefix_followed_by_anything_else_forwards_both() {
        // Otherwise Ctrl-b would be unusable inside the session — an editor
        // that binds it would see the key vanish.
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[DETACH_PREFIX, b'x']);
        assert!(!outcome.detach);
        assert_eq!(outcome.forward, vec![DETACH_PREFIX, b'x']);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn bytes_after_the_detach_key_are_discarded() {
        let mut scanner = DetachScanner::default();
        let outcome = scanner.scan(&[b'a', DETACH_PREFIX, DETACH_KEY, b'z']);
        assert!(outcome.detach);
        // `a` was typed before the detach and belongs to the session; `z` was
        // typed after and belongs to whatever the user does next.
        assert_eq!(outcome.forward, vec![b'a']);
    }
}
