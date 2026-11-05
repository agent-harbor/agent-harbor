// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The backlog an attaching terminal follower is painted from.
//!
//! `specs/REST-Service/API.md` § "Attach Session Terminal", backlog `screen`:
//! a follower is sent a **screen snapshot** of the session — the grid, then
//! the bytes that repaint screen, scrollback, cursor and modes
//! ([`ah_recorder::screen_snapshot`]) — rather than whatever raw frames the
//! in-memory backlog still holds, which for a long-running full-screen agent
//! paint a fragment and lose the modes the agent set at its start.
//!
//! The snapshot comes from the server's own model of the session
//! ([`crate::task_socket::TaskSocketHub::subscribe_screen`]) when that model
//! holds the whole stream. When it does not — this server joined the stream
//! late (it restarted mid-session) or the recorder dropped output — the
//! snapshot is rebuilt for this attach from the session's `recording.ahr` up
//! to the backlog's floor, then the backlog. Without a recording the retained
//! frames are all there is, and they are sent as before.

use std::path::PathBuf;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::screen_snapshot::ScreenModel;
use tokio::sync::broadcast;
use tracing::warn;

use crate::task_socket::{ScreenSubscription, snapshot_frames};

/// What a follower is sent first, and the live stream after it.
pub struct ScreenBacklog {
    /// Frames to send before the first live one.
    pub backlog: Vec<TaskManagerMessage>,
    /// Whether `backlog` is a screen snapshot (it starts the terminal over)
    /// rather than the retained frames.
    pub painted: bool,
    /// PTY offset a snapshot stands at, when known: where the live bytes that
    /// follow it start.
    pub offset: Option<u64>,
    /// `PtyData` bytes at the front of `receiver` the snapshot already holds
    /// ([`crate::task_socket::ResentFilter`]).
    pub skip: u64,
    /// The live stream, contiguous with `backlog`.
    pub receiver: broadcast::Receiver<TaskManagerMessage>,
}

/// Subscribe to `session_id`'s terminal through `controller`, painted from a
/// screen snapshot. `recording` is the session's `recording.ahr`, used when
/// the controller's model does not show the session's terminal.
pub async fn subscribe_screen(
    controller: &dyn crate::dependencies::TaskController,
    session_id: &str,
    recording: Option<PathBuf>,
) -> anyhow::Result<ScreenBacklog> {
    let subscription = controller.subscribe_pty_screen(session_id).await?;
    Ok(resolve(session_id, subscription, recording).await)
}

/// Turn a [`ScreenSubscription`] into the backlog to send.
pub async fn resolve(
    session_id: &str,
    subscription: ScreenSubscription,
    recording: Option<PathBuf>,
) -> ScreenBacklog {
    let ScreenSubscription {
        snapshot,
        offset,
        skip,
        raw,
        size,
    } = subscription;
    if let Some(backlog) = snapshot {
        return ScreenBacklog {
            backlog,
            painted: true,
            offset,
            skip,
            receiver: raw.receiver,
        };
    }
    // The recording up to where the retained frames start; with no position
    // and nothing retained (no recorder has spoken to this server since it
    // started), the whole recording is the terminal so far.
    let until = match raw.floor {
        Some(floor) => Some(floor),
        None if raw.backlog.is_empty() => Some(u64::MAX),
        None => None,
    };
    if recording.is_none() && raw.floor.is_some_and(|floor| floor > 0) {
        // The retained frames start mid-stream: what they paint lacks
        // whatever was drawn before them.
        warn!(
            session_id,
            "no recording of the session's terminal to rebuild the screen from; \
             sending the retained frames"
        );
    }
    if let (Some(path), Some(until)) = (recording, until) {
        let backlog = raw.backlog.clone();
        let rebuilt = tokio::task::spawn_blocking(move || rebuild(path, until, &backlog, size))
            .await
            .map_err(|join| std::io::Error::other(join.to_string()))
            .and_then(|result| result);
        match rebuilt {
            Ok((backlog, offset)) => {
                tracing::debug!(
                    session_id,
                    until,
                    "painted a late follower from the recording"
                );
                return ScreenBacklog {
                    backlog,
                    painted: true,
                    offset,
                    skip: 0,
                    receiver: raw.receiver,
                };
            }
            Err(error) => warn!(
                session_id,
                %error,
                "could not rebuild the screen from the recording; sending the retained frames"
            ),
        }
    }
    // Painted from the retained frames alone: the grid first, unless they
    // begin with it, so the agent's cursor movements land where it drew them.
    let mut backlog = raw.backlog;
    if let Some(size) = size {
        if !matches!(backlog.first(), Some(TaskManagerMessage::PtyResize(_))) {
            backlog.insert(0, TaskManagerMessage::PtyResize(size));
        }
    }
    ScreenBacklog {
        backlog,
        painted: false,
        offset: None,
        skip: 0,
        receiver: raw.receiver,
    }
}

