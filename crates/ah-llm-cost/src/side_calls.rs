// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The side-call catalogue (`specs/LLM-Request-Capture.md` LRC-AREQ1, "The
//! side-call catalogue"): the signatures of the unlabelled auxiliary calls of
//! each agent, the titles, suggestions and routing probes its own prompts
//! send. The data is `side_call_catalogue.json` beside this module; the
//! classifier ([`crate::live_usage::classify_request_role`]) reads it after the
//! agent's own labels and the compaction bodies, and a request that matches no
//! entry stays `main`.
//!
//! An entry matches a request when all of these hold:
//!
//! - the request's `User-Agent` names the entry's agent (see [`agent_of`]) at a
//!   version inside the entry's `versions` range (inclusive, numeric segments);
//! - the entry's `text` is the beginning of a text of the place it names: a
//!   system text block (`"system"`), or a text of the last user message
//!   (`"last_user"`), so a user's own words elsewhere cannot match;
//! - whether the request offers tools equals the entry's `tools` flag;
//! - the request's output limit equals the entry's `max_tokens` (`null` means
//!   the request sets none).
//!
//! Adding an entry is a data change: capture the agent's side call and its
//! main turn in one session from its current version (LRC-AREQ1, "Adding an
//! entry" in the spec; `docs/contributors/recording-agent-archives.md` for the
//! recording method), read the fixed text, the output limit and the tools
//! flag off the capture, store the capture under `tests/fixtures/side-calls/`,
//! add the entry with its `captured` path, and extend
//! `side_calls_tests::each_agents_captured_side_call_is_auxiliary_and_its_main_turn_stays_main`.

use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::Value;

use crate::live_usage::{header, last_user_texts, offers_tools, system_texts};

/// The catalogue as compiled into the crate.
const CATALOGUE_JSON: &str = include_str!("side_call_catalogue.json");

/// The schema tag every catalogue file carries.
pub const CATALOGUE_SCHEMA: &str = "ah-llm-cost.side-call-catalogue.v1";

/// Where an entry's fixed text sits in a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Place {
    /// A system text block (Anthropic `system`, Gemini `systemInstruction`,
    /// Responses `instructions`, a Chat `system` message).
    System,
    /// A text of the request's last user message, the template-fixed
    /// instruction an agent appends to the conversation.
    LastUser,
}

/// The versions an entry was captured from, inclusive.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VersionRange {
    pub from: String,
    pub to: String,
}

/// One unlabelled side call of one agent.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The agent's catalogue name: `claude-code`, `codex`, `opencode`,
    /// `gemini-cli` (see [`agent_of`]).
    pub agent: String,
    /// The versions the entry was captured from.
    pub versions: VersionRange,
    /// Where [`Self::text`] sits.
    pub place: Place,
    /// The fixed text the agent's prompt template puts at the start of the
    /// place.
    pub text: String,
    /// The output limit the request sets (`max_tokens`, `max_completion_tokens`,
    /// `max_output_tokens` or `generationConfig.maxOutputTokens`), `None` when
    /// it sets none.
    pub max_tokens: Option<u64>,
    /// Whether the request offers the model tools.
    pub tools: bool,
    /// What the call is for, read off its prompt (documentation).
    pub purpose: String,
    /// The capture the entry was read from, relative to this crate.
    pub captured: String,
}

/// The parsed catalogue file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Catalogue {
    pub schema: String,
    pub entries: Vec<Entry>,
}

/// The catalogue the classifier reads. The data is compiled in and parsed
/// once; `catalogue_parses` guards it against a bad edit.
pub fn catalogue() -> &'static Catalogue {
    static CATALOGUE: OnceLock<Catalogue> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        parse_catalogue(CATALOGUE_JSON)
            .expect("side_call_catalogue.json is valid (see the catalogue tests)")
    })
}

/// Parses a catalogue file, rejecting an unknown schema.
pub fn parse_catalogue(text: &str) -> Result<Catalogue, String> {
    let parsed: Catalogue = serde_json::from_str(text).map_err(|error| error.to_string())?;
    if parsed.schema != CATALOGUE_SCHEMA {
        return Err(format!("unknown catalogue schema {:?}", parsed.schema));
    }
    Ok(parsed)
}

/// The agent a request's `User-Agent` names, with the version it reports:
/// Claude Code (`claude-cli/2.1.322 (external, cli)`), Codex (`codex-tui/0.167.1`
/// or `codex_exec/0.167.1`), OpenCode (`opencode/1.19.5 ai-sdk/...`) and Gemini
/// CLI (`GeminiCLI-tui/0.68.0/<model> ...`). `None` for any other client.
pub fn agent_of(request_headers: &[(String, String)]) -> Option<(&'static str, Vec<u64>)> {
    let agent = header(request_headers, "user-agent")?;
    let product_and_version = agent.split_whitespace().next()?;
    let (product, rest) = product_and_version.split_once('/')?;
    let version_text = rest.split('/').next()?;
    let name = match product {
        "claude-cli" => "claude-code",
        "codex-tui" | "codex_exec" => "codex",
        "opencode" => "opencode",
        "GeminiCLI" | "GeminiCLI-tui" => "gemini-cli",
        _ => return None,
    };
    Some((name, numeric_version(version_text)?))
}

/// A dotted version as its numeric segments (`2.1.322` is `[2, 1, 322]`);
/// `None` when a segment is not a number.
fn numeric_version(text: &str) -> Option<Vec<u64>> {
    text.split('.').map(|segment| segment.parse::<u64>().ok()).collect()
}

/// The output limit a request sets, in whichever field its dialect names it.
fn output_limit(body: &Value) -> Option<u64> {
    [
        body.get("max_tokens"),
        body.get("max_completion_tokens"),
        body.get("max_output_tokens"),
        body.get("generationConfig").and_then(|config| config.get("maxOutputTokens")),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_u64)
}

fn version_in_range(version: &[u64], range: &VersionRange) -> bool {
    match (numeric_version(&range.from), numeric_version(&range.to)) {
        (Some(from), Some(to)) => from.as_slice() <= version && version <= to.as_slice(),
        _ => false,
    }
}

fn place_starts_with(entry: &Entry, body: &Value) -> bool {
    let texts = match entry.place {
        Place::System => system_texts(body),
        Place::LastUser => last_user_texts(body),
    };
    texts.iter().any(|text| text.trim_start().starts_with(entry.text.as_str()))
}

/// The entry a request matches, if any (see the module documentation).
pub fn matching_entry(
    request_headers: &[(String, String)],
    body: &Value,
) -> Option<&'static Entry> {
    let (agent, version) = agent_of(request_headers)?;
    let offers = offers_tools(body);
    let limit = output_limit(body);
    catalogue().entries.iter().find(|entry| {
        entry.agent == agent
            && version_in_range(&version, &entry.versions)
            && entry.tools == offers
            && entry.max_tokens == limit
            && place_starts_with(entry, body)
    })
}

#[cfg(test)]
#[path = "side_calls_tests.rs"]
mod tests;
