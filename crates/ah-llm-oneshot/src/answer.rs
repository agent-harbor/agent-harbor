// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Reading the answer from an agent's one-shot output, per the table's
//! `output` format. Each format is the agent's own JSON output mode, as
//! measured through `ah <agent> --non-interactive` (fixtures in
//! `tests/fixtures/`).
//!
//! The agent's JSON is looked for, not assumed to be all of standard output:
//! a launch on a pipe can still print `ah`'s own lines after it (agent-harbor
//! issue 2026-12-08 "a one-shot launch on a pipe adds CRLF, a cursor escape
//! and the relay summary to the answer").

use serde_json::Value;

use crate::table::OutputFormat;

/// What an agent's output said.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgentOutput {
    /// The answer text, when the agent gave one.
    pub text: Option<String>,
    /// The agent's own structured answer (Claude Code's `structured_output`
    /// under `--json-schema`), preferred over parsing `text`.
    pub structured: Option<Value>,
    /// The model that answered, when the agent reports it.
    pub model: Option<String>,
    /// The usage, as the agent reports it.
    pub usage: Option<Value>,
    /// The agent's own report of a failed turn.
    pub error: Option<String>,
}

/// Read `stdout` in `format`. `None` when it holds no output of that format
/// at all (an empty or truncated output, or something else entirely).
pub fn read_output(format: OutputFormat, stdout: &str) -> Option<AgentOutput> {
    match format {
        OutputFormat::ClaudeJson => read_claude(stdout),
        OutputFormat::CodexJsonl => read_codex(stdout),
        OutputFormat::GeminiJson => read_gemini(stdout),
        OutputFormat::AgyJson => read_agy(stdout),
    }
}

/// Every JSON object that starts a line of `stdout`, in order. A pretty-printed
/// object is read whole from its first line.
fn json_objects(stdout: &str) -> Vec<Value> {
    let mut found = Vec::new();
    let mut offset = 0;
    for line in stdout.split_inclusive('\n') {
        let start = offset + (line.len() - line.trim_start().len());
        offset += line.len();
        if !stdout[start..].starts_with('{') {
            continue;
        }
        if let Some(Ok(value)) =
            serde_json::Deserializer::from_str(&stdout[start..]).into_iter::<Value>().next()
        {
            if value.is_object() {
                found.push(value);
            }
        }
    }
    found
}

fn string_at<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

/// Claude Code `--output-format json`: one object with `"type": "result"`.
fn read_claude(stdout: &str) -> Option<AgentOutput> {
    let result = json_objects(stdout)
        .into_iter()
        .find(|value| string_at(value, "type") == Some("result"))?;
    let text = string_at(&result, "result").map(str::to_string);
    let error = if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        Some(text.clone().unwrap_or_else(|| {
            string_at(&result, "subtype").unwrap_or("the turn failed").to_string()
        }))
    } else {
        None
    };
    Some(AgentOutput {
        text,
        structured: result.get("structured_output").filter(|v| !v.is_null()).cloned(),
        model: result
            .get("modelUsage")
            .and_then(Value::as_object)
            .and_then(|models| models.keys().next().cloned()),
        usage: result.get("usage").cloned(),
        error,
    })
}

/// Codex `exec --json`: one event per line. The answer is the last completed
/// `agent_message` item; the usage is on `turn.completed`; a failed turn is a
/// `turn.failed` or `error` event.
fn read_codex(stdout: &str) -> Option<AgentOutput> {
    let events = json_objects(stdout);
    if events.is_empty() {
        return None;
    }
    let mut output = AgentOutput::default();
    for event in &events {
        match string_at(event, "type") {
            Some("item.completed") => {
                let item = event.get("item");
                if item.and_then(|item| string_at(item, "type")) == Some("agent_message") {
                    output.text = item.and_then(|item| string_at(item, "text")).map(str::to_string);
                }
            }
            Some("turn.completed") => output.usage = event.get("usage").cloned(),
            Some("turn.failed") => {
                output.error = event
                    .get("error")
                    .and_then(|error| string_at(error, "message"))
                    .map(str::to_string)
                    .or_else(|| Some("the turn failed".to_string()));
            }
            Some("error") => {
                output.error = string_at(event, "message")
                    .map(str::to_string)
                    .or_else(|| Some("the agent reported an error".to_string()));
            }
            _ => {}
        }
    }
    Some(output)
}

/// Gemini CLI `--output-format json`: one object with `response` and
/// `stats.models.<model>`, or `error`.
fn read_gemini(stdout: &str) -> Option<AgentOutput> {
    let object = json_objects(stdout)
        .into_iter()
        .find(|value| value.get("response").is_some() || value.get("error").is_some())?;
    let error = object.get("error").filter(|e| !e.is_null()).map(|error| {
        string_at(error, "message")
            .map(str::to_string)
            .unwrap_or_else(|| error.to_string())
    });
    let models = object.pointer("/stats/models").and_then(Value::as_object);
    Some(AgentOutput {
        text: string_at(&object, "response").map(str::to_string),
        structured: None,
        model: models.and_then(|models| models.keys().next().cloned()),
        usage: models
            .and_then(|models| models.values().next())
            .and_then(|m| m.get("tokens"))
            .cloned(),
        error,
    })
}

