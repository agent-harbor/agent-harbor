// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The terminal stream `GET /api/v1/sessions/{id}/pty` serves.
//!
//! specs/REST-Service/API.md § "Stream Session PTY": "Streams PTY backlog
//! followed by live terminal output for a session". The backlog has two
//! sources — the bounded in-memory one [`crate::task_socket::TaskSocketHub`]
//! keeps while this server relays the session, and the session's own
//! `recording.ahr` — and [`PtyStream`] joins them to the live stream by PTY
//! byte offset.

use std::path::PathBuf;
use std::sync::Arc;

use ah_core::task_manager_wire::TaskManagerMessage;
use ah_recorder::AhrEvent;
use futures::Stream;
use tokio::sync::broadcast::error::RecvError;
use tracing::{debug, warn};

/// Largest `PtyData` frame [`stream_recorded_terminal`] coalesces recorded
/// output into. Recorders write one `Data` record per PTY read (often a few
/// bytes); replaying those one-to-one would make a long session's backlog
/// millions of SSE events.
const RECORDED_TERMINAL_CHUNK_BYTES: usize = 64 * 1024;

/// Frames [`stream_recorded_terminal`] may have decoded ahead of the consumer:
/// what bounds its memory, whatever the recording's size.
const RECORDED_TERMINAL_QUEUE_FRAMES: usize = 4;

/// Stream the terminal a held `recording.ahr` captured — the PTY bytes in
/// `[from, until)` and the resizes among them — as the `PtyData` / `PtyResize`
/// frames a live follower would have received.
///
/// This is the backlog for whatever a live follower can no longer be given
/// from memory: everything, for a session that ended or whose daemon
/// restarted; the bytes in front of the in-memory backlog's floor otherwise.
/// Only the PTY stream is replayed: agent events are served by the events
/// endpoints, not the terminal ones.
///
/// The file is read block by block on a blocking thread and handed over
/// through a small bounded queue, so neither a runtime worker nor memory
/// proportional to the recording is spent on it. A trailing block the
/// recorder is still writing ends the stream rather than failing it.
pub fn stream_recorded_terminal(
    path: std::path::PathBuf,
    from: u64,
    until: u64,
) -> tokio::sync::mpsc::Receiver<std::io::Result<ah_core::task_manager_wire::TaskManagerMessage>> {
    use ah_core::task_manager_wire::TaskManagerMessage;

    let (tx, rx) = tokio::sync::mpsc::channel(RECORDED_TERMINAL_QUEUE_FRAMES);
    tokio::task::spawn_blocking(move || {
        let send = |frame: std::io::Result<TaskManagerMessage>| tx.blocking_send(frame).is_ok();
        let mut reader = match ah_recorder::AhrReader::new(&path) {
            Ok(reader) => reader,
            Err(error) => {
                send(Err(error));
                return;
            }
        };
        let mut pending: Vec<u8> = Vec::new();
        let flush = |pending: &mut Vec<u8>| {
            pending.is_empty() || send(Ok(TaskManagerMessage::PtyData(std::mem::take(pending))))
        };
        loop {
            let block = match reader.read_next_block() {
                Ok(Some(block)) => block,
                Ok(None) => break,
                // A torn tail: the recorder has not finished writing it.
                Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
                Err(error) => {
                    let _ = flush(&mut pending);
                    send(Err(error));
                    return;
                }
            };
            for event in block {
                match event {
                    AhrEvent::Data {
                        start_byte_off,
                        data,
                        ..
                    } => {
                        let end = start_byte_off.saturating_add(data.len() as u64);
                        if end <= from {
                            continue;
                        }
                        if start_byte_off >= until {
                            let _ = flush(&mut pending);
                            return;
                        }
                        let skip = from.saturating_sub(start_byte_off) as usize;
                        let take = (until.min(end) - start_byte_off) as usize;
                        pending.extend_from_slice(&data[skip..take]);
                        if pending.len() >= RECORDED_TERMINAL_CHUNK_BYTES && !flush(&mut pending) {
                            return;
                        }
                        if end >= until {
                            let _ = flush(&mut pending);
                            return;
                        }
                    }
                    AhrEvent::Resize { cols, rows, .. } => {
                        if !flush(&mut pending)
                            || !send(Ok(TaskManagerMessage::PtyResize((cols, rows))))
                        {
                            return;
                        }
                    }
                    AhrEvent::Snapshot(_) | AhrEvent::AgentEvent { .. } => {}
                }
            }
        }
        let _ = flush(&mut pending);
    });
    rx
}

