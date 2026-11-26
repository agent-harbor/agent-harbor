// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session search wire types (`GET /api/v1/search/sessions`,
//! `GET /api/v1/sessions/{id}/excerpt`).
//!
//! The hit schema is `specs/Federated-Session-Search.md` §5: every hit names
//! its `session_kind`, `agent_harbor` for a session the server holds (recorded
//! live or imported from a native store; a hit carries the session's
//! provenance, its origin host and native id and path, where it has one) and
//! `agent_native` for a native session an executor found in place. The
//! server's index and its ranking are `specs/Fleet-Session-Archive.md` §4.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

/// The `origin_node` of a session that ran on the answering server itself.
pub const SESSION_SEARCH_LOCAL_NODE: &str = "local";

/// The most hits one search returns.
pub const SESSION_SEARCH_MAX_LIMIT: usize = 100;

/// The hits a search returns when it names no limit.
pub const SESSION_SEARCH_DEFAULT_LIMIT: usize = 20;

/// One session that matched a search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "session_kind", rename_all = "snake_case")]
pub enum SessionSearchHit {
    /// A session the server holds: recorded live, or imported.
    AgentHarbor(Box<AgentHarborSessionHit>),
    /// A native session found in place on an executor (not served by the
    /// server's own index; the federated fan-out produces it).
    AgentNative(Box<AgentNativeSessionHit>),
}

impl SessionSearchHit {
    /// The hit's score, in `[0, 1)`.
    pub fn score(&self) -> f32 {
        match self {
            Self::AgentHarbor(hit) => hit.score,
            Self::AgentNative(hit) => hit.score,
        }
    }

    /// The session id the hit names.
    pub fn session_id(&self) -> &str {
        match self {
            Self::AgentHarbor(hit) => &hit.session_id,
            Self::AgentNative(hit) => &hit.session_id,
        }
    }
}

/// An `agent_harbor` hit (`specs/Federated-Session-Search.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentHarborSessionHit {
    pub session_id: String,
    pub task_id: Option<String>,
    pub title: String,
    /// `"local"` for a session that ran on the server itself, else the
    /// executor id it ran on or was imported from.
    pub origin_node: String,
    /// The server the client asked; the server leaves it `None` and the client
    /// names the server it queried.
    pub origin_server: Option<String>,
    pub agent_type: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub matched_snippet: String,
    /// In `[0, 1)`; higher ranks first (`specs/Fleet-Session-Archive.md` §4,
    /// "Ranking").
    pub score: f32,
    /// Whether the session has filesystem snapshots, from its own snapshot
    /// state (`specs/Fleet-Session-Archive.md` §3 "Session properties"):
    /// `false` for a session none was taken of (an imported, direct or
    /// continuation session, until one is).
    pub has_filesystem_snapshots: bool,
    /// The session's provenance, where it has one (an imported session's;
    /// `specs/Fleet-Session-Archive.md` §3): the id the agent gave it, its
    /// native file or store path and the host it was imported from. Absent
    /// otherwise. `working_directory` is any session's whose recording states
    /// one. A hit of a server before FSA10 also carried `imported`, which a
    /// client ignores.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_file_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_hostname: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<String>,
    /// Where the best match was found: `pull_request_call`,
    /// `linked_pull_request`, `user_message`, `assistant_message`, `thinking`,
    /// `tool_call`, `metadata`, `tool_result`, `log` or `urls`; absent when the
    /// query's words are spread over the session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matched_in: Option<String>,
    /// The pull requests the session is linked to (a Claude Code `pr-link`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pull_requests: Vec<String>,
}

/// An `agent_native` hit (`specs/Federated-Session-Search.md` §5).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentNativeSessionHit {
    pub session_id: String,
    /// The agent that wrote the session (`claude-code`, `codex`, …).
    pub source_agent: String,
    pub title: String,
    pub origin_node: String,
    pub origin_server: Option<String>,
    pub node_hostname: String,
    pub native_file_path: String,
    pub working_directory: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
    pub matched_snippet: String,
    pub score: f32,
    pub has_filesystem_snapshots: bool,
    pub resumable: bool,
    pub forkable: bool,
}

/// `GET /api/v1/search/sessions` without `stream=true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSearchResponse {
    pub query: String,
    /// Ranked, best first.
    pub hits: Vec<SessionSearchHit>,
    /// `hits.len()`.
    pub total_hits: usize,
    /// More sessions were candidates than one search verifies; the most
    /// recently updated were searched.
    #[serde(default)]
    pub truncated: bool,
    pub elapsed_ms: u64,
    /// The index features of the store that answered (`words`,
    /// `identifier-parts`, `vocabulary-trigrams`, `full-trigrams`); empty
    /// from a server that predates them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub index_features: Vec<String>,
    /// The parts of the query the store could not serve fully: the hits
    /// are complete for the rest, and these say what may be missing.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unserved: Vec<SessionSearchUnserved>,
    /// Did-you-mean suggestions for query words no session holds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
}

/// A part of a session-search query the store cannot serve fully
/// (`specs/Encrypted-Chat-History-Database.md`, "Index features are
/// configurable").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchUnserved {
    /// The query word.
    pub part: String,
    /// The index feature that would serve it.
    pub needs: String,
    /// What the store did with it and what it cannot find.
    pub reason: String,
}

/// The `progress` event of a streamed search: one node finished
/// (`specs/Federated-Session-Search.md` §3.1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchProgress {
    pub node: String,
    pub status: String,
    pub duration_ms: u64,
}

/// The `done` event of a streamed search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSearchDone {
    pub total_hits: usize,
    pub completed_nodes: usize,
    pub timed_out_nodes: usize,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub truncated: bool,
    /// As [`SessionSearchResponse::index_features`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub index_features: Vec<String>,
    /// As [`SessionSearchResponse::unserved`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unserved: Vec<SessionSearchUnserved>,
    /// As [`SessionSearchResponse::suggestions`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub suggestions: Vec<String>,
}

/// One turn of an excerpt (`GET /api/v1/sessions/{id}/excerpt`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExcerptTurn {
    pub turn_index: u32,
    /// What the turn holds (`user_message`, `tool_call`, `tool_result`, …).
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    pub text: String,
    pub matched: bool,
}

/// The turns around one match.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExcerptWindow {
    pub matched_turn_index: u32,
    /// Where the match is (`created`, `authored`, `observed`).
    pub tier: String,
    /// The whole query occurred as written.
    pub phrase: bool,
    pub turns: Vec<SessionExcerptTurn>,
}

/// `GET /api/v1/sessions/{id}/excerpt?around=<query>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionExcerptResponse {
    pub session_id: String,
    pub query: String,
    pub title: String,
    pub agent_type: String,
    /// How many turns of the session match.
    pub total_matches: usize,
    /// The first matches, in session order.
    pub windows: Vec<SessionExcerptWindow>,
}
