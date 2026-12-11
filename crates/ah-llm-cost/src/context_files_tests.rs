// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The per-agent file extractors over captured requests
//! (`just test-rust-package ah-llm-cost context_files`; LRC-AREQ4, "File
//! attribution"; milestone M4).
//!
//! No mocks. The fixtures under `tests/fixtures/context-requests/` are the
//! requests the agents' current versions sent (Claude Code 2.1.312, Codex
//! 0.165.0, OpenCode 1.19.4) to a replay provider that answered each turn with
//! scripted tool calls, so the agent ran its own tools against a real project
//! directory (`/tmp/ctxcap/project`: `src/a.rs` of 120 lines, `src/b.rs` of 30,
//! a notebook, `CLAUDE.md` and `AGENTS.md`) and sent the results back: each
//! fixture is the request of the last scripted turn, whose conversation holds
//! every earlier call and result. The replay provider is a fifty-line server
//! that records each request and answers the Anthropic Messages, OpenAI
//! Responses or Chat Completions stream; the agents ran with an empty `HOME`
//! and no credentials of the machine (the fixtures carry nothing of it, which
//! a test below checks). Every fixture holds at least two files, a tool no extractor knows (`Bash`,
//! `echo`) and its result. The expected ranges are written into the tests from
//! the scripted tool calls' own arguments (`offset`/`limit`, `sed -n 'A,Bp'`,
//! `head -n N`), never computed by the extractor.
//!
//! The negative controls derive a request from a captured one by the change an
//! agent's own mechanisms make (a compaction drops a call and its result;
//! context editing replaces a result with its placeholder
//! `[Old tool result content cleared]`, read off Claude Code 2.1.312's
//! bundle), because forcing those states out of a real agent needs a
//! conversation long enough to trigger them.

use std::collections::BTreeSet;
use std::path::PathBuf;

use serde_json::Value;

use super::*;
use crate::context_request::RequestSections;
use crate::test_log::TestLog;
use crate::usage::UsageDialect;

fn fixture(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/context-requests")
        .join(name);
    let text =
        std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
    serde_json::from_str(&text).expect("a JSON fixture")
}

const CLAUDE: &str = "claude-code-2.1.312-sdk-tools-turn4.json";
const CLAUDE_MENTION: &str = "claude-code-2.1.312-sdk-mention.json";
const CODEX: &str = "codex-0.165.0-exec-command-turn4.json";
const OPENCODE: &str = "opencode-1.19.4-openai-compatible-turn5.json";

fn sections(agent: Agent, request: &Value) -> RequestSections {
    let dialect = match agent {
        Agent::ClaudeCode => UsageDialect::AnthropicMessages,
        Agent::Codex => UsageDialect::OpenAiResponses,
        Agent::OpenCode => UsageDialect::OpenAiChatCompletions,
        Agent::Other => UsageDialect::Unknown,
    };
    RequestSections::from_request(dialect, request).expect("a request of a known dialect")
}

fn run(agent: Agent, request: &Value) -> Extraction {
    extract(agent, &sections(agent, request))
}

fn file<'a>(extraction: &'a Extraction, path: &str) -> &'a FileContext {
    extraction.files.iter().find(|file| file.path == path).unwrap_or_else(|| {
        panic!(
            "{path} is not listed; the files are {:?}",
            extraction.files.iter().map(|f| &f.path).collect::<Vec<_>>()
        )
    })
}

fn ranges(file: &FileContext) -> Vec<(u32, u32)> {
    file.ranges
        .as_ref()
        .map(|ranges| ranges.iter().map(|r| (r.start, r.end)).collect())
        .unwrap_or_default()
}

fn access(file: &FileContext) -> Vec<&'static str> {
    file.access.iter().map(|a| a.as_str()).collect()
}

const PROJECT: &str = "/tmp/ctxcap/project";