/// The `/pty` stream: recorded terminal output stitched to the in-memory
/// backlog and the live stream by PTY byte offset.
///
/// `emitted` is the PTY offset up to which output has been sent. Every
/// `PtyData` the hub delivers has a known offset once a floor is known
/// (`cursor`), so a frame starting beyond `emitted` is preceded by the missing
/// bytes from `recording.ahr`, and the part of a frame below `emitted` — bytes
/// the recording already supplied — is cut off. Nothing is sent twice and
/// nothing flushed to the recording is skipped. Bytes the recorder has neither
/// flushed nor forwarded cannot be sent from anywhere; that gap is logged.
pub struct PtyStream {
    session_id: String,
    recording: Option<PathBuf>,
    /// The recording read in progress, and the offset it ends at.
    fill: Option<(
        tokio::sync::mpsc::Receiver<std::io::Result<TaskManagerMessage>>,
        u64,
    )>,
    /// The frame that triggered `fill`, served after it.
    deferred: Option<TaskManagerMessage>,
    backlog: std::collections::VecDeque<TaskManagerMessage>,
    receiver: Option<tokio::sync::broadcast::Receiver<TaskManagerMessage>>,
    /// PTY offset of the next hub `PtyData`; `None` while unknown.
    cursor: Option<u64>,
    emitted: u64,
    done: bool,
    /// Where to take a fresh subscription when this follower fell behind
    /// the live stream.
    resubscribe: Option<Arc<dyn crate::dependencies::TaskController>>,
}

impl PtyStream {
    /// The `/pty` stream for `session_id`.
    ///
    /// A session that has `ended` is served its recording and then the end of
    /// the stream — whatever this server still holds in memory for it, which
    /// may be a partial backlog with no live output ever to follow. Otherwise
    /// the recording (in front of the in-memory backlog's floor) is joined to
    /// the backlog and the live stream.
    ///
    /// A follower slower than the live stream (it is still being served the
    /// recording, or its client reads slowly) is not dropped when it falls
    /// behind: it takes a fresh subscription from `controller` and is served
    /// what it missed from the in-memory backlog and the recording.
    pub async fn open(
        controller: Arc<dyn crate::dependencies::TaskController>,
        session_id: String,
        recording: Option<PathBuf>,
        ended: bool,
    ) -> anyhow::Result<Self> {
        if ended && recording.is_some() {
            return Ok(Self::recorded_only(session_id, recording));
        }
        // Subscribing takes the backlog and the live receiver atomically, so
        // nothing recorded meanwhile is in both or in neither.
        let subscription = controller.subscribe_pty_from_floor(&session_id).await?;
        let mut stream = Self::live(session_id, recording, subscription);
        stream.resubscribe = Some(controller);
        Ok(stream)
    }

    /// The whole recording, then the end of the stream.
    pub fn recorded_only(session_id: String, recording: Option<PathBuf>) -> Self {
        let fill = recording
            .clone()
            .map(|path| (stream_recorded_terminal(path, 0, u64::MAX), u64::MAX));
        Self {
            session_id,
            recording,
            fill,
            deferred: None,
            backlog: Default::default(),
            receiver: None,
            cursor: None,
            emitted: 0,
            done: false,
            resubscribe: None,
        }
    }

