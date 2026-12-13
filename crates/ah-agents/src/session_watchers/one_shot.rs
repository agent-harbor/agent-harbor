// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! One-shot reads of a complete native session file.
//!
//! The session watchers are built to tail a file an agent is still writing.
//! `ah session-file inspect`, `convert`, `migrate` and `audit`, and the import
//! of `specs/Fleet-Session-Archive.md`, instead read a finished file once.
//! [`read_complete_session_file`] drives a watcher for that.
//!
//! A one-shot read of a complete file must be deterministic: it reads the
//! file to its end and returns every record the watcher yields, however slowly
//! the watcher runs and whatever it holds back. It used to stop once the
//! watcher had been silent for 250 ms, which lost the whole tail of a file
//! whose watcher a loaded host starved, and every record Claude Code's causal
//! gate was still holding (sub-agent transcripts, records under a parent in
//! another file): `stop()` released those into a channel nobody read any
//! more (FSA2 failure classes 3–5).

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use super::{
    SessionFileEvent, SessionFileWatcher, SessionWatcherError, SessionWatcherResult, stop_and_drain,
};
use ah_core::observed_events::AgentType;

/// How often the read checks whether the watcher has reached the end of the
/// input, while no event arrives. It bounds only how soon the read notices,
/// never what it returns.
const END_OF_INPUT_POLL: Duration = Duration::from_millis(20);

/// Read a complete session file through `watcher`, once, and return every
/// event it yields, in the order it yields them.
///
/// The read:
///
/// 1. declares the source complete ([`SessionFileWatcher::prepare_complete_read`])
///    and starts the watcher from the beginning;
/// 2. collects events until the watcher has read the source to its end
///    ([`SessionFileWatcher::has_read_to_end`]), with no deadline;
/// 3. stops the watcher, which releases everything it still holds into the
///    channel and closes it;
/// 4. collects events until the channel is closed.
///
/// Nothing here depends on how long the watcher takes, so a starved watcher
/// returns the same events as a fast one. A caller that must bound the time
/// wraps the call in a timeout of its own, as `ah session-file audit` does
/// per file; the bound then turns a stuck read into a reported failure
/// rather than a shorter result.
///
/// # Errors
///
/// An I/O error when the source cannot be opened and read (it is missing, a
/// directory, or not readable by this user); the watcher's start error; or [`SessionWatcherError::Stopped`] when the
/// watcher closes its channel before it has read the source to its end (it
/// gave up on a source it could not read): the events would be a prefix of
/// the session, and returning them as the session would hide the loss.
pub async fn read_complete_session_file(
    watcher: &mut dyn SessionFileWatcher,
) -> SessionWatcherResult<Vec<SessionFileEvent>> {
    ensure_readable(watcher.session_path())?;
    watcher.prepare_complete_read();
    let mut rx = watcher.start(false).await?;
    let mut events = Vec::new();

    let reached_end = loop {
        if watcher.has_read_to_end() {
            break true;
        }
        tokio::select! {
            event = rx.recv() => match event {
                Some(event) => events.push(event),
                None => break watcher.has_read_to_end(),
            },
            () = tokio::time::sleep(END_OF_INPUT_POLL) => {}
        }
    };

    // Watchers send an event before they advance their progress marker, so
    // every event of the source is in the channel by now, or still held by
    // the watcher, which `stop` releases into it before the channel closes.
    events.extend(stop_and_drain(watcher, &mut rx).await?);

    if reached_end {
        Ok(events)
    } else {
        Err(SessionWatcherError::Stopped)
    }
}

/// Fail unless `path` can be opened and read.
///
/// A watcher retries a source it cannot open or read, because a live session
/// may appear or become readable later; it never reports such a source as
/// read to its end, so a one-shot read of it would wait forever. A complete
/// source that cannot be read now will not become readable by waiting, so the
/// read refuses it up front. Reading one byte, not just opening, is what
/// catches a directory: it opens like a file on Unix and fails only on read
/// (`EISDIR`).
fn ensure_readable(path: &Path) -> std::io::Result<()> {
    // Opened without following a symlink or blocking on a FIFO (SEC-681).
    let mut file = super::open_session_file(path)?;
    let mut byte = [0_u8; 1];
    let _ = file.read(&mut byte)?;
    Ok(())
}

/// Whether `events`, read from a file as `agent`'s session, are all records
/// the agent's format is known to write, conversational or not, and there is
/// at least one.
///
/// A file that yields no conversation is either not this agent's session at
/// all (the wrong file, or the wrong `--agent`) or a session of the agent with
/// nothing to convert: Claude Code writes transcripts that hold only `mode`,
/// `permission-mode`, `cost-state`, `last-prompt`, `file-history-snapshot` or
/// `system` records. Only the second is an empty session; the first is refused
/// (`specs/Native-Session-Migration.md` R2). Telling them apart needs the
/// format's record vocabulary, which is pinned for Claude Code
/// ([`super::claude_code::CLAUDE_RECORD_TYPES`]), for Codex
/// ([`super::codex::CodexSessionWatcher::is_non_conversational_record`])
/// and for Muse (its reader's no-event reasons).
/// Every record must be in it: one record of a kind the agent does not write
/// is enough to make the file suspect, and a file of mostly foreign records
/// must not pass on the strength of one that happens to share a `type` value.
///
/// A Codex rollout must also hold its `session_meta` header: a Codex session
/// that never got a prompt holds the header and the injected context Codex
/// sends with the first turn (its `AGENTS.md` instructions and environment
/// context), which project to no event, so the header is the event that says
/// the file is a Codex session at all.
///
/// For every other agent this returns `false`, so a read without
/// conversation stays a refusal until that agent's non-conversational
/// records are pinned by fixtures too.
pub fn holds_recognized_records(agent: &AgentType, events: &[SessionFileEvent]) -> bool {
    let raw_records = || {
        events.iter().map(|event| {
            event
                .raw_json
                .as_deref()
                .and_then(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        })
    };
    match agent {
        AgentType::ClaudeCode => {
            !events.is_empty()
                && raw_records().all(|record| {
                    record
                        .and_then(|record| {
                            record.get("type").and_then(|kind| kind.as_str()).map(str::to_owned)
                        })
                        .is_some_and(|kind| super::claude_code::is_claude_record_type(&kind))
                })
        }
        AgentType::Codex => {
            events.iter().any(|event| {
                matches!(
                    event.entry_type,
                    super::SessionEntryType::SessionHeader { .. }
                )
            }) && raw_records().all(|record| {
                record.is_some_and(|record| {
                    super::codex::CodexSessionWatcher::is_non_conversational_record(&record)
                })
            })
        }
        // The Muse reader names a reason for every record it knows and does
        // not convert, and hands on any other as an `Unknown` event
        // (`docs/research/Muse-Session-File-Format.md`), so its vocabulary is
        // pinned by the reader itself: a session opened and closed without a
        // turn yields its `runtime.session.metadata` header and nothing else.
        AgentType::Muse => {
            !events.is_empty()
                && events.iter().all(|event| {
                    matches!(
                        event.entry_type,
                        super::SessionEntryType::SessionHeader { .. }
                    )
                })
        }
        _ => false,
    }
}
