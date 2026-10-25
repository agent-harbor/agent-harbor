// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cursor's native session stores, read as session records.
//!
//! Cursor (the CLI `cursor-agent` and the Cursor IDE) keeps a conversation in
//! up to three places, all closed formats documented in
//! `docs/research/Cursor-Session-File-Format.md`:
//!
//! | source | path | read by |
//! |-|-|-|
//! | CLI store | `~/.cursor/chats/<md5(cwd)>/<id>/store.db` | [`cli_store`] |
//! | agent transcript | `~/.cursor/projects/<slug(cwd)>/agent-transcripts/<id>/<id>.jsonl` | the watcher, line by line |
//! | IDE store | `<Cursor user dir>/globalStorage/state.vscdb` (many conversations) | [`ide_store`] |
//!
//! The SQLite stores are rendered as JSON records ([`conversation`]), one
//! per model message, which the one Cursor parser
//! ([`crate::session_watchers::CursorSessionWatcher`]) converts, exactly as
//! the transcript lines are; `ah session-file audit` scans the same
//! rendering to account for every record.
//!
//! # One session per conversation
//!
//! The agent transcript is a projection Cursor writes *from* the store (the
//! CLI's `generateTranscript` and `CliTranscriptWriter` render the store's
//! model messages, dropping tool results, the system prompt and the injected
//! context). When a conversation has both, the store is read and the
//! transcript is a duplicate copy; a transcript is read on its own only when
//! no readable store holds its conversation (Cursor deletes the store of a
//! conversation it considers empty, and an IDE conversation keeps only the
//! transcript). [`keep_one_copy_per_conversation`] applies the rule.

pub mod cli_store;
pub mod conversation;
pub mod ide_store;
pub mod message;
pub mod paths;
pub(crate) mod wire;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

pub use cli_store::{CliReadMode, CliStoreRead, read_cli_store};
pub use conversation::{CursorRecord, CursorStoreError};
pub use ide_store::{CursorIdeComposer, IdeComposerRead, list_ide_composers, read_ide_composer};
pub use paths::CursorSourceKind;

/// Of `files` (paths of Cursor sources), the ones to read, and how many
/// were left out as duplicate copies of a conversation another file holds.
///
/// A transcript is left out when a CLI store of the same conversation id is
/// among `files` (or, for a sub-agent transcript, when its parent's store is,
/// since the parent's store holds its sub-agents) and that store's metadata
/// can be read. A store that cannot be read keeps the transcript, so that a
/// damaged store never costs the conversation. Every other file is kept, in
/// its order.
pub fn keep_one_copy_per_conversation(files: Vec<PathBuf>) -> (Vec<PathBuf>, u64) {
    let mut stores: HashMap<String, &Path> = HashMap::new();
    for file in &files {
        if CursorSourceKind::of_path(file) == Some(CursorSourceKind::CliStore) {
            if let Some(id) = paths::conversation_id_from_path(file) {
                stores.entry(id).or_insert(file.as_path());
            }
        }
    }
    let mut readable: HashMap<String, bool> = HashMap::new();
    let mut store_reads = |id: &str| -> bool {
        let Some(store) = stores.get(id) else {
            return false;
        };
        *readable
            .entry(id.to_string())
            .or_insert_with(|| read_cli_store(store, CliReadMode::Poll).is_ok())
    };
    let mut dropped = 0u64;
    let mut kept = Vec::with_capacity(files.len());
    for file in &files {
        if CursorSourceKind::of_path(file) == Some(CursorSourceKind::Transcript) {
            let own = paths::conversation_id_from_path(file);
            let parent = paths::transcript_parent_conversation(file);
            let shadowed = own.as_deref().is_some_and(&mut store_reads)
                || parent.as_deref().is_some_and(&mut store_reads);
            if shadowed {
                dropped += 1;
                continue;
            }
        }
        kept.push(file.clone());
    }
    (kept, dropped)
}

#[cfg(test)]
mod tests {
    use super::cli_store::fixture::write_store;
    use super::conversation::fixture::{State, blob, json_blob};
    use super::*;
    use serde_json::json;

    #[test]
    #[serial_test::parallel(env)]
    fn a_transcript_yields_to_a_readable_store_of_its_conversation() {
        let dir = tempfile::tempdir().expect("tempdir");
        let chats = dir.path().join(".cursor/chats");
        let message = json_blob(&json!({"role": "user", "content": "hi"}));
        let root = blob(
            State {
                prompt: vec![&message],
                ..State::default()
            }
            .encode(),
        );
        let store = write_store(
            &chats,
            "/w",
            "conv-a",
            &[&message, &root],
            Some(&root),
            json!({}),
        );
        // A store whose checkpoint is lost does not shadow its transcript.
        let lost = write_store(&chats, "/w", "conv-b", &[], Some(&root), json!({}));
        let transcripts = dir.path().join(".cursor/projects/w/agent-transcripts");
        let a = transcripts.join("conv-a/conv-a.jsonl");
        let a_sub = transcripts.join("conv-a/subagents/sub-1.jsonl");
        let b = transcripts.join("conv-b/conv-b.jsonl");
        let c = transcripts.join("conv-c/conv-c.jsonl");
        let files = vec![store.clone(), lost.clone(), a, a_sub, b.clone(), c.clone()];
        let (kept, dropped) = keep_one_copy_per_conversation(files);
        assert_eq!(kept, vec![store, lost, b, c]);
        assert_eq!(dropped, 2);
    }
}