    pub fn live(
        session_id: String,
        recording: Option<PathBuf>,
        subscription: crate::task_socket::TerminalSubscription,
    ) -> Self {
        let mut stream = Self {
            session_id,
            recording,
            fill: None,
            deferred: None,
            backlog: subscription.backlog.into(),
            receiver: Some(subscription.receiver),
            cursor: subscription.floor,
            emitted: 0,
            done: false,
            resubscribe: None,
        };
        // The recording is the backlog in front of the in-memory one — all of
        // it when the in-memory one is empty.
        if let Some(floor) = subscription.floor {
            stream.start_fill(floor);
        } else if stream.backlog.is_empty() {
            stream.start_fill(u64::MAX);
        }
        stream
    }

    /// Serve recorded output from `emitted` up to `until`, if held.
    fn start_fill(&mut self, until: u64) {
        if until <= self.emitted {
            return;
        }
        if let Some(path) = self.recording.clone() {
            self.fill = Some((stream_recorded_terminal(path, self.emitted, until), until));
        }
    }

    /// The frames to send, ending with the stream.
    pub fn into_frames(self) -> impl Stream<Item = TaskManagerMessage> + Send {
        futures::stream::unfold(self, |mut state| async move {
            let frame = state.next_frame().await?;
            Some((frame, state))
        })
    }

    /// The next frame to send, or `None` at the end of the stream.
    pub async fn next_frame(&mut self) -> Option<TaskManagerMessage> {
        loop {
            if self.done {
                return None;
            }
            if let Some((fill, until)) = self.fill.as_mut() {
                match fill.recv().await {
                    Some(Ok(frame)) => {
                        if let TaskManagerMessage::PtyData(bytes) = &frame {
                            self.emitted += bytes.len() as u64;
                        }
                        return Some(frame);
                    }
                    Some(Err(error)) => {
                        warn!(
                            session_id = %self.session_id,
                            error = %error,
                            "could not replay the session recording as PTY backlog"
                        );
                    }
                    None => {}
                }
                let until = *until;
                self.fill = None;
                if until != u64::MAX && self.emitted < until {
                    warn!(
                        session_id = %self.session_id,
                        from = self.emitted,
                        to = until,
                        "terminal bytes neither flushed to the recording nor relayed are missing"
                    );
                }
                // Recorded-only streams end with the recording.
                if self.receiver.is_none() && self.backlog.is_empty() && self.deferred.is_none() {
                    return None;
                }
                // Whatever the recording could not supply is passed over, so
                // the frame that asked for the fill is served next.
                if until != u64::MAX {
                    self.emitted = self.emitted.max(until);
                }
                continue;
            }

            let frame = match self.deferred.take() {
                Some(frame) => frame,
                None => match self.backlog.pop_front() {
                    Some(frame) => frame,
                    None => {
                        let receiver = self.receiver.as_mut()?;
                        match receiver.recv().await {
                            Ok(frame) => frame,
                            Err(RecvError::Lagged(skipped)) => {
                                if self.resume_after_lag().await {
                                    debug!(
                                        session_id = %self.session_id,
                                        skipped,
                                        "PTY follower fell behind; resuming from the backlog \
                                         and the recording"
                                    );
                                    continue;
                                }
                                warn!(
                                    session_id = %self.session_id,
                                    skipped,
                                    "Evicting SSE PTY subscriber after lag"
                                );
                                return None;
                            }
                            Err(RecvError::Closed) => return None,
                        }
                    }
                },
            };

            match frame {
                TaskManagerMessage::BacklogFloor(offset) => {
                    // The recorder's stream position moved (it reconnected or
                    // skipped bytes): what lies between is in the recording.
                    self.cursor = Some(offset);
                    self.start_fill(offset);
                }
                TaskManagerMessage::PtyData(bytes) => {
                    let Some(start) = self.cursor else {
                        return Some(TaskManagerMessage::PtyData(bytes));
                    };
                    if start > self.emitted && self.recording.is_some() {
                        self.start_fill(start);
                        self.deferred = Some(TaskManagerMessage::PtyData(bytes));
                        continue;
                    }
                    if let Some(frame) = self.emit_data(start, bytes) {
                        return Some(frame);
                    }
                }
                TaskManagerMessage::PtyExit(code) => {
                    self.done = true;
                    return Some(TaskManagerMessage::PtyExit(code));
                }
                other => return Some(other),
            }
        }
    }