/// Drop, from a request of any dialect, the tool calls `drop` selects and the
/// results that answer them (what a compaction does to the calls it
/// summarises).
fn without_calls(request: &Value, drop: impl Fn(&str, &Value) -> bool) -> Value {
    let mut request = request.clone();
    let mut dropped: BTreeSet<String> = BTreeSet::new();
    // Anthropic: `tool_use` blocks; OpenAI Responses: `function_call` items;
    // Chat: `tool_calls` of assistant messages.
    if let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages.iter_mut() {
            if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                blocks.retain(|block| {
                    let is_call = block.get("type").and_then(Value::as_str) == Some("tool_use");
                    let name = block.get("name").and_then(Value::as_str).unwrap_or_default();
                    if is_call && drop(name, &block["input"]) {
                        dropped.insert(block["id"].as_str().unwrap_or_default().to_string());
                        false
                    } else {
                        true
                    }
                });
            }
            if let Some(calls) = message.get_mut("tool_calls").and_then(Value::as_array_mut) {
                calls.retain(|call| {
                    let name = call["function"]["name"].as_str().unwrap_or_default();
                    let input: Value = serde_json::from_str(
                        call["function"]["arguments"].as_str().unwrap_or("{}"),
                    )
                    .unwrap_or(Value::Null);
                    if drop(name, &input) {
                        dropped.insert(call["id"].as_str().unwrap_or_default().to_string());
                        false
                    } else {
                        true
                    }
                });
            }
        }
    }
    if let Some(items) = request.get_mut("input").and_then(Value::as_array_mut) {
        items.retain(|item| {
            if item.get("type").and_then(Value::as_str) == Some("function_call") {
                let name = item["name"].as_str().unwrap_or_default();
                let input: Value = serde_json::from_str(item["arguments"].as_str().unwrap_or("{}"))
                    .unwrap_or(Value::Null);
                if drop(name, &input) {
                    dropped.insert(item["call_id"].as_str().unwrap_or_default().to_string());
                    return false;
                }
            }
            true
        });
    }
    // The results of the dropped calls go with them.
    if let Some(messages) = request.get_mut("messages").and_then(Value::as_array_mut) {
        for message in messages.iter_mut() {
            if let Some(blocks) = message.get_mut("content").and_then(Value::as_array_mut) {
                blocks.retain(|block| {
                    block.get("type").and_then(Value::as_str) != Some("tool_result")
                        || !dropped.contains(block["tool_use_id"].as_str().unwrap_or_default())
                });
            }
        }
        messages.retain(|m| {
            m.get("role").and_then(Value::as_str) != Some("tool")
                || !dropped.contains(m["tool_call_id"].as_str().unwrap_or_default())
        });
    }
    if let Some(items) = request.get_mut("input").and_then(Value::as_array_mut) {
        items.retain(|item| {
            item.get("type").and_then(Value::as_str) != Some("function_call_output")
                || !dropped.contains(item["call_id"].as_str().unwrap_or_default())
        });
    }
    request
}

/// Replace the result of every call `select` names with `placeholder`.
fn with_placeholder(
    request: &Value,
    select: impl Fn(&str, &Value) -> bool,
    placeholder: &str,
) -> Value {
    let mut request = request.clone();
    let mut chosen: BTreeSet<String> = BTreeSet::new();
    for message in request["messages"].as_array().into_iter().flatten() {
        for block in message["content"].as_array().into_iter().flatten() {
            if block["type"] == "tool_use"
                && select(block["name"].as_str().unwrap_or_default(), &block["input"])
            {
                chosen.insert(block["id"].as_str().unwrap_or_default().to_string());
            }
        }
    }
    for message in request["messages"].as_array_mut().into_iter().flatten() {
        for block in message["content"].as_array_mut().into_iter().flatten() {
            if block["type"] == "tool_result"
                && chosen.contains(block["tool_use_id"].as_str().unwrap_or_default())
            {
                block["content"] = Value::String(placeholder.to_string());
            }
        }
    }
    request
}

// ---------------------------------------------------------------------------
// Claude Code
// ---------------------------------------------------------------------------

