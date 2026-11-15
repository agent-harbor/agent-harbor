// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the side-call catalogue (`specs/LLM-Request-Capture.md` LRC-AREQ1,
//! "The side-call catalogue"). No mocks: the requests are the agents' own
//! bodies, captured from their current versions under
//! `tests/fixtures/side-calls/` (the capture method is in each file's
//! `capture` block). Where a test needs a request the capture does not hold, it
//! edits a captured body, and says so in the test.

use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::live_usage::{
    CLAUDE_REQUEST_CLASS_HEADER, RequestRole, classify_request_role, last_user_texts, offers_tools,
    system_texts,
};

/// A captured request: its headers (as the proxy keeps them), its path and its body.
struct Capture {
    headers: Vec<(String, String)>,
    path: String,
    body: Value,
}

fn fixture_file(agent: &str, version: &str, kind: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/side-calls")
        .join(agent)
        .join(version)
        .join(format!("{kind}.json"))
}

fn capture(agent: &str, version: &str, kind: &str) -> Capture {
    let file = fixture_file(agent, version, kind);
    let text = std::fs::read_to_string(&file)
        .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
    let parsed: Value = serde_json::from_str(&text).expect("fixture is JSON");
    let headers = parsed["headers"]
        .as_object()
        .expect("headers object")
        .iter()
        .map(|(name, value)| {
            (
                name.clone(),
                value.as_str().expect("header value").to_string(),
            )
        })
        .collect();
    Capture {
        headers,
        path: parsed["path"].as_str().expect("path").to_string(),
        body: parsed["body"].clone(),
    }
}

fn role_of(capture: &Capture) -> RequestRole {
    classify_request_role(&capture.headers, &capture.path, Some(&capture.body))
}

fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

const CLAUDE_UA: &str = "claude-cli/2.1.322 (external, cli)";

/// The catalogue file parses under its schema, every entry's capture exists
/// and names the same agent and version as the entry's range.
#[test]
fn catalogue_parses_and_each_entry_names_an_existing_capture() {
    let parsed = parse_catalogue(CATALOGUE_JSON).expect("catalogue parses");
    assert_eq!(parsed.schema, CATALOGUE_SCHEMA);
    assert_eq!(parsed.entries.len(), 5);
    for entry in &parsed.entries {
        assert_eq!(
            entry.versions.from, entry.versions.to,
            "{entry:?}: one captured version per entry"
        );
        let file = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(&entry.captured);
        let text = std::fs::read_to_string(&file)
            .unwrap_or_else(|error| panic!("{}: {error}", file.display()));
        let captured: Value = serde_json::from_str(&text).expect("capture is JSON");
        assert_eq!(captured["capture"]["agent"], entry.agent.as_str());
        assert_eq!(captured["capture"]["version"], entry.versions.from.as_str());
        let fixed = entry.text.as_str();
        let found = match entry.place {
            Place::System => system_texts(&captured["body"]),
            Place::LastUser => last_user_texts(&captured["body"]),
        }
        .iter()
        .any(|text| text.trim_start().starts_with(fixed));
        assert!(
            found,
            "{}: its fixed text is not at its place in the capture",
            entry.captured
        );
    }
    assert!(parse_catalogue(&CATALOGUE_JSON.replace(CATALOGUE_SCHEMA, "other.v9")).is_err());
}

/// Every captured side call of a current agent version is `auxiliary`, and the
/// main turn of the same session is `main` (the captures of each agent come
/// from one session: the side call and the main turn in one run).
#[test]
fn each_agents_captured_side_call_is_auxiliary_and_its_main_turn_stays_main() {
    let cases = [
        ("claude-code", "2.1.322", "title", RequestRole::Auxiliary),
        (
            "claude-code",
            "2.1.322",
            "suggestion",
            RequestRole::Auxiliary,
        ),
        ("claude-code", "2.1.322", "main", RequestRole::Main),
        ("codex", "0.167.1", "title", RequestRole::Auxiliary),
        ("codex", "0.167.1", "main", RequestRole::Main),
        ("opencode", "1.19.5", "title", RequestRole::Auxiliary),
        ("opencode", "1.19.5", "main", RequestRole::Main),
        ("opencode", "1.19.5", "compaction", RequestRole::Compaction),
        ("gemini-cli", "0.68.0", "router", RequestRole::Auxiliary),
        ("gemini-cli", "0.68.0", "main", RequestRole::Main),
    ];
    for (agent, version, kind, expected) in cases {
        assert_eq!(
            role_of(&capture(agent, version, kind)),
            expected,
            "{agent} {version} {kind}"
        );
    }
}

/// Claude Code's title carries no `x-claude-code-request-class` header, the case
/// the header-less rule of LRC-AREQ1 used to cover; the catalogue decides it.
#[test]
fn claude_codes_title_is_auxiliary_without_its_hint_headers() {
    let title = capture("claude-code", "2.1.322", "title");
    assert!(
        title
            .headers
            .iter()
            .all(|(name, _)| !name.eq_ignore_ascii_case(CLAUDE_REQUEST_CLASS_HEADER)),
        "the capture carries no request-class header"
    );
    assert_eq!(role_of(&title), RequestRole::Auxiliary);
}