/// Antigravity `--output-format json`: one object with `status`, `response`
/// and `usage`.
fn read_agy(stdout: &str) -> Option<AgentOutput> {
    let object = json_objects(stdout)
        .into_iter()
        .find(|value| value.get("status").is_some() && value.get("response").is_some())?;
    let status = string_at(&object, "status").unwrap_or_default();
    Some(AgentOutput {
        text: string_at(&object, "response").map(str::to_string),
        structured: None,
        model: None,
        usage: object.get("usage").cloned(),
        error: (status != "SUCCESS").then(|| format!("agy reported status {status}")),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const CLAUDE: &str = include_str!("../tests/fixtures/claude-2.1.322.stdout");
    const CODEX: &str = include_str!("../tests/fixtures/codex-0.167.1.stdout");
    const GEMINI: &str = include_str!("../tests/fixtures/gemini-0.68.0.stdout");
    const AGY: &str = include_str!("../tests/fixtures/agy-1.5.18.stdout");
    /// What `ah` printed after Claude Code's object on a pipe (the relay's
    /// refusal summary behind a cursor escape, CRLF line ends).
    const AH_TAIL: &str = "\r\n\x1b[?25h[llm-api-proxy] device relay: refused 1 request(s) the agent made: http-intake.logs.us5.datadoghq.com: 1 remote_relay_tunnel_failed (Name or service not known); every tunnel is logged in /tmp/x/relay-tunnels.jsonl\r\n";

    /// Each agent's measured output gives its answer, and the model and
    /// usage where the agent reports them.
    #[test]
    #[serial_test::parallel(env)]
    fn measured_outputs_give_the_answer() {
        let answer = "{\"kind\":\"manager\",\"reason\":\"stub\"}";
        let claude = read_output(OutputFormat::ClaudeJson, CLAUDE).expect("claude");
        assert_eq!(claude.text.as_deref(), Some(answer));
        assert_eq!(claude.model.as_deref(), Some("claude-haiku-5-5"));
        assert_eq!(
            claude.usage.as_ref().and_then(|u| u.get("output_tokens")),
            Some(&json!(2))
        );
        assert_eq!(claude.error, None);

        let codex = read_output(OutputFormat::CodexJsonl, CODEX).expect("codex");
        assert_eq!(codex.text.as_deref(), Some(answer));
        assert_eq!(
            codex.usage.as_ref().and_then(|u| u.get("output_tokens")),
            Some(&json!(1))
        );
        assert_eq!(codex.model, None);

        let gemini = read_output(OutputFormat::GeminiJson, GEMINI).expect("gemini");
        assert_eq!(gemini.text.as_deref(), Some(answer));
        assert_eq!(gemini.model.as_deref(), Some("gemini-3.5-flash-lite"));
        assert_eq!(
            gemini.usage.as_ref().and_then(|u| u.get("total")),
            Some(&json!(2))
        );

        let agy = read_output(OutputFormat::AgyJson, AGY).expect("agy");
        assert!(agy.text.as_deref().is_some_and(|t| t.starts_with(answer)));
        assert_eq!(agy.error, None);
    }

    /// The answer is found when `ah` prints its own lines after the agent's
    /// output, and when other text comes before it.
    #[test]
    #[serial_test::parallel(env)]
    fn ah_lines_around_the_output_are_ignored() {
        let polluted = format!("{}{AH_TAIL}", CLAUDE.trim_end());
        let claude = read_output(OutputFormat::ClaudeJson, &polluted).expect("claude");
        assert_eq!(
            claude.text.as_deref(),
            Some("{\"kind\":\"manager\",\"reason\":\"stub\"}")
        );
        let gemini_after_noise = format!("Loaded cached credentials.\nps://example\n{GEMINI}");
        assert!(read_output(OutputFormat::GeminiJson, &gemini_after_noise).is_some());
    }

    /// No output, or output of another kind, is `None`; a failed turn is the
    /// agent's error.
    #[test]
    #[serial_test::parallel(env)]
    fn failures_are_reported() {
        for format in [
            OutputFormat::ClaudeJson,
            OutputFormat::CodexJsonl,
            OutputFormat::GeminiJson,
            OutputFormat::AgyJson,
        ] {
            assert_eq!(read_output(format, ""), None, "{format:?} on empty output");
            assert_eq!(
                read_output(format, "Error: no\n"),
                None,
                "{format:?} on text"
            );
        }
        let claude_error = r#"{"type":"result","subtype":"error_during_execution","is_error":true,"result":"API Error: 401"}"#;
        let claude = read_output(OutputFormat::ClaudeJson, claude_error).expect("an object");
        assert_eq!(claude.error.as_deref(), Some("API Error: 401"));
        let codex_failed = "{\"type\":\"thread.started\"}\n{\"type\":\"turn.failed\",\"error\":{\"message\":\"stream disconnected\"}}\n";
        let codex = read_output(OutputFormat::CodexJsonl, codex_failed).expect("events");
        assert_eq!(codex.error.as_deref(), Some("stream disconnected"));
        assert_eq!(codex.text, None);
        let agy_failed = r#"{"status":"ERROR","response":""}"#;
        assert_eq!(
            read_output(OutputFormat::AgyJson, agy_failed).and_then(|o| o.error).as_deref(),
            Some("agy reported status ERROR")
        );
        let gemini_failed = r#"{"error":{"type":"ApiError","message":"quota"}}"#;
        assert_eq!(
            read_output(OutputFormat::GeminiJson, gemini_failed)
                .and_then(|o| o.error)
                .as_deref(),
            Some("quota")
        );
    }
}