#[test]
fn context_files_claude_code_reads_with_offset_and_limit_merge_into_one_sorted_range_list() {
    let mut log = TestLog::new("context_files_claude_code_reads");
    let extraction = run(Agent::ClaudeCode, &fixture(CLAUDE));
    log.line(format!("{extraction:#?}"));

    // The scripted calls: Read a.rs offset 10 limit 20, then Read a.rs offset
    // 40 limit 10: the lines 10-29 and 40-49, one file, two calls, sorted.
    let a = file(&extraction, &format!("{PROJECT}/src/a.rs"));
    assert_eq!(ranges(a), [(10, 29), (40, 49)]);
    assert_eq!(a.calls, 2);
    assert_eq!(access(a), ["read"]);
    assert_eq!(a.fragments.len(), 2, "both reads occupy the context");

    // The scripted `Read` of b.rs with no offset prints its 30 lines and the
    // empty 31st line Claude Code numbers after the file's final newline (the
    // numbers its result prints are the range); the later `Edit` adds its
    // access and its strings to the same file.
    let b = file(&extraction, &format!("{PROJECT}/src/b.rs"));
    assert_eq!(ranges(b), [(1, 31)]);
    assert_eq!(access(b), ["read", "edit"]);
    assert_eq!(b.calls, 2);

    // `Write` names the whole file: the three lines of the scripted content.
    let written = file(&extraction, &format!("{PROJECT}/notes2.md"));
    assert_eq!(ranges(written), [(1, 3)]);
    assert_eq!(access(written), ["write"]);

    // The notebook: read (its cells print no line numbers) and edited.
    let notebook = file(&extraction, &format!("{PROJECT}/analysis.ipynb"));
    assert_eq!(access(notebook), ["read", "edit"]);
    assert_eq!(notebook.ranges, None);
    assert_eq!(notebook.calls, 2);

    // `Grep` (content mode with line numbers) and `Glob` name the sources as
    // the agent gave them (relative), apart from the absolute paths above.
    let searched = file(&extraction, "src/b.rs");
    assert_eq!(access(searched), ["search", "list"]);
    assert!(
        ranges(searched).contains(&(1, 1)) && ranges(searched).contains(&(10, 19)),
        "the `fn beta_1` matches are lines 1 and 10-19: {:?}",
        ranges(searched)
    );
    let listed = file(&extraction, "src/a.rs");
    assert_eq!(access(listed), ["list"]);
    assert_eq!(listed.ranges, None);

    // The CLAUDE.md the harness injected is a memory file with no range.
    let memory = file(&extraction, &format!("{PROJECT}/CLAUDE.md"));
    assert_eq!(access(memory), ["memory"]);
    assert_eq!(memory.ranges, None);
    assert!(
        extraction.memory_items.len() == 1,
        "the memory reminder is one text item"
    );

    // The fixture's tool no extractor knows: `Bash`. Its result is counted, is
    // attributed to no file, and none of its text is in any file's fragments.
    let bash = extraction
        .tool_results
        .iter()
        .find(|result| result.tool == "Bash")
        .expect("the Bash result");
    assert!(!bash.attributed);
    assert!(bash.text.contains("hello-from-bash"));
    assert!(
        extraction
            .files
            .iter()
            .flat_map(|f| &f.fragments)
            .all(|fragment| !fragment.contains("hello-from-bash")),
        "an unknown tool's result is in no file"
    );
}

#[test]
fn context_files_claude_code_mentions_are_files_with_the_injected_lines() {
    let extraction = run(Agent::ClaudeCode, &fixture(CLAUDE_MENTION));
    // `Summarize @src/b.rs please`: Claude Code injected a `Read` of it (the
    // project's b.rs has 30 lines, and the injected result numbers the empty
    // 31st line after the final newline as the `Read` tool does) and the
    // project's memory file.
    let b = file(&extraction, &format!("{PROJECT}/src/b.rs"));
    assert_eq!(access(b), ["mention"]);
    assert_eq!(ranges(b), [(1, 31)]);
    assert_eq!(b.calls, 1);
    assert_eq!(b.fragments.len(), 2, "the call and its result reminders");
    assert!(extraction.files.iter().any(|f| f.path.ends_with("CLAUDE.md")));
}

