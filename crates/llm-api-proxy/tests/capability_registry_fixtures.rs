// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Agent-Question-Automation **M9** — the authored capability registry is
//! validated against the captured fixtures.
//!
//! Decision 2 (spec §"Fixture-Grounded Capability Registry & Validity (no
//! substitution)"): the per-agent, version-aware capability registry in
//! `ah_scenario_format::agent_question::capabilities` is the SOURCE OF TRUTH, and
//! this test asserts it stays CONSISTENT with every captured
//! `agent-requests/{agent}/{version}/tools.json`. When `tools.json` is absent
//! (e.g. grok, which only captures `request.json`), we fall back to the request
//! body and canonicalize its `tools` array with the same production path
//! (`canonical_tool_definitions`).
//!
//! The consistency contract is: for every captured `(agent, version)`, the
//! registry's claim about whether the agent's genuine question tool is present
//! must match the fixture's actual tool declarations. If a version's fixture
//! contradicts the registry, this test FAILS — prompting a human to update the
//! registry deliberately (that is the whole point of "validated against
//! fixtures").
//!
//! Reuses the ARF-M2 helpers (`extract_question_tool` /
//! `fixture_declares_question_tool`) and mirrors the tracked-tool survey in
//! `question_tools.rs`.

use std::path::{Path, PathBuf};

use ah_scenario_format::agent_question::{QuestionAgent, capabilities, modes};
use llm_api_proxy::scenario::canonical_tool_definitions;
use llm_api_proxy::scenario::question_tools::fixture_declares_question_tool;
use serde_json::Value as JsonValue;

/// Repository root (the crate lives at `<root>/crates/llm-api-proxy`).
fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(|p| p.parent())
        .expect("crate is nested under <root>/crates/llm-api-proxy")
        .to_path_buf()
}

/// The committed canonical fixture root.
fn fixtures_root() -> PathBuf {
    repo_root().join("agent-requests")
}

/// The genuine question tool the registry claims for `(agent, version)`, if any.
fn registry_tool_for(agent: QuestionAgent, version: &str) -> Option<&'static str> {
    capabilities::capability_for(agent, Some(version)).and_then(|c| c.question_tool)
}

/// Read a fixture's canonicalized tool-definition array for one `(agent,
/// version)` directory. Prefers `tools.json` (the canonical artifact); falls back
/// to `request.json` (grok) by canonicalizing its `tools` array through the
/// production capture path. Returns `None` when neither artifact is present or
/// declares a tools array.
fn fixture_tool_definitions(version_dir: &Path) -> Option<JsonValue> {
    let tools_json = version_dir.join("tools.json");
    if tools_json.is_file() {
        let contents = std::fs::read_to_string(&tools_json).ok()?;
        return serde_json::from_str(&contents).ok();
    }
    // Fall back to request.json: canonicalize its `tools` array exactly as the
    // capture path would, so the artifact nuance is handled uniformly.
    let request_json = version_dir.join("request.json");
    if request_json.is_file() {
        let contents = std::fs::read_to_string(&request_json).ok()?;
        let body: JsonValue = serde_json::from_str(&contents).ok()?;
        return canonical_tool_definitions(&body);
    }
    None
}

/// Every captured `(agent, version_dir)` under the fixture root for a registry
/// agent that has a fixture key.
fn captured_versions(agent: QuestionAgent) -> Vec<(String, PathBuf)> {
    let Some(key) = agent.fixture_key() else {
        return Vec::new();
    };
    let agent_dir = fixtures_root().join(key);
    let Ok(entries) = std::fs::read_dir(&agent_dir) else {
        return Vec::new();
    };
    let mut out: Vec<(String, PathBuf)> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .map(|p| (p.file_name().unwrap().to_string_lossy().to_string(), p))
        .collect();
    out.sort();
    out
}