    /// Replace a lagged live receiver with a fresh subscription. Possible only
    /// when offsets are known: the new backlog is then joined to what was
    /// already sent exactly as the first one was (bytes below `emitted` are
    /// cut, a gap in front of the new floor is read from the recording).
    async fn resume_after_lag(&mut self) -> bool {
        let Some(controller) = self.resubscribe.clone() else {
            return false;
        };
        if self.cursor.is_none() {
            return false;
        }
        let Ok(subscription) = controller.subscribe_pty_from_floor(&self.session_id).await else {
            return false;
        };
        let Some(floor) = subscription.floor else {
            return false;
        };
        self.backlog = subscription.backlog.into();
        self.receiver = Some(subscription.receiver);
        self.cursor = Some(floor);
        self.start_fill(floor);
        true
    }

    /// Send the part of `bytes` (starting at PTY offset `start`) not sent yet.
    fn emit_data(&mut self, start: u64, bytes: Vec<u8>) -> Option<TaskManagerMessage> {
        let end = start + bytes.len() as u64;
        self.cursor = Some(end);
        if start > self.emitted {
            // Nothing to fill the gap from: record it as passed.
            self.emitted = start;
        }
        if end <= self.emitted {
            return None;
        }
        let skip = (self.emitted - start) as usize;
        self.emitted = end;
        Some(TaskManagerMessage::PtyData(bytes[skip..].to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A follower that cannot keep up with a busy session (here: it reads
    /// nothing while more frames are recorded than the live queue holds) is
    /// served every byte anyway, from the in-memory backlog it resubscribes
    /// to, instead of being dropped at the first `Lagged`.
    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_follower_that_falls_behind_is_resumed_not_dropped() {
        let db = Arc::new(ah_local_db::Database::open_in_memory().await.unwrap());
        let store = Arc::new(crate::models::DatabaseSessionStore::new(Arc::clone(&db)));
        let executor = Arc::new(crate::executor::TaskExecutor::new(db, store, None));
        executor
            .publish_terminal_frame("busy", TaskManagerMessage::BacklogFloor(0))
            .await;
        let stream = PtyStream::open(
            executor.clone() as Arc<dyn crate::dependencies::TaskController>,
            "busy".into(),
            None,
            false,
        )
        .await
        .unwrap();

        // More frames than the live queue (512) holds, fewer than the
        // backlog (1024) keeps.
        let mut sent = Vec::new();
        for index in 0..800u32 {
            let chunk = format!("{index},").into_bytes();
            sent.extend_from_slice(&chunk);
            executor
                .publish_terminal_frame("busy", TaskManagerMessage::PtyData(chunk))
                .await;
        }
        executor.publish_terminal_frame("busy", TaskManagerMessage::PtyExit(0)).await;

        let frames: Vec<_> = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            futures::StreamExt::collect::<Vec<_>>(stream.into_frames()),
        )
        .await
        .expect("the stream ends at the exit");
        let received: Vec<u8> = frames
            .iter()
            .filter_map(|frame| match frame {
                TaskManagerMessage::PtyData(bytes) => Some(bytes.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect();
        assert_eq!(
            String::from_utf8_lossy(&received),
            String::from_utf8_lossy(&sent),
            "every byte, once, in order"
        );
        assert_eq!(frames.last(), Some(&TaskManagerMessage::PtyExit(0)));
    }
}