/// Negative control: a tool-less main turn of an agent whose catalogue has
/// an entry (Codex's title) stays `main` (Codex's TUI main turn in the
/// capture offers no tools; the match is by text, not by the lack of tools).
#[test]
fn a_tool_less_main_turn_without_a_matching_entry_stays_main() {
    let codex_main = capture("codex", "0.167.1", "main");
    assert!(
        !offers_tools(&codex_main.body),
        "the capture's main turn is tool-less"
    );
    assert_eq!(role_of(&codex_main), RequestRole::Main);
}

/// Negative control: an agent version outside an entry's range, or another
/// agent, does not match that entry, even with the same fixed text.
#[test]
fn a_catalogued_text_under_another_version_or_agent_stays_main() {
    let title = capture("claude-code", "2.1.322", "title");
    let other_version = headers(&[("user-agent", "claude-cli/2.1.323 (external, cli)")]);
    let other_agent = headers(&[("user-agent", "codex-tui/2.1.322 (external, cli)")]);
    let no_agent = headers(&[]);
    for request_headers in [other_version, other_agent, no_agent] {
        assert_eq!(
            classify_request_role(&request_headers, &title.path, Some(&title.body)),
            RequestRole::Main,
            "{request_headers:?}"
        );
    }
    // The same request under the captured version is auxiliary.
    assert_eq!(
        classify_request_role(
            &headers(&[("user-agent", CLAUDE_UA)]),
            &title.path,
            Some(&title.body)
        ),
        RequestRole::Auxiliary
    );
}

/// Negative control: an entry's tools flag and output limit must both match.
/// Edits the captured title: adding a tool, or changing its `max_tokens`, makes
/// it a request the catalogue does not describe, so it stays `main`.
#[test]
fn the_tools_flag_and_the_output_limit_must_match_the_entry() {
    let title = capture("claude-code", "2.1.322", "title");
    let mut with_tool = title.body.clone();
    with_tool["tools"] = json!([{"name": "Bash", "input_schema": {"type": "object"}}]);
    let mut other_limit = title.body.clone();
    other_limit["max_tokens"] = json!(64);
    for body in [with_tool, other_limit] {
        assert_eq!(
            classify_request_role(
                &headers(&[("user-agent", CLAUDE_UA)]),
                &title.path,
                Some(&body)
            ),
            RequestRole::Main
        );
    }
}

/// Negative control: a main turn whose user text quotes a catalogue signature
/// outside the place the entry names stays `main`. The title's fixed text sits
/// in a system block, so a user message that quotes it, even at its start, does
/// not match; the suggestion's fixed text is only a match at the start of the
/// last user message, so a quote in the middle does not match either. Edits a
/// captured main turn.
#[test]
fn a_main_turn_quoting_a_signature_outside_its_place_stays_main() {
    let main = capture("claude-code", "2.1.322", "main");
    let claude = headers(&[("user-agent", CLAUDE_UA)]);
    let title_text =
        "You are naming a coding session so the user can pick it out of a long list of sessions.";
    let suggestion_text =
        "[SUGGESTION MODE: Suggest what the user might naturally type next into Claude Code.]";

    let mut quotes_title = main.body.clone();
    let last = quotes_title["messages"].as_array().expect("messages").len() - 1;
    quotes_title["messages"][last]["content"] = json!([{"type": "text", "text": title_text}]);
    assert_eq!(
        classify_request_role(&claude, &main.path, Some(&quotes_title)),
        RequestRole::Main,
        "a user message quoting the title's system text"
    );

    let mut quotes_suggestion_inside = main.body.clone();
    quotes_suggestion_inside["messages"][last]["content"] = json!([{"type": "text", "text": format!("Please read this: {suggestion_text} and then answer")}]);
    assert_eq!(
        classify_request_role(&claude, &main.path, Some(&quotes_suggestion_inside)),
        RequestRole::Main,
        "a suggestion signature in the middle of the last user message"
    );
}

/// The versions the User-Agent names: each agent's product token and version.
#[test]
fn the_user_agent_names_the_agent_and_its_numeric_version() {
    let cases = [
        (
            "claude-cli/2.1.322 (external, cli)",
            Some(("claude-code", vec![2, 1, 322])),
        ),
        (
            "codex-tui/0.167.1 (NixOS 26.5.0; x86_64)",
            Some(("codex", vec![0, 167, 1])),
        ),
        (
            "codex_exec/0.167.1 (NixOS)",
            Some(("codex", vec![0, 167, 1])),
        ),
        (
            "opencode/1.19.5 ai-sdk/provider-utils/4.0.23",
            Some(("opencode", vec![1, 19, 5])),
        ),
        (
            "GeminiCLI-tui/0.68.0/gemini-3.1-pro-preview (linux; x64)",
            Some(("gemini-cli", vec![0, 68, 0])),
        ),
        ("claude-cli/2.1.322-beta (external)", None),
        ("curl/8.5.0", None),
    ];
    for (agent, expected) in cases {
        let got = agent_of(&headers(&[("user-agent", agent)]));
        assert_eq!(got, expected, "{agent}");
    }
    assert_eq!(agent_of(&headers(&[])), None);
}