#[test]
fn context_files_claude_code_a_read_dropped_by_a_compaction_lists_nothing() {
    // Both reads of a.rs and their results are gone (a compaction summarised
    // them): the file is not listed, and neither read is a tool result.
    let request = without_calls(&fixture(CLAUDE), |name, input| {
        name == "Read" && input["file_path"].as_str().is_some_and(|p| p.ends_with("src/a.rs"))
    });
    let extraction = run(Agent::ClaudeCode, &request);
    assert!(
        extraction.files.iter().all(|f| f.path != format!("{PROJECT}/src/a.rs")),
        "a.rs was dropped: {:?}",
        extraction.files.iter().map(|f| &f.path).collect::<Vec<_>>()
    );
    // What the compaction kept is still attributed.
    assert_eq!(
        ranges(file(&extraction, &format!("{PROJECT}/src/b.rs"))),
        [(1, 31)]
    );

    // A result whose call was dropped (the call is gone, the result stayed)
    // attributes nothing: its file is not known.
    let mut orphaned = fixture(CLAUDE);
    for message in orphaned["messages"].as_array_mut().expect("messages") {
        if let Some(blocks) = message["content"].as_array_mut() {
            blocks.retain(|block| !(block["type"] == "tool_use" && block["name"] == "Read"));
        }
    }
    let extraction = run(Agent::ClaudeCode, &orphaned);
    assert!(
        extraction.files.iter().all(|f| !f.access.contains(&Access::Read)),
        "reads whose calls are gone are not attributed"
    );
    assert!(extraction.tool_results.iter().any(|r| r.tool == "unknown" && !r.attributed));
}

#[test]
fn context_files_claude_code_a_placeholder_result_lists_nothing() {
    let placeholder = CLAUDE_CLEARED_RESULT;
    // Context editing cleared the results of both reads of a.rs.
    let request = with_placeholder(
        &fixture(CLAUDE),
        |name, input| {
            name == "Read" && input["file_path"].as_str().is_some_and(|p| p.ends_with("src/a.rs"))
        },
        placeholder,
    );
    let extraction = run(Agent::ClaudeCode, &request);
    assert!(
        extraction.files.iter().all(|f| f.path != format!("{PROJECT}/src/a.rs")),
        "a placeholder holds no file content"
    );
    // The placeholder results are still tool results, unattributed.
    assert_eq!(
        extraction
            .tool_results
            .iter()
            .filter(|r| r.text == placeholder && !r.attributed)
            .count(),
        2
    );

    // Clearing only the second read leaves the first one's range.
    let request = with_placeholder(
        &fixture(CLAUDE),
        |name, input| name == "Read" && input["offset"] == 40,
        placeholder,
    );
    let extraction = run(Agent::ClaudeCode, &request);
    let a = file(&extraction, &format!("{PROJECT}/src/a.rs"));
    assert_eq!(ranges(a), [(10, 29)]);
    assert_eq!(a.calls, 1);

    // Any short bracketed note is a placeholder, a file's own text is not.
    assert!(is_placeholder("[output omitted]"));
    assert!(!is_placeholder("1\tfn main() {}"));
}

#[test]
fn context_files_claude_code_an_unknown_tools_result_is_other_and_in_no_file() {
    let extraction = run(Agent::ClaudeCode, &fixture(CLAUDE));
    let unattributed: Vec<&str> = extraction
        .tool_results
        .iter()
        .filter(|r| !r.attributed)
        .map(|r| r.tool.as_str())
        .collect();
    assert_eq!(
        unattributed,
        ["Bash"],
        "only the Bash result is unattributed"
    );

    // A tool shape the extractor does not know (an `Edit` whose result is an
    // error, a `Read` of an unknown input shape) attributes nothing either.
    let mut request = fixture(CLAUDE);
    for message in request["messages"].as_array_mut().expect("messages") {
        for block in message["content"].as_array_mut().into_iter().flatten() {
            if block["type"] == "tool_use" && block["name"] == "Write" {
                block["name"] = Value::String("FutureTool".into());
            }
        }
    }
    let extraction = run(Agent::ClaudeCode, &request);
    assert!(extraction.files.iter().all(|f| f.path != format!("{PROJECT}/notes2.md")));
    assert!(extraction.tool_results.iter().any(|r| r.tool == "FutureTool" && !r.attributed));
}