/// The M9 verification test
/// `test_capability_registry_matches_captured_fixtures`.
///
/// For every captured `agent-requests/{agent}/{version}/`, assert the registry's
/// claim about the agent's genuine question-tool presence is consistent with the
/// fixture's actual tool declarations: the registry names a tool for that version
/// IFF the fixture declares it. Handles the tools.json-vs-request.json artifact
/// nuance (grok). Fails on drift.
///
/// @tag agent-question
/// @spec specs/Agent-Question-Automation.md
#[test]
fn test_capability_registry_matches_captured_fixtures() {
    let root = fixtures_root();
    assert!(
        root.join("README.md").exists(),
        "must run against the committed canonical fixture root"
    );

    // Every agent whose fixtures we can inspect must be surveyed. `claude` (the
    // raw-model capture key) is not a registry agent; the registry keys Claude on
    // `claude-code`, so we only survey registry agents' fixture keys here.
    let mut surveyed_any = false;

    for &agent in QuestionAgent::ALL {
        let versions = captured_versions(agent);
        for (version, dir) in versions {
            // Skip captures we cannot interpret (no tools/request artifact, or an
            // `unknown` capture that carries a different, incidental tool set).
            let Some(tools) = fixture_tool_definitions(&dir) else {
                continue;
            };
            surveyed_any = true;

            let registry_tool = registry_tool_for(agent, &version);

            match registry_tool {
                // The registry claims a genuine tool for this version → the
                // fixture MUST declare exactly that tool.
                //
                // ...UNLESS the capture came from a different driver entrypoint
                // than the one the capability is about. A tool missing from an
                // SDK/print-mode capture does NOT establish that the
                // interactive CLI surface lacks it: Claude's 2.1.187-2.1.207
                // `sdk-cli` captures dropped `AskUserQuestion` together with
                // `EnterPlanMode`/`ExitPlanMode`, which reads far more like a
                // mode omission than a removal, and the live `cc_entrypoint=cli`
                // surface at 2.1.272 declares all three. Treating such an
                // absence as drift would force the registry to deny a
                // capability the driven surface genuinely has. Presence still
                // counts in either direction (a declared tool exists), and the
                // proxy reconciles the claim against the LIVE request at
                // playback, failing loudly either way.
                Some(tool_name) if !fixture_declares_question_tool(&tools, tool_name) => {
                    let entrypoint = capture_entrypoint(agent, &version);
                    let foreign = entrypoint
                        .as_deref()
                        .is_some_and(|e| NON_INTERACTIVE_ENTRYPOINTS.contains(&e));
                    assert!(
                        foreign,
                        "REGISTRY DRIFT: registry claims {} ({}) declares `{tool_name}`, \
                         but the captured fixture at {} does NOT (capture entrypoint: {}). \
                         Update the registry \
                         (crates/ah-scenario-format/src/agent_question/capabilities.rs) to \
                         match the capture, or add a version scope excluding this version.",
                        agent.label(),
                        version,
                        dir.display(),
                        entrypoint.as_deref().unwrap_or("unknown"),
                    );
                }
                Some(_) => {}
                // The registry claims NO genuine tool for this version → the
                // fixture must not declare any of the agent's known question
                // tools. Otherwise the registry is understating the capability.
                None => {
                    for candidate in known_tool_names(agent) {
                        assert!(
                            !fixture_declares_question_tool(&tools, candidate),
                            "REGISTRY DRIFT: registry claims {} ({}) has NO genuine question \
                             tool, but the captured fixture at {} declares `{candidate}`. \
                             Update the registry to record this version's capability.",
                            agent.label(),
                            version,
                            dir.display()
                        );
                    }
                }
            }
        }
    }

    assert!(
        surveyed_any,
        "the fixture corpus must contain at least one interpretable capture to validate against"
    );

    // Anchor a few load-bearing ground-truth claims explicitly so a corpus
    // reshuffle cannot silently make the survey vacuous.
    let codex_all = capabilities::capability_for(QuestionAgent::Codex, Some("v0.9.2-acp"));
    assert_eq!(
        codex_all.and_then(|c| c.question_tool),
        Some("request_user_input"),
        "Codex request_user_input must be present in every captured version incl. -acp"
    );
    let claude_acp = capabilities::capability_for(QuestionAgent::Claude, Some("v0.16.1-acp"));
    assert_eq!(
        claude_acp.and_then(|c| c.question_tool),
        None,
        "Claude v0.16.1-acp must NOT claim AskUserQuestion (absent in that capture)"
    );
    let opencode_dropped = capabilities::capability_for(QuestionAgent::OpenCode, Some("1.14.35"));
    assert_eq!(
        opencode_dropped.and_then(|c| c.question_tool),
        None,
        "OpenCode 1.14.35 dropped `question`; registry must not claim it"
    );
    let grok = capabilities::capability_for(QuestionAgent::Grok, Some("0.2.73"));
    assert_eq!(
        grok.and_then(|c| c.question_tool),
        Some("ask_user_question"),
        "Grok 0.2.73 declares ask_user_question (via request.json)"
    );
}

