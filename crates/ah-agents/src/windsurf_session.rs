// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Windsurf's Cascade conversations, read as AntiGravity trajectories.
//!
//! Windsurf (Codeium's VS Code-based IDE) keeps each Cascade conversation as
//! `~/.codeium/<channel>/cascade/<cascade id>.pb` (`<channel>` is `windsurf`,
//! or `windsurf-next` for the Next channel). The file is what AntiGravity's
//! IDE writes as `conversations/<id>.pb`, which is no coincidence: both are
//! written by the Codeium language server's `proto_saver.DiskSaver`. It is
//! one `Trajectory` message (`exa.cortex_pb`: field 1 the trajectory id, 2
//! the repeated steps, 6 the cascade id, 7 the `CortexTrajectoryMetadata`
//! with the workspace URIs), sealed with AES-256-GCM under the language
//! server's compiled-in key (12-byte nonce, ciphertext, 16-byte tag).
//! Windsurf's steps use the field numbers [`crate::agy_session::trajectory`]
//! decodes (`step_type` 1, `status` 4, `metadata` 5 with `created_at`,
//! `source` and the answered `tool_call`, `user_input` 19,
//! `planner_response` 20 with its `tool_calls` 7, and the tool steps), so
//! the AntiGravity decoder and parser read a Cascade unchanged
//! ([`crate::session_watchers::AntiGravitySessionWatcher::for_windsurf`]);
//! only the events' agent differs.
//!
//! `~/.codeium/<channel>/implicit/<id>.pb` is sealed the same way but is no
//! conversation: its `Trajectory` (field 1 of the file's message) merges
//! the steps of the Cascade conversations into the "implicit" context the
//! language server keeps of what the user did, most of them `CLEARED`
//! (status 5, content dropped). Its user inputs and planner responses are
//! the cascades' own, so it is counted as `not-a-session:implicit-trajectory`.
//!
//! The rest of `~/.codeium/<channel>/` is no session either: settings
//! (`user_settings.pb`), the codebase index (`database/**/embedding_database.sqlite`),
//! memories, rules and workflows, the browser profile. Only `cascade/` and
//! `implicit/` are searched. `docs/research/Windsurf-Session-Format.md`
//! records how the format was identified.

use std::path::{Path, PathBuf};

use crate::agy_session::trajectory::AgyStoreKind;

/// The Windsurf release channels' data directories under `~/.codeium`.
pub const CHANNELS: &[&str] = &["windsurf", "windsurf-next"];

/// The directory of a channel's Cascade conversations.
pub const CASCADE_DIR: &str = "cascade";

/// The directory of a channel's implicit trajectory.
pub const IMPLICIT_DIR: &str = "implicit";

/// Whether `path` is a sealed trajectory (`<uuid>.pb`) directly under a
/// Windsurf channel's `dir_name` directory.
fn is_channel_trajectory(path: &Path, dir_name: &str) -> bool {
    let name = |levels: usize| {
        path.ancestors()
            .nth(levels)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
    };
    AgyStoreKind::of_path(path) == Some(AgyStoreKind::Protobuf)
        && name(1) == Some(dir_name)
        && name(2).is_some_and(|channel| channel.starts_with("windsurf"))
}

/// Whether `path` is a Cascade conversation,
/// `<channel>/cascade/<uuid>.pb`. Structural; the file is never opened.
pub fn is_cascade_path(path: &Path) -> bool {
    is_channel_trajectory(path, CASCADE_DIR)
}

/// Whether `path` is a channel's implicit trajectory,
/// `<channel>/implicit/<uuid>.pb` (no conversation; see the module docs).
pub fn is_implicit_trajectory_path(path: &Path) -> bool {
    is_channel_trajectory(path, IMPLICIT_DIR)
}