#[test]
fn context_files_claude_code_a_failed_edit_is_not_attributed() {
    // The scripted `Edit` of the earlier fixture runs succeeded; an error
    // result (`<tool_use_error>`, `is_error`) holds no file content.
    let mut request = fixture(CLAUDE);
    for message in request["messages"].as_array_mut().expect("messages") {
        for block in message["content"].as_array_mut().into_iter().flatten() {
            if block["type"] == "tool_result"
                && block["content"]
                    .as_str()
                    .is_some_and(|text| text.contains("src/b.rs has been updated"))
            {
                block["is_error"] = Value::Bool(true);
            }
        }
    }
    let extraction = run(Agent::ClaudeCode, &request);
    let b = file(&extraction, &format!("{PROJECT}/src/b.rs"));
    assert_eq!(
        access(b),
        ["read"],
        "the failed edit is not in the file's access"
    );
}

// ---------------------------------------------------------------------------
// Codex
// ---------------------------------------------------------------------------

#[test]
fn context_files_codex_shell_reads_yield_their_ranges() {
    let mut log = TestLog::new("context_files_codex_shell_reads");
    let extraction = run(Agent::Codex, &fixture(CODEX));
    log.line(format!("{extraction:#?}"));

    // `sed -n '10,40p' src/a.rs` is 10-40, `head -n 5 src/a.rs` is 1-5, and
    // `tail -n 20 src/a.rs` adds a call and no range.
    let a = file(&extraction, "src/a.rs");
    assert_eq!(ranges(a), [(1, 5), (10, 40)]);
    assert_eq!(a.calls, 3);
    assert_eq!(access(a), ["read"]);

    // `cat src/b.rs` is the whole file (30 lines), `nl -ba src/b.rs | sed -n
    // '3,8p'` is 3-8 and `rg -n beta_1 src` printed lines 1 and 10-19.
    let b = file(&extraction, "src/b.rs");
    assert_eq!(ranges(b), [(1, 30)]);
    assert_eq!(access(b), ["read", "search", "patch"]);
    assert_eq!(b.calls, 4, "cat, nl|sed, rg and apply_patch");

    // The AGENTS.md instructions are a memory file.
    let memory = file(&extraction, &format!("{PROJECT}/AGENTS.md"));
    assert_eq!(access(memory), ["memory"]);
    assert_eq!(memory.ranges, None);
    assert_eq!(extraction.memory_items.len(), 1);

    // `echo hello-from-shell` is a command no extractor knows.
    let echo = extraction
        .tool_results
        .iter()
        .find(|r| r.text.contains("hello-from-shell"))
        .expect("the echo result");
    assert!(!echo.attributed);
    assert_eq!(echo.tool, "exec_command");
    assert!(
        extraction
            .files
            .iter()
            .flat_map(|f| &f.fragments)
            .all(|fragment| !fragment.contains("hello-from-shell"))
    );
}

#[test]
fn context_files_codex_a_tail_lists_the_file_with_no_range() {
    // Keep only the `tail -n 20 src/a.rs` of a.rs: the file is listed, and its
    // range, which depends on the file's length, is not invented.
    let request = without_calls(&fixture(CODEX), |name, input| {
        name == "exec_command"
            && input["cmd"].as_str().is_some_and(|cmd| {
                cmd.contains("src/a.rs") && (cmd.starts_with("sed") || cmd.starts_with("head"))
            })
    });
    let extraction = run(Agent::Codex, &request);
    let a = file(&extraction, "src/a.rs");
    assert_eq!(a.ranges, None);
    assert_eq!(a.calls, 1);
    assert_eq!(access(a), ["read"]);
    // `tail -n +10 F` does say where it starts.
    let mut shifted = request.clone();
    for item in shifted["input"].as_array_mut().expect("input") {
        if item["type"] == "function_call"
            && item["arguments"].as_str().is_some_and(|a| a.contains("tail -n 20"))
        {
            item["arguments"] = Value::String(
                item["arguments"].as_str().unwrap().replace("tail -n 20", "tail -n +100"),
            );
        }
    }
    let extraction = run(Agent::Codex, &shifted);
    let a = file(&extraction, "src/a.rs");
    // The captured output printed 20 lines, so the lines 100-119 were printed.
    assert_eq!(ranges(a), [(100, 119)]);
}