/// The set of question-tool names an agent might declare, used to detect a
/// registry that understates a capability (fixture declares a tool the registry
/// claims is absent).
///
/// Derived from the registry itself
/// (`capabilities::genuine_question_tool_names`) rather than re-listed here, so
/// this survey, the registry and the proxy's playback guard cannot drift into
/// three different ideas of what an agent's question surface is called.
fn known_tool_names(agent: QuestionAgent) -> Vec<&'static str> {
    capabilities::genuine_question_tool_names(agent).collect()
}

/// A non-interactive capture entrypoint: the agent was driven in SDK / print
/// mode, not in the interactive terminal UI Agent Harbor's native-TUI question
/// path drives.
///
/// Claude Code stamps the driver into an `x-anthropic-billing-header` system
/// block (`cc_entrypoint=cli` interactively, `cc_entrypoint=sdk-cli` under the
/// SDK/print path the archive recorder uses). The distinction is NOT in the
/// version string, so no amount of version-axis change-point resolution can
/// recover it — see [`capture_entrypoint`].
const NON_INTERACTIVE_ENTRYPOINTS: &[&str] = &["sdk-cli", "sdk-ts", "sdk-py"];

/// The driver entrypoint a captured request was recorded under, when the agent
/// records one.
///
/// Read from the RECORDED CORPUS request body
/// (`crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/...`), because
/// the committed archive is canonicalized down to the `tools` array and keeps
/// no trace of the session that produced it. `None` for agents that stamp no
/// entrypoint, and for archives whose corpus entry is absent.
fn capture_entrypoint(agent: QuestionAgent, version: &str) -> Option<String> {
    let key = agent.fixture_key()?;
    let request = repo_root()
        .join("crates/llm-api-proxy/tests/fixtures/recorded-agent-requests")
        .join(key)
        .join(version)
        .join("request.json");
    let contents = std::fs::read_to_string(request).ok()?;
    let marker = "cc_entrypoint=";
    let start = contents.find(marker)? + marker.len();
    let rest = &contents[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_')
        .unwrap_or(rest.len());
    Some(rest[..end].to_string())
}

/// The M13 verification test
/// `test_capability_registry_matches_captured_fixtures_full_supported_set`.
///
/// Two invariants over the REALIGNED supported set:
/// 1. Every [`QuestionAgent`] maps to an authoritative [`AgentSoftware`] variant
///    (via `software_key`) whose `has_direct_launcher()` is true — so the
///    question model can never drift off the supported native-launcher agents
///    (Cline/Continue/Aider are gone; Copilot/Qwen/Cursor/Amp are in).
/// 2. The registry stays consistent with every captured fixture across the FULL
///    supported set (the same drift check as M9, but now spanning every agent's
///    `fixture_key`, so a newly-captured Copilot/Qwen/Cursor/Amp/Goose/Gemini
///    fixture that contradicts the registry fails the build).
///
/// @tag agent-question
/// @spec specs/Agent-Question-Automation.md
#[test]
fn test_capability_registry_matches_captured_fixtures_full_supported_set() {
    use ah_domain_types::AgentSoftware;

    // (1) Every QuestionAgent maps to a native-launcher AgentSoftware variant.
    for &agent in QuestionAgent::ALL {
        let key = agent.software_key();
        let software = AgentSoftware::from_str_flexible(key).unwrap_or_else(|| {
            panic!(
                "{} software_key {key:?} does not resolve to an AgentSoftware variant",
                agent.label()
            )
        });
        assert!(
            software.has_direct_launcher(),
            "{} maps to {software:?}, which has no direct `ah <agent>` launcher — the \
             question model must only cover native-launcher agents",
            agent.label()
        );
    }

    // The realignment must have dropped the unsupported editor-extension agents.
    for legacy in ["cline", "continue", "aider"] {
        assert!(
            QuestionAgent::from_name(legacy).is_none(),
            "unsupported agent `{legacy}` must not resolve to a QuestionAgent after M13"
        );
    }
    // ...and added the previously-omitted native agents.
    for added in ["copilot", "qwen", "cursor", "amp"] {
        assert!(
            QuestionAgent::from_name(added).is_some(),
            "realigned agent `{added}` must resolve to a QuestionAgent after M13"
        );
    }

    // (2) Full-supported-set fixture drift check (same contract as M9, every
    // agent's fixture_key). Reuses the shared survey used by the M9 test.
    let root = fixtures_root();
    assert!(
        root.join("README.md").exists(),
        "must run against the committed canonical fixture root"
    );
    for &agent in QuestionAgent::ALL {
        for (version, dir) in captured_versions(agent) {
            let Some(tools) = fixture_tool_definitions(&dir) else {
                continue;
            };
            match registry_tool_for(agent, &version) {
                // See the M9 survey: an absence in a foreign-entrypoint capture
                // is no evidence about the surface the capability describes.
                Some(tool_name) => assert!(
                    fixture_declares_question_tool(&tools, tool_name)
                        || capture_entrypoint(agent, &version)
                            .as_deref()
                            .is_some_and(|e| NON_INTERACTIVE_ENTRYPOINTS.contains(&e)),
                    "REGISTRY DRIFT ({}, {version}): registry claims `{tool_name}` but the \
                     fixture at {} does not declare it",
                    agent.label(),
                    dir.display()
                ),
                None => {
                    for candidate in known_tool_names(agent) {
                        assert!(
                            !fixture_declares_question_tool(&tools, candidate),
                            "REGISTRY DRIFT ({}, {version}): registry claims NO tool but the \
                             fixture at {} declares `{candidate}`",
                            agent.label(),
                            dir.display()
                        );
                    }
                }
            }
        }
    }
}

/// The committed Claude corpus is entirely NON-INTERACTIVE, so it cannot by
/// itself settle what the interactive CLI surface offers — and this test says
/// so out loud instead of leaving it to be rediscovered.
///
/// Claude Code stamps its driver into the request (`cc_entrypoint=cli`
/// interactively, `cc_entrypoint=sdk-cli` under the SDK/print path). Every
/// archive the recorder has produced is `sdk-cli` (the ACP build is `sdk-ts`),
/// while Agent Harbor's native-TUI question path drives `cli`. That axis is not
/// in the version string, so change-point resolution down the version axis can
/// never recover it; the registry's Claude descriptor is therefore grounded on
/// first-hand evidence from the DRIVEN surface, and the proxy reconciles it
/// against each live request rather than trusting the corpus alone.
///
/// If this starts failing because a `cli` capture has landed, that is good
/// news and a deliberate review point: re-ground the Claude entry on it and
/// narrow this assertion to the archives that remain non-interactive.
///
/// @tag agent-question
/// @spec specs/Agent-Question-Automation.md
#[test]
fn test_claude_archives_are_all_non_interactive_captures() {
    let mut surveyed = 0usize;
    for (version, dir) in captured_versions(QuestionAgent::Claude) {
        let Some(entrypoint) = capture_entrypoint(QuestionAgent::Claude, &version) else {
            // No recorded corpus entry for this archive: nothing to classify.
            continue;
        };
        surveyed += 1;
        assert!(
            NON_INTERACTIVE_ENTRYPOINTS.contains(&entrypoint.as_str()),
            "{} ({version}, {}) was captured with cc_entrypoint={entrypoint}, which IS the \
             interactive surface the native-TUI question path drives. Re-ground the Claude \
             entry in crates/ah-scenario-format/src/agent_question/capabilities.rs on this \
             capture and narrow this assertion to the archives that remain non-interactive.",
            QuestionAgent::Claude.label(),
            dir.display(),
        );
    }
    assert!(
        surveyed > 0,
        "no Claude archive carries a recorded capture entrypoint — the entrypoint axis has \
         stopped being observable, so the guard above is vacuous"
    );
}

/// The CM1 verification test `test_capability_model_consistent_with_captured_fixtures`.
///
/// The mode-aware `(agent, version, mode)` model must stay consistent with the
/// captured fixtures: whenever a captured fixture declares an agent's genuine
/// question tool, SOME mode in the mode model must list that tool AND expose it
/// as `question_available` in that mode. This ties the mode axis to the same
/// ground truth as the flat registry (which the drift check above already pins),
/// so a captured tool can never silently be missing from the mode model.
///
/// @tag agent-question
/// @spec specs/Agent-Capability-Model.md
#[test]
fn test_capability_model_consistent_with_captured_fixtures() {
    let root = fixtures_root();
    assert!(
        root.join("README.md").exists(),
        "must run against the committed canonical fixture root"
    );

    for &agent in QuestionAgent::ALL {
        // Every supported agent has at least a default mode.
        assert!(
            modes::mode_descriptor(agent, None, modes::DEFAULT_MODE).is_some(),
            "{} must have a default mode in the mode-aware model",
            agent.label()
        );

        for (version, dir) in captured_versions(agent) {
            let Some(tools) = fixture_tool_definitions(&dir) else {
                continue;
            };
            // Whatever genuine tool the REGISTRY claims for this version (already
            // fixture-validated) must be surfaced by SOME mode in the mode model,
            // marked question_available there.
            if let Some(tool) = registry_tool_for(agent, &version) {
                assert!(
                    fixture_declares_question_tool(&tools, tool),
                    "precondition: registry tool must be in the fixture ({}, {version})",
                    agent.label()
                );
                let listed_and_available = modes::modes_for(agent, Some(&version))
                    .any(|d| d.facets.tools.contains(&tool) && d.facets.question_available);
                assert!(
                    listed_and_available,
                    "MODE-MODEL DRIFT ({}, {version}): fixture declares `{tool}` but no mode \
                     lists it as an available question tool. Update the mode-aware model \
                     (crates/ah-scenario-format/src/agent_question/modes.rs).",
                    agent.label()
                );
            }
        }
    }
}

// ── Muse Code (Muse-Build-Integration M1) ───────────────────────────────────
//
// `agent-requests/muse/` is not surveyed by the registry tests above yet:
// `QuestionAgent::Muse` arrives in that campaign's M8. Until then the fixtures
// are guarded on their own: they were captured from the real `muse` binary
// (scripts/muse_capture_server.py), so the one thing that must hold before they
// are trusted is that nothing from the capturing machine came along.

/// The prompt every committed Muse capture sends (`DEFAULT_PROMPT` in
/// `scripts/muse_capture_server.py`). Invented; a capture that carries any
/// other user text is not one the harness produced.
const MUSE_CAPTURE_PROMPT: &str = "Reply with the single word OK";

/// Object keys that carry credentials or identify an account. A request body,
/// tool schema or catalog row with one of these keys is not a fixture (Muse
/// and ZCode captures alike).
const CAPTURE_FORBIDDEN_KEYS: &[&str] = &[
    "authorization",
    "proxy-authorization",
    "cookie",
    "set-cookie",
    "x-api-key",
    "api_key",
    "apikey",
    "access_token",
    "refresh_token",
    "id_token",
    "account_id",
    "accountid",
    "user_id",
    "userid",
    "fbid",
    "email",
];

/// Every file below `dir`, recursively, in a stable order.
fn files_below(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let entries = std::fs::read_dir(&next)
            .unwrap_or_else(|e| panic!("cannot list {}: {e}", next.display()));
        for entry in entries {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                pending.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

/// Every object key and every string leaf of a JSON value.
fn keys_and_strings<'a>(value: &'a JsonValue, keys: &mut Vec<&'a str>, strings: &mut Vec<&'a str>) {
    match value {
        JsonValue::String(s) => strings.push(s),
        JsonValue::Array(items) => {
            for item in items {
                keys_and_strings(item, keys, strings);
            }
        }
        JsonValue::Object(map) => {
            for (key, item) in map {
                keys.push(key);
                keys_and_strings(item, keys, strings);
            }
        }
        _ => {}
    }
}

/// Every file in `files` (a captured agent's fixtures) parses as JSON and
/// carries no bearer token, cookie, e-mail address, credential or account
/// key, or absolute home/temp path of the capturing machine.
fn assert_capture_files_redacted(files: &[PathBuf]) {
    use regex::Regex;

    let bearer = Regex::new(r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}").expect("regex");
    let jwt = Regex::new(r"\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}").expect("regex");
    let cookie = Regex::new(r"(?i)\b(?:set-)?cookie:\s*\S").expect("regex");
    let email = Regex::new(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}")
        .expect("regex");
    // Absolute temp roots that name the capturing machine: macOS per-user
    // temp directories and their /private aliases. Home directories are the
    // shared recorder rule (`personal_content_findings`) below.
    let machine_temp = Regex::new(r"/var/folders/|/private/var/|/private/tmp/").expect("regex");
    // The developer's own home and temp directory, literally, whatever their
    // layout (catches a home outside /home and /Users, e.g. a CI runner's).
    let mut local_paths: Vec<String> = Vec::new();
    for dir in [
        std::env::var("HOME").ok().map(PathBuf::from),
        Some(std::env::temp_dir()),
    ]
    .into_iter()
    .flatten()
    {
        let text = dir.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
        if text.len() > 1 {
            local_paths.push(text);
        }
    }

    for file in files {
        let shown = file.strip_prefix(repo_root()).unwrap_or(file).display().to_string();
        let contents =
            std::fs::read_to_string(file).unwrap_or_else(|e| panic!("{shown}: cannot read: {e}"));
        let value: JsonValue = serde_json::from_str(&contents)
            .unwrap_or_else(|e| panic!("{shown}: not valid JSON: {e}"));

        let findings = llm_api_proxy::request_recorder::personal_content_findings(&value);
        assert!(
            findings.is_empty(),
            "{shown}: capturing-machine content: {findings:?}"
        );

        let (mut keys, mut strings) = (Vec::new(), Vec::new());
        keys_and_strings(&value, &mut keys, &mut strings);
        for key in keys {
            assert!(
                !CAPTURE_FORBIDDEN_KEYS.contains(&key.to_ascii_lowercase().as_str()),
                "{shown}: carries a credential/account key `{key}`"
            );
        }
        for text in strings {
            for (rule, re) in [
                ("bearer token", &bearer),
                ("JWT", &jwt),
                ("cookie header", &cookie),
                ("e-mail address", &email),
                ("machine temp path", &machine_temp),
            ] {
                if let Some(found) = re.find(text) {
                    panic!("{shown}: carries a {rule}: {:?}", found.as_str());
                }
            }
            for local in &local_paths {
                assert!(
                    !text.contains(local.as_str()),
                    "{shown}: carries the local path {local}"
                );
            }
        }
    }
}

/// The Muse M1 verification test `test_muse_agent_request_fixtures_are_redacted`.
///
/// Every file under `agent-requests/muse/` parses as JSON and carries no bearer
/// token, cookie, e-mail address, account identifier or absolute home/temp
/// path; the request's only user text is the invented capture prompt; and
/// `tools.json` is exactly the canonical tool set of the committed
/// `request.json`, so the two cannot come from different captures.
///
/// @tag agent-question
/// @spec specs/3rd-Party-Agents/Muse.md
#[test]
fn test_muse_agent_request_fixtures_are_redacted() {
    let muse_root = fixtures_root().join("muse");
    let files = files_below(&muse_root);
    for required in [
        "1.4.8/tools.json",
        "1.4.8/request.json",
        "1.4.8/models.json",
    ] {
        assert!(
            files.contains(&muse_root.join(required)),
            "agent-requests/muse/{required} is missing (found {files:?})"
        );
    }

    assert_capture_files_redacted(&files);

    // The request's user text is the invented capture prompt and nothing else.
    let request: JsonValue = serde_json::from_str(
        &std::fs::read_to_string(muse_root.join("1.4.8/request.json")).expect("request.json"),
    )
    .expect("request.json parses");
    let user_texts: Vec<&str> = request["input"]
        .as_array()
        .expect("request.json has an `input` array (Responses API)")
        .iter()
        .filter(|item| item["role"] == "user")
        .map(|item| item["content"].as_str().expect("user content is a string"))
        .collect();
    assert_eq!(user_texts, [MUSE_CAPTURE_PROMPT], "request.json user input");

    // tools.json is the canonical tool set of request.json.
    let tools: JsonValue = serde_json::from_str(
        &std::fs::read_to_string(muse_root.join("1.4.8/tools.json")).expect("tools.json"),
    )
    .expect("tools.json parses");
    assert_eq!(
        Some(&tools),
        canonical_tool_definitions(&request).as_ref(),
        "agent-requests/muse/1.4.8/tools.json is not the canonical tool set of request.json; \
         regenerate both with scripts/muse_capture_server.py capture"
    );
    assert!(
        fixture_declares_question_tool(&tools, "request_user_input"),
        "the 1.4.8 capture (exec --user-input-auto-resolve) declares request_user_input"
    );
}

// ── ZCode (Zai-ZCode-Integration M6) ────────────────────────────────────────
//
// `agent-requests/zcode/` is not surveyed by the registry tests above yet:
// `QuestionAgent::Zcode` arrives with the campaign's question-automation
// milestone. The capture was taken from the real `zcode` 0.18.0 (tag v4.0.0)
// against a local Anthropic responder in a throwaway home, and normalized
// (home `/home/user`, working directory `/workspace`, no `metadata`).

/// The ZCode version the committed capture comes from.
const ZCODE_FIXTURE_VERSION: &str = "0.18.0";

/// The ZCode M6 fixture test `test_zcode_agent_request_fixture_matches_tool_profile`.
///
/// The committed `tools.json` and the corpus `request.json` it was
/// canonicalized from carry nothing from the capturing machine; `tools.json`
/// is exactly the canonical tool set of that request; it declares ZCode's
/// genuine `AskUserQuestion`; and the scenario tool profile's ZCode tool set
/// ([`llm_api_proxy::scenario::tool_profiles::ZCODE_TOOLS`]) is exactly the
/// first-party (non-MCP) tools of the capture, so a ZCode upgrade that adds,
/// renames or drops a tool fails here until the profile follows.
///
/// @spec specs/3rd-Party-Agents/Zai-ZCode.md
#[test]
fn test_zcode_agent_request_fixture_matches_tool_profile() {
    let tools_path = fixtures_root().join("zcode").join(ZCODE_FIXTURE_VERSION).join("tools.json");
    let request_path = repo_root()
        .join("crates/llm-api-proxy/tests/fixtures/recorded-agent-requests/zcode")
        .join(ZCODE_FIXTURE_VERSION)
        .join("request.json");
    assert_capture_files_redacted(&[tools_path.clone(), request_path.clone()]);

    let read = |path: &Path| -> JsonValue {
        serde_json::from_str(
            &std::fs::read_to_string(path)
                .unwrap_or_else(|e| panic!("{}: cannot read: {e}", path.display())),
        )
        .unwrap_or_else(|e| panic!("{}: not valid JSON: {e}", path.display()))
    };
    let tools = read(&tools_path);
    let request = read(&request_path);
    assert_eq!(
        Some(&tools),
        canonical_tool_definitions(&request).as_ref(),
        "agent-requests/zcode/{ZCODE_FIXTURE_VERSION}/tools.json is not the canonical tool set \
         of its corpus request.json; regenerate it with \
         `just record-agent-archive zcode {ZCODE_FIXTURE_VERSION}`"
    );
    assert!(
        fixture_declares_question_tool(&tools, "AskUserQuestion"),
        "ZCode {ZCODE_FIXTURE_VERSION} declares AskUserQuestion"
    );

    let mut declared: Vec<&str> = tools
        .as_array()
        .expect("tools.json is an array")
        .iter()
        .map(|tool| tool["name"].as_str().expect("every tool has a name"))
        .filter(|name| !name.starts_with("mcp__"))
        .collect();
    declared.sort_unstable();
    let mut profile = llm_api_proxy::scenario::tool_profiles::ZCODE_TOOLS.to_vec();
    profile.sort_unstable();
    assert_eq!(
        profile, declared,
        "the ZCode tool profile must list exactly the capture's first-party tools"
    );
}