/// The snapshot of the terminal that `recording` up to PTY offset `until`,
/// followed by `backlog` (which starts at `until`), draws; and the PTY offset
/// it stands at (unknown when the recording is read to its end).
///
/// Runs on a blocking thread: a long session's recording is megabytes of
/// terminal output to parse. A recording that ends before `until` (the
/// recorder has not flushed that far) is an error, not a screen with a hole.
fn rebuild(
    recording: PathBuf,
    until: u64,
    backlog: &[TaskManagerMessage],
    size: Option<(u16, u16)>,
) -> std::io::Result<(Vec<TaskManagerMessage>, Option<u64>)> {
    // The recording's own resizes set the grid; one that records none (or a
    // recorder that reported its size only to the hub) keeps the hub's.
    let (cols, rows) = size.unwrap_or((80, 24));
    let mut model = ScreenModel::new(cols, rows);
    let mut recorded = crate::pty_stream::stream_recorded_terminal(recording, 0, until);
    let mut read: u64 = 0;
    while let Some(frame) = recorded.blocking_recv() {
        let frame = frame?;
        if let TaskManagerMessage::PtyData(bytes) = &frame {
            read += bytes.len() as u64;
        }
        apply(&mut model, &frame);
    }
    if until != u64::MAX && read < until {
        return Err(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            format!("the recording holds {read} bytes of terminal output, short of {until}"),
        ));
    }
    let mut exit = None;
    let mut offset = (until != u64::MAX).then_some(until);
    for frame in backlog {
        apply(&mut model, frame);
        match frame {
            TaskManagerMessage::PtyData(bytes) => {
                offset = offset.map(|at| at + bytes.len() as u64);
            }
            TaskManagerMessage::PtyExit(_) => exit = Some(frame.clone()),
            _ => {}
        }
    }
    let mut frames = snapshot_frames(&model);
    frames.extend(exit);
    Ok((frames, offset))
}

fn apply(model: &mut ScreenModel, frame: &TaskManagerMessage) {
    match frame {
        TaskManagerMessage::PtyData(bytes) => model.process(bytes),
        TaskManagerMessage::CommandChunk(chunk) => model.process(&chunk.data),
        TaskManagerMessage::PtyResize((cols, rows)) => model.resize(*cols, *rows),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::task_socket::TerminalSubscription;

    /// The retained frames of a long-running session no longer hold the
    /// `PtyResize` its recorder sent at the start, and there is no recording
    /// to rebuild the screen from: the follower is told the grid before the
    /// frames, as a terminal of another size would draw them as garbage.
    #[tokio::test]
    async fn retained_frames_alone_are_sent_after_the_grid() {
        let (sender, receiver) = broadcast::channel(4);
        drop(sender);
        let subscription = ScreenSubscription {
            snapshot: None,
            offset: None,
            skip: 0,
            raw: TerminalSubscription {
                floor: Some(4096),
                backlog: vec![TaskManagerMessage::PtyData(b"\x1b[42;1Hstatus".to_vec())],
                receiver,
            },
            size: Some((197, 43)),
        };
        let painted = resolve("s-grid", subscription, None).await;
        assert!(!painted.painted);
        assert_eq!(
            painted.backlog,
            vec![
                TaskManagerMessage::PtyResize((197, 43)),
                TaskManagerMessage::PtyData(b"\x1b[42;1Hstatus".to_vec()),
            ]
        );
    }

    /// Through the hub: the recorder reported 100×30, the stream then reached
    /// the hub with a gap (so the model is not trusted and the retained frames
    /// start after it), and the agent's window grew to 197×43 later. With no
    /// recording to rebuild from, the follower is told the grid the retained
    /// frames begin with — not the latest — and the later resize where it
    /// stands.
    #[tokio::test]
    async fn the_grid_sent_first_is_the_one_the_retained_frames_begin_with() {
        let hub = crate::task_socket::TaskSocketHub::new();
        let session = "s-gap";
        for msg in [
            TaskManagerMessage::BacklogFloor(0),
            TaskManagerMessage::PtyResize((100, 30)),
            TaskManagerMessage::PtyData(b"before".to_vec()),
            // The stream skipped bytes: the hub's model can no longer be trusted.
            TaskManagerMessage::BacklogFloor(4096),
            TaskManagerMessage::PtyData(b"drawn at 100x30".to_vec()),
            TaskManagerMessage::PtyResize((197, 43)),
            TaskManagerMessage::PtyData(b"drawn at 197x43".to_vec()),
        ] {
            hub.record(session, msg).await;
        }
        let subscription = hub.subscribe_screen(session).await;
        assert!(
            subscription.snapshot.is_none(),
            "a model with a gap is not trusted"
        );
        let painted = resolve(session, subscription, None).await;
        assert_eq!(
            painted.backlog,
            vec![
                TaskManagerMessage::PtyResize((100, 30)),
                TaskManagerMessage::PtyData(b"drawn at 100x30".to_vec()),
                TaskManagerMessage::PtyResize((197, 43)),
                TaskManagerMessage::PtyData(b"drawn at 197x43".to_vec()),
            ]
        );
    }
}