#[test]
fn context_files_codex_commands_it_cannot_parse_or_that_failed_are_not_attributed() {
    let mut log = TestLog::new("context_files_codex_unparseable");
    let result = |cmd: &str, exit: &str, output: &str| {
        serde_json::json!({
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "go"}]},
                {"type": "function_call", "name": "exec_command", "arguments": serde_json::json!({"cmd": cmd}).to_string(), "call_id": "c1"},
                {"type": "function_call_output", "call_id": "c1",
                 "output": format!("Chunk ID: x\nWall time: 0.0000 seconds\nProcess exited with code {exit}\nOriginal token count: 5\nOutput:\n{output}")}
            ]
        })
    };
    // A command a shell would reject (an unterminated quote) is not attributed.
    let extraction = run(Agent::Codex, &result("cat 'src/a.rs", "0", "x\n"));
    assert!(extraction.files.is_empty());
    assert!(!extraction.tool_results[0].attributed);
    // A command that failed printed no file.
    let extraction = run(
        Agent::Codex,
        &result(
            "cat src/missing.rs",
            "1",
            "cat: src/missing.rs: No such file\n",
        ),
    );
    assert!(extraction.files.is_empty());
    // A read whose output went to a file printed nothing.
    let extraction = run(Agent::Codex, &result("cat src/a.rs > /tmp/out", "0", ""));
    assert!(extraction.files.is_empty());
    // Several commands joined by `&&` cannot be told apart in one output.
    let extraction = run(
        Agent::Codex,
        &result("cat src/a.rs && cat src/b.rs", "0", "x\ny\n"),
    );
    assert!(extraction.files.is_empty());
    // Two files in one `cat`: the output cannot be split between them.
    let extraction = run(
        Agent::Codex,
        &result("cat src/a.rs src/b.rs", "0", "x\ny\n"),
    );
    assert!(extraction.files.is_empty());
    // `sed -n` of a script it does not understand.
    let extraction = run(
        Agent::Codex,
        &result("sed -n '/foo/p' src/a.rs", "0", "foo\n"),
    );
    assert!(extraction.files.is_empty());
    // The recognised shapes, for contrast: a `cd` prefix and a `bash -lc`
    // wrapper do not hide the read.
    let extraction = run(
        Agent::Codex,
        &result("cd src && sed -n '2,3p' a.rs", "0", "l2\nl3\n"),
    );
    assert_eq!(ranges(file(&extraction, "a.rs")), [(2, 3)]);
    let extraction = run(
        Agent::Codex,
        &result("bash -lc \"sed -n '5,6p' src/a.rs\"", "0", "l5\nl6\n"),
    );
    assert_eq!(ranges(file(&extraction, "src/a.rs")), [(5, 6)]);
    // A file shorter than the range asked for: the lines printed are the truth.
    let extraction = run(
        Agent::Codex,
        &result("sed -n '10,40p' src/a.rs", "0", "l10\nl11\nl12\n"),
    );
    assert_eq!(ranges(file(&extraction, "src/a.rs")), [(10, 12)]);
    // `sed -n '10,$p'` ends where the output ends.
    let extraction = run(
        Agent::Codex,
        &result("sed -n '10,$p' src/a.rs", "0", "l10\nl11\nl12\n"),
    );
    assert_eq!(ranges(file(&extraction, "src/a.rs")), [(10, 12)]);
    log.line("ok");
}

// ---------------------------------------------------------------------------
// OpenCode
// ---------------------------------------------------------------------------

#[test]
fn context_files_opencode_read_yields_its_numbered_lines() {
    let mut log = TestLog::new("context_files_opencode_read");
    let extraction = run(Agent::OpenCode, &fixture(OPENCODE));
    log.line(format!("{extraction:#?}"));

    // `read` with offset 10 and limit 20 printed the lines 10-29, and the
    // second `read` with offset 40 and limit 10 the lines 40-49.
    let a = file(&extraction, &format!("{PROJECT}/src/a.rs"));
    assert_eq!(ranges(a), [(10, 29), (40, 49)]);
    assert_eq!(a.calls, 3, "two reads and the glob that named it");
    assert_eq!(access(a), ["read", "list"]);

    // `read` of b.rs (30 lines), `grep` and `edit` of it.
    let b = file(&extraction, &format!("{PROJECT}/src/b.rs"));
    assert_eq!(ranges(b), [(1, 30)]);
    assert_eq!(access(b), ["read", "edit", "search", "list"]);

    // `write` names the whole file.
    let written = file(&extraction, &format!("{PROJECT}/notes2.md"));
    assert_eq!(ranges(written), [(1, 3)]);
    assert_eq!(access(written), ["write"]);

    // OpenCode's instructions stay in the system prompt (no memory file), and
    // its `bash` result is a tool no extractor knows.
    assert!(extraction.memory_items.is_empty());
    let bash = extraction.tool_results.iter().find(|r| r.tool == "bash").expect("bash result");
    assert!(!bash.attributed);
    assert!(
        extraction
            .files
            .iter()
            .flat_map(|f| &f.fragments)
            .all(|fragment| !fragment.contains("hello-from-bash"))
    );
}

