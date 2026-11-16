// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The contract between the Manager host's launcher and the LLM API proxy for
//! the **proxy-fed baseline**'s journal-feed turns (`specs/Active-Proxy.md`
//! § "Journal-feed turns (Manager proxy-fed baseline)", `specs/Manager-Agent.md`
//! `FM-AREQ36`).
//!
//! A Manager baseline session is fed each journal entry as a turn, and the
//! session's capture proxy answers that turn itself, so the baseline's
//! conversation holds only the journal and fixed replies. Each event is a fork
//! of the baseline (`claude --resume <baseline> --fork-session`) whose
//! requests the proxy forwards.
//!
//! The stage is off unless the launcher hands the session's proxy one
//! [`ManagerFeedSpec`]. Which requests it answers is decided from the launch
//! (the spec's [`ManagerFeedRole`]) and from the conversation a request names
//! in its headers, never from the request's content: a fork carries the
//! baseline's feed turns in its history, and the operator's rule is that a
//! real turn is never answered by the proxy.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The fixed assistant text of every answered feed turn. Not empty: some
/// agents reject an empty model turn.
pub const FEED_REPLY_TEXT: &str = "Noted.";

/// Every message id the stage synthesizes starts with this (inside the
/// proxy's reserved `msg_agentharbor_` prefix), so a feed reply is never
/// indistinguishable from provider output.
pub const FEED_MESSAGE_ID_PREFIX: &str = "msg_agentharbor_feed_";

/// The `x-agent-harbor-synthesized` value of an answered feed turn.
pub const SYNTHESIZED_MANAGER_FEED: &str = "manager-feed";

/// Anthropic's cache lookback: a lookup at a breakpoint checks earlier block
/// boundaries only about this many blocks back for an earlier entry
/// (<https://platform.claude.com/docs/en/build-with-claude/prompt-caching>,
/// `specs/3rd-Party-Agents/Prompt-Caching.md`).
pub const ANTHROPIC_CACHE_LOOKBACK_BLOCKS: u32 = 20;

/// The default [`ManagerFeedSpec::fork_margin_blocks`]: the fixed reply that
/// follows a feed turn, and a fork's question, which Claude Code sends as a
/// user message of a few text blocks (the question and its reminders).
pub const DEFAULT_FORK_MARGIN_BLOCKS: u32 = 5;

/// Which part of the proxy-fed baseline a launch is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ManagerFeedRole {
    /// The baseline: its own conversation's turns are answered by the proxy.
    Baseline,
    /// A fork of the baseline: every request is forwarded; its first turn
    /// tells the stage how much of the baseline the provider has cached.
    Fork,
}

/// One session's feed-stage configuration, resolved by the launcher.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManagerFeedSpec {
    /// The launch's role.
    pub role: ManagerFeedRole,
    /// The baseline's agent conversation: the Claude Code session id the
    /// Manager host started the baseline with (`--session-id <uuid>`). For a
    /// fork, the conversation it forks.
    pub baseline_conversation: String,
    /// The directory holding the per-baseline cache record that the
    /// baseline's and its forks' proxies share (one file per baseline). The
    /// Manager host chooses it; both roles of one baseline name the same one.
    pub state_dir: PathBuf,
    /// How many blocks a fork adds after the baseline's last feed turn: the
    /// stage warms a feed turn once the blocks the provider has not cached
    /// exceed [`ANTHROPIC_CACHE_LOOKBACK_BLOCKS`] minus this.
    #[serde(default = "default_fork_margin_blocks")]
    pub fork_margin_blocks: u32,
    /// Send no warm call at all (a host that forks often enough, or a test).
    #[serde(default)]
    pub never_warm: bool,
}

fn default_fork_margin_blocks() -> u32 {
    DEFAULT_FORK_MARGIN_BLOCKS
}

/// Whether `dir` is an absolute path without `.` or `..` segments: the one
/// rule for a feed state directory, shared by [`ManagerFeedSpec::validated`]
/// and the Manager host's launch setting.
pub fn is_normal_state_dir(dir: &std::path::Path) -> bool {
    // `Path::components` drops an interior or trailing `.`, so the segments
    // are read from the text as well.
    let plain_segments = dir
        .to_string_lossy()
        .split(['/', '\\'])
        .all(|segment| segment != "." && segment != "..");
    dir.is_absolute()
        && plain_segments
        && dir.components().all(|component| {
            !matches!(
                component,
                std::path::Component::CurDir | std::path::Component::ParentDir
            )
        })
}

/// Why a [`ManagerFeedSpec`] is refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvalidManagerFeedSpec {
    /// The baseline conversation is not a UUID (Claude Code's session ids are).
    #[error("the baseline conversation {0:?} is not a UUID")]
    Conversation(String),
    /// The state directory is not an absolute, normal path.
    #[error("the feed state directory {0:?} is not an absolute path without `.` or `..`")]
    StateDir(PathBuf),
    /// The margin leaves no room under the lookback.
    #[error(
        "the fork margin {0} leaves no room under the {ANTHROPIC_CACHE_LOOKBACK_BLOCKS}-block lookback"
    )]
    Margin(u32),
}