/// The directories of a home holding Windsurf trajectories: every
/// channel's `cascade/` and `implicit/` (the latter so that a census counts
/// it as no session).
pub fn store_dirs(home: &Path) -> Vec<PathBuf> {
    CHANNELS
        .iter()
        .flat_map(|channel| {
            let root = home.join(".codeium").join(channel);
            [root.join(CASCADE_DIR), root.join(IMPLICIT_DIR)]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agy_session::trajectory::fixture::{FixtureStep, step_type, write_protobuf};
    use crate::agy_session::trajectory::read_protobuf;

    const ID: &str = "5f0c3a52-0000-4000-8000-0000000000aa";

    #[test]
    #[serial_test::parallel(env)]
    fn cascade_and_implicit_paths_follow_windsurfs_layout() {
        let cascade = format!("/h/.codeium/windsurf/cascade/{ID}.pb");
        let next = format!("/h/.codeium/windsurf-next/cascade/{ID}.pb");
        let implicit = format!("/h/.codeium/windsurf/implicit/{ID}.pb");
        assert!(is_cascade_path(Path::new(&cascade)));
        assert!(is_cascade_path(Path::new(&next)));
        assert!(!is_cascade_path(Path::new(&implicit)));
        assert!(is_implicit_trajectory_path(Path::new(&implicit)));
        // AntiGravity's own store, and a file that is no trajectory.
        assert!(!is_cascade_path(Path::new(&format!(
            "/h/.gemini/antigravity/conversations/{ID}.pb"
        ))));
        assert!(!is_cascade_path(Path::new(
            "/h/.codeium/windsurf/user_settings.pb"
        )));
        assert!(!is_cascade_path(Path::new(
            "/h/.codeium/windsurf/cascade/notes.pb"
        )));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn a_cascade_is_read_by_the_trajectory_decoder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join(format!(".codeium/windsurf/cascade/{ID}.pb"));
        let steps = [FixtureStep {
            step_type: step_type::USER_INPUT,
            status: 3,
            source: 4,
            created_at: 1_767_225_600,
            user_query: Some("Synthetic question".to_string()),
            ..FixtureStep::default()
        }];
        write_protobuf(&path, ID, Some("file:///synthetic/workspace"), &steps);
        assert!(is_cascade_path(&path));
        let read = read_protobuf(&path).expect("read the sealed cascade");
        assert_eq!(read.conversation_id.as_deref(), Some(ID));
        assert_eq!(read.records.len(), 1);
        assert!(read.records[0].json.contains("USER_INPUT"));
        assert!(store_dirs(dir.path()).contains(&dir.path().join(".codeium/windsurf/cascade")));
    }

    #[tokio::test]
    #[serial_test::parallel(env)]
    async fn a_cascade_converts_as_windsurf_without_an_antigravity_overlay() {
        use crate::session_watchers::{
            AntiGravitySessionWatcher, NonSessionStoreFile, SessionEntryType, SessionFileWatcher,
            infer_agent_type_from_path, non_session_store_file, read_complete_session_file,
        };
        use ah_core::observed_events::AgentType;

        let dir = tempfile::tempdir().expect("tempdir");
        let channel = dir.path().join(".codeium/windsurf");
        let path = channel.join(format!("cascade/{ID}.pb"));
        // Windsurf has a `brain/` directory too; a transcript there must not
        // be taken for an AntiGravity mirror of the cascade.
        let mirror = channel.join(format!("brain/{ID}/.system_generated/logs"));
        std::fs::create_dir_all(&mirror).expect("mkdir");
        std::fs::write(
            mirror.join("transcript_full.jsonl"),
            "{\"step_index\":0,\"type\":\"USER_INPUT\",\"content\":\"not this\"}\n",
        )
        .expect("write mirror");
        let steps = [
            FixtureStep {
                step_type: step_type::USER_INPUT,
                status: 3,
                source: 4,
                created_at: 1_767_225_600,
                user_query: Some("Synthetic question".to_string()),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: 3,
                source: 2,
                created_at: 1_767_225_601,
                planner: Some(("Synthetic answer".to_string(), String::new(), Vec::new())),
                ..FixtureStep::default()
            },
        ];
        write_protobuf(&path, ID, Some("file:///synthetic/workspace"), &steps);
        assert_eq!(infer_agent_type_from_path(&path), AgentType::Windsurf);
        let implicit = channel.join(format!("implicit/{ID}.pb"));
        assert_ne!(infer_agent_type_from_path(&implicit), AgentType::Windsurf);
        assert_eq!(
            non_session_store_file(&implicit),
            Some(NonSessionStoreFile::WindsurfImplicitTrajectory)
        );

        let mut watcher = AntiGravitySessionWatcher::for_windsurf(path.clone());
        assert_eq!(watcher.agent_type(), AgentType::Windsurf);
        let events = tokio::time::timeout(
            std::time::Duration::from_secs(30),
            read_complete_session_file(&mut watcher),
        )
        .await
        .expect("the read finishes")
        .expect("the read succeeds");
        assert!(events.iter().all(|event| event.agent_type == AgentType::Windsurf));
        let entries: Vec<_> = events.iter().map(|event| event.entry_type.clone()).collect();
        assert!(entries.contains(&SessionEntryType::UserMessage {
            content: "Synthetic question".to_string()
        }));
        assert!(entries.iter().any(|entry| matches!(
            entry,
            SessionEntryType::AgentMessage { content, is_thinking: false } if content == "Synthetic answer"
        )));
        assert!(!format!("{entries:?}").contains("not this"));
    }
}