#[test]
fn context_files_opencode_falls_back_to_offset_and_limit_when_the_result_prints_no_numbers() {
    let mut request = fixture(OPENCODE);
    for message in request["messages"].as_array_mut().expect("messages") {
        if message["role"] == "tool"
            && message["content"].as_str().is_some_and(|t| t.contains("a.rs</path>"))
        {
            // A result with no numbered lines (a file the tool summarised).
            message["content"] = Value::String(
                "<path>/tmp/ctxcap/project/src/a.rs</path>\n<type>file</type>\n".into(),
            );
        }
    }
    let extraction = run(Agent::OpenCode, &request);
    // offset 10, limit 20: the call's own arguments say 10-29 (the second read,
    // 40-49, still prints its numbers).
    assert_eq!(
        ranges(file(&extraction, &format!("{PROJECT}/src/a.rs"))),
        [(10, 29), (40, 49)]
    );
}

// ---------------------------------------------------------------------------
// Any other agent, the fixtures themselves, ranges
// ---------------------------------------------------------------------------

#[test]
fn context_files_another_agents_tool_results_are_other_tool_results() {
    let extraction = run(Agent::Other, &fixture(CLAUDE));
    assert!(extraction.files.is_empty());
    assert!(extraction.memory_items.is_empty());
    assert!(extraction.tool_results.iter().all(|r| !r.attributed));
    assert!(!extraction.tool_results.is_empty());
}

#[test]
fn context_files_agents_are_known_by_their_user_agent() {
    assert_eq!(
        Agent::from_user_agent("claude-cli/2.1.312 (external, sdk-cli)"),
        Agent::ClaudeCode
    );
    assert_eq!(
        Agent::from_user_agent("codex_exec/0.165.0 (NixOS 26.5.0; x86_64) tmux-256color"),
        Agent::Codex
    );
    assert_eq!(Agent::from_user_agent("codex_cli_rs/0.140.0"), Agent::Codex);
    assert_eq!(
        Agent::from_user_agent("opencode/1.19.4 ai-sdk/provider-utils/4.0.23"),
        Agent::OpenCode
    );
    assert_eq!(Agent::from_user_agent("curl/8.0"), Agent::Other);
}

#[test]
fn context_files_ranges_merge_where_they_touch_or_overlap() {
    let r = |s, e| LineRange::new(s, e).expect("a range");
    assert_eq!(
        merge_ranges(vec![r(6, 9), r(1, 5)]),
        [r(1, 9)],
        "touching ranges merge"
    );
    assert_eq!(
        merge_ranges(vec![r(1, 5), r(3, 12), r(40, 41)]),
        [r(1, 12), r(40, 41)]
    );
    assert_eq!(
        merge_ranges(vec![r(1, 5), r(7, 9)]),
        [r(1, 5), r(7, 9)],
        "a gap keeps them apart"
    );
    assert_eq!(merge_ranges(vec![r(2, 2), r(2, 2)]), [r(2, 2)]);
    assert_eq!(LineRange::new(0, 3), None);
    assert_eq!(LineRange::new(5, 4), None);
}

#[test]
fn context_files_a_long_path_is_cut_at_a_character_boundary() {
    let path = format!("/{}", "é".repeat(2000));
    let request = serde_json::json!({
        "system": "s", "max_tokens": 1,
        "messages": [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": path}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "1\tx"}]}
        ]
    });
    let extraction = run(Agent::ClaudeCode, &request);
    let listed = &extraction.files[0].path;
    assert!(listed.len() <= MAX_PATH_BYTES);
    assert!(listed.chars().all(|c| c == '/' || c == 'é'));
}