impl ManagerFeedSpec {
    /// Parse and validate a spec from its JSON text (the `--manager-feed`
    /// launcher option); the error says what is wrong, without echoing the
    /// text.
    pub fn from_json(raw: &str) -> Result<Self, String> {
        let spec: Self = serde_json::from_str(raw)
            .map_err(|error| format!("not a Manager feed spec: {error}"))?;
        spec.validated().map_err(|error| error.to_string())
    }

    /// Check the spec, and canonicalize the conversation to the lowercase
    /// hyphenated spelling Claude Code sends in `X-Claude-Code-Session-Id`.
    pub fn validated(mut self) -> Result<Self, InvalidManagerFeedSpec> {
        let conversation =
            uuid::Uuid::parse_str(self.baseline_conversation.trim()).map_err(|_| {
                InvalidManagerFeedSpec::Conversation(self.baseline_conversation.clone())
            })?;
        self.baseline_conversation = conversation.hyphenated().to_string();
        if !is_normal_state_dir(&self.state_dir) {
            return Err(InvalidManagerFeedSpec::StateDir(self.state_dir));
        }
        if self.fork_margin_blocks >= ANTHROPIC_CACHE_LOOKBACK_BLOCKS {
            return Err(InvalidManagerFeedSpec::Margin(self.fork_margin_blocks));
        }
        Ok(self)
    }

    /// The most blocks a baseline may hold beyond what the provider cached
    /// before its next fork would fall out of the lookback.
    pub fn uncached_budget_blocks(&self) -> u32 {
        ANTHROPIC_CACHE_LOOKBACK_BLOCKS.saturating_sub(self.fork_margin_blocks)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(conversation: &str, dir: &str) -> ManagerFeedSpec {
        ManagerFeedSpec {
            role: ManagerFeedRole::Baseline,
            baseline_conversation: conversation.into(),
            state_dir: dir.into(),
            fork_margin_blocks: DEFAULT_FORK_MARGIN_BLOCKS,
            never_warm: false,
        }
    }

    #[test]
    fn the_conversation_is_canonicalized_and_must_be_a_uuid() {
        let valid = spec("6F9A1C2E-1111-4222-8333-944455556666", "/tmp/feed")
            .validated()
            .expect("valid");
        assert_eq!(
            valid.baseline_conversation,
            "6f9a1c2e-1111-4222-8333-944455556666"
        );
        assert!(matches!(
            spec("baseline", "/tmp/feed").validated(),
            Err(InvalidManagerFeedSpec::Conversation(_))
        ));
    }

    #[test]
    fn the_state_dir_must_be_absolute_and_normal() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        assert!(spec(id, "feed").validated().is_err());
        assert!(spec(id, "/tmp/../etc").validated().is_err());
        assert!(spec(id, "/tmp/feed").validated().is_ok());
    }

    #[test]
    fn the_margin_must_leave_room_and_defaults_from_json() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        let mut wide = spec(id, "/tmp/feed");
        wide.fork_margin_blocks = ANTHROPIC_CACHE_LOOKBACK_BLOCKS;
        assert!(matches!(
            wide.validated(),
            Err(InvalidManagerFeedSpec::Margin(_))
        ));
        let parsed: ManagerFeedSpec = serde_json::from_str(&format!(
            r#"{{"role":"fork","baseline_conversation":"{id}","state_dir":"/tmp/feed"}}"#
        ))
        .expect("parses");
        assert_eq!(parsed.role, ManagerFeedRole::Fork);
        assert_eq!(parsed.fork_margin_blocks, DEFAULT_FORK_MARGIN_BLOCKS);
        assert_eq!(parsed.uncached_budget_blocks(), 15);
        assert!(!parsed.never_warm);
    }

    #[test]
    fn a_spec_arrives_as_json_validated_and_canonical() {
        let spec = ManagerFeedSpec::from_json(
            r#"{"role":"baseline","baseline_conversation":"6F9A1C2E-1111-4222-8333-944455556666","state_dir":"/tmp/feed"}"#,
        )
        .expect("valid");
        assert_eq!(
            spec.baseline_conversation,
            "6f9a1c2e-1111-4222-8333-944455556666"
        );
        assert!(ManagerFeedSpec::from_json("{").is_err());
        assert!(
            ManagerFeedSpec::from_json(
                r#"{"role":"fork","baseline_conversation":"x","state_dir":"/tmp/feed"}"#
            )
            .is_err()
        );
    }

    #[test]
    fn the_state_dir_refuses_dot_segments_anywhere() {
        let id = "6f9a1c2e-1111-4222-8333-944455556666";
        for dir in [
            "/tmp/./feed",
            "/tmp/feed/.",
            "/./tmp",
            "/tmp/feed/..",
            "/tmp/../x",
        ] {
            assert!(spec(id, dir).validated().is_err(), "{dir}");
        }
        assert!(spec(id, "/tmp/feed.d/.hidden").validated().is_ok());
    }
}