#[test]
fn context_files_the_fixtures_carry_nothing_of_the_machine_that_captured_them() {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/context-requests");
    let mut checked = 0;
    for entry in std::fs::read_dir(&dir).expect("the fixtures directory") {
        let path = entry.expect("an entry").path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let text = std::fs::read_to_string(&path).expect("read a fixture");
        for needle in ["/home/", "zahary", "metacraft", "@yahoo", "/nix/store"] {
            assert!(
                !text.contains(needle),
                "{} carries `{needle}`",
                path.display()
            );
        }
        checked += 1;
    }
    assert!(
        checked >= 4,
        "the four fixtures were checked, got {checked}"
    );
}

#[test]
fn context_files_a_multiedit_names_its_file_and_its_edits_strings() {
    // Claude Code 2.1.312 offers no `MultiEdit` (its tool set has `Edit`); the
    // extractor shares `Edit`'s path for the shape the specification names,
    // checked here on a request written to that shape (no captured fixture of
    // the current version exists for it).
    let request = serde_json::json!({
        "system": "s", "max_tokens": 1,
        "messages": [
            {"role": "user", "content": "go"},
            {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "MultiEdit",
                "input": {"file_path": "a.rs", "edits": [{"old_string": "one", "new_string": "two"}, {"old_string": "three", "new_string": "four"}]}}]},
            {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1",
                "content": "The file a.rs has been updated. Here's the result of running `cat -n` on a snippet of the edited file:\n    10\ttwo\n    11\tx\n    12\tfour"}]}
        ]
    });
    let extraction = run(Agent::ClaudeCode, &request);
    let file = file(&extraction, "a.rs");
    assert_eq!(access(file), ["edit"]);
    assert_eq!(
        ranges(file),
        [(10, 12)],
        "the numbered snippet the result prints"
    );
    assert!(
        file.fragments.iter().any(|f| f == "one") && file.fragments.iter().any(|f| f == "four")
    );
}

/// A content search run with context lines (`rg -n -C 1`) prints the lines
/// around each match as `path-N-text` (ripgrep's and grep's context-line
/// form, with `--` between groups). Those lines of a file named on a match
/// line are in the context too, so they join its ranges (`split_search_line`:
/// `path-12-text` is a context line; LRC-AREQ4 "File attribution": the line
/// ranges still present, Codex's `rg -n` output).
#[test]
fn context_files_codex_search_context_lines_join_the_files_ranges() {
    let mut log = TestLog::new("context_files_codex_search_context_lines");
    // Line N of the fixture project's `src/b.rs` is `pub fn beta_N() -> u32 { 3N }`.
    let output = [
        "src/b.rs-4-pub fn beta_4() -> u32 { 12 }",
        "src/b.rs:5:pub fn beta_5() -> u32 { 15 }",
        "src/b.rs-6-pub fn beta_6() -> u32 { 18 }",
        "--",
        "src/b.rs-24-pub fn beta_24() -> u32 { 72 }",
        "src/b.rs:25:pub fn beta_25() -> u32 { 75 }",
        "src/b.rs-26-pub fn beta_26() -> u32 { 78 }",
    ]
    .join("\n");
    let request = serde_json::json!({
        "input": [
            {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Show beta_5 and beta_25 with their neighbours."}]},
            {"type": "function_call", "name": "exec_command", "arguments": serde_json::json!({"cmd": "rg -n -C 1 'beta_5|beta_25' src", "workdir": PROJECT}).to_string(), "call_id": "call_1"},
            {"type": "function_call_output", "call_id": "call_1",
             "output": format!("Chunk ID: 5c1e0a\nWall time: 0.0000 seconds\nProcess exited with code 0\nOriginal token count: 72\nOutput:\n{output}\n")}
        ]
    });
    let extraction = run(Agent::Codex, &request);
    log.line(format!("{extraction:#?}"));
    let b = file(&extraction, "src/b.rs");
    assert_eq!(access(b), ["search"]);
    assert_eq!(
        ranges(b),
        [(4, 6), (24, 26)],
        "the matches 5 and 25, each with the context line on either side"
    );
}
