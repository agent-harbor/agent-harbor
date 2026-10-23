// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Builders of synthetic VS Code Copilot Chat sessions. Every value is
//! invented; the shapes are those `docs/research/VSCode-Copilot-Chat-Session-Format.md`
//! documents (`ISerializableChatData` version 3, as VS Code 1.10x writes it,
//! and the 1.109 mutation log). No real session is read or copied.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The synthetic session's id.
pub const SESSION_ID: &str = "0c0ffee0-0000-4000-8000-000000000001";

/// A workspace folder URI that names no real directory.
pub const FOLDER_URI: &str = "file:///synthetic/workspace";

/// A serialized `file` URI (`UriComponents` with `$mid` 1).
fn file_uri(path: &str) -> Value {
    json!({"$mid": 1, "fsPath": path, "external": format!("file://{path}"), "path": path, "scheme": "file"})
}

/// A markdown string part (`IMarkdownString`, no `kind`).
fn markdown(value: &str) -> Value {
    json!({"value": value, "supportThemeIcons": false, "supportHtml": false})
}

/// Request 1: an agent-mode turn with a markdown run broken by an inline
/// reference, a model-side tool call that pairs with its invocation part,
/// the parts the view adds (`prepareToolInvocation`, an applied edit, an
/// undo stop, a code block link), reasoning, an attachment and the context
/// references.
pub fn agent_request() -> Value {
    json!({
        "requestId": "request_synthetic_1",
        "timestamp": 1_767_225_600_000_i64,
        "message": {"text": "Rename the helper", "parts": [{"kind": "text", "text": "Rename the helper", "range": {"start": 0, "endExclusive": 17}, "editorRange": {"startLineNumber": 1, "startColumn": 1, "endLineNumber": 1, "endColumn": 18}}]},
        "variableData": {"variables": [
            {"id": "file-var", "kind": "file", "name": "lib.rs", "value": {"uri": file_uri("/synthetic/workspace/lib.rs"), "range": {"startLineNumber": 1, "startColumn": 1, "endLineNumber": 2, "endColumn": 1}}}
        ]},
        "agent": {"id": "github.copilot.editsAgent", "name": "agent"},
        "modelId": "copilot/synthetic-model",
        "response": [
            markdown("Looking at "),
            {"kind": "inlineReference", "inlineReference": file_uri("/synthetic/workspace/lib.rs")},
            markdown(" now."),
            {"kind": "thinking", "value": "Synthetic reasoning.", "id": "think-1"},
            {"kind": "prepareToolInvocation", "toolName": "copilot_readFile"},
            {
                "kind": "toolInvocationSerialized",
                "toolCallId": "view-call-1",
                "toolId": "copilot_readFile",
                "invocationMessage": {"value": "Reading lib.rs", "uris": {}},
                "pastTenseMessage": {"value": "Read lib.rs", "uris": {}},
                "isConfirmed": {"type": 1},
                "isComplete": true
            },
            {"kind": "textEditGroup", "uri": file_uri("/synthetic/workspace/lib.rs"), "edits": [[{"text": "fn renamed() {}", "range": {"startLineNumber": 1, "startColumn": 1, "endLineNumber": 1, "endColumn": 10}}]], "done": true},
            {"kind": "codeblockUri", "uri": file_uri("/synthetic/workspace/lib.rs"), "isEdit": true},
            {"kind": "undoStop", "id": "stop-1"},
            markdown("Done.")
        ],
        "result": {
            "timings": {"firstProgress": 500, "totalElapsed": 2000},
            "metadata": {
                "agentId": "github.copilot.editsAgent",
                "toolCallRounds": [
                    {"id": "round-1", "response": "Looking at lib.rs now.", "toolInputRetry": 0, "toolCalls": [
                        {"id": "toolu_synthetic_1", "name": "read_file", "arguments": "{\"filePath\":\"/synthetic/workspace/lib.rs\"}"}
                    ]}
                ],
                "toolCallResults": {
                    "toolu_synthetic_1": {"$mid": 20, "content": [
                        {"$mid": 22, "value": {"node": {"type": 1, "ctor": 2, "ctorName": "Tag", "props": {}, "references": [], "children": [
                            {"type": 2, "text": "fn helper() {}", "priority": 1, "lineBreakBefore": false, "references": []},
                            {"type": 2, "text": "// end", "priority": 1, "lineBreakBefore": true}
                        ]}}}
                    ]}
                }
            }
        },
        "contentReferences": [{"kind": "reference", "reference": file_uri("/synthetic/workspace/lib.rs")}],
        "codeCitations": [],
        "followups": [],
        "isCanceled": false
    })
}

/// Request 2: a terminal tool whose own part holds its input and output (no
/// model rounds), a warning, a part of a kind the reader does not know, and
/// an error.
pub fn terminal_request() -> Value {
    json!({
        "requestId": "request_synthetic_2",
        "timestamp": 1_767_225_660_000_i64,
        "message": {"text": "Run the tests", "parts": []},
        "variableData": {"variables": []},
        "agent": {"id": "github.copilot.editsAgent"},
        "response": [
            {
                "kind": "toolInvocationSerialized",
                "toolCallId": "view-call-2",
                "toolId": "run_in_terminal",
                "invocationMessage": "Running tests",
                "isConfirmed": true,
                "isComplete": true,
                "toolSpecificData": {"kind": "terminal", "commandLine": {"original": "cargo test"}, "language": "sh"},
                "resultDetails": {"input": "{\"command\":\"cargo test\"}", "output": [{"type": "text", "value": "synthetic ok"}], "isError": false}
            },
            {"kind": "warning", "content": {"value": "Synthetic warning"}},
            {"kind": "syntheticFutureKind", "data": 1}
        ],
        "result": {"errorDetails": {"message": "Synthetic error", "responseIsIncomplete": true}},
        "isCanceled": false
    })
}

/// The whole synthetic session document (`ISerializableChatData` v3).
pub fn session_document() -> Value {
    json!({
        "version": 3,
        "sessionId": SESSION_ID,
        "creationDate": 1_767_225_590_000_i64,
        "lastMessageDate": 1_767_225_660_000_i64,
        "isImported": false,
        "initialLocation": "panel",
        "requesterUsername": "synthetic-user",
        "responderUsername": "GitHub Copilot",
        "customTitle": "Synthetic title",
        "requests": [agent_request(), terminal_request()]
    })
}

/// `session_document` as the 1.109 mutation log writes it: the initial
/// state with no requests, a push per request, and a property set.
pub fn session_log() -> String {
    let mut initial = session_document();
    initial["requests"] = json!([]);
    initial["customTitle"] = Value::Null;
    let lines = [
        json!({"kind": 0, "v": initial}),
        json!({"kind": 2, "k": ["requests"], "v": [agent_request()]}),
        json!({"kind": 2, "k": ["requests"], "v": [terminal_request()]}),
        json!({"kind": 1, "k": ["customTitle"], "v": "Synthetic title"}),
    ];
    lines.iter().map(|line| format!("{line}\n")).collect()
}

/// The `User` directory of a synthetic VS Code under `home`, laid out as on
/// macOS.
pub fn user_dir(home: &Path, product: &str) -> PathBuf {
    home.join("Library/Application Support").join(product).join("User")
}

/// Write the synthetic session into window `workspace_id`'s storage of
/// `user` (with its `workspace.json`), as `<id>.jsonl` when `log`, else
/// `<id>.json`. Returns the session file.
pub fn write_workspace_session(user: &Path, workspace_id: &str, log: bool) -> PathBuf {
    let window = user.join("workspaceStorage").join(workspace_id);
    let sessions = window.join("chatSessions");
    std::fs::create_dir_all(&sessions).expect("create chatSessions");
    std::fs::write(
        window.join("workspace.json"),
        json!({"folder": FOLDER_URI}).to_string(),
    )
    .expect("write workspace.json");
    let path = sessions.join(format!(
        "{SESSION_ID}.{}",
        if log { "jsonl" } else { "json" }
    ));
    let content = if log {
        session_log()
    } else {
        session_document().to_string()
    };
    std::fs::write(&path, content).expect("write session");
    path
}

/// Write an empty-window session (`globalStorage/emptyWindowChatSessions/`)
/// with no requests. Returns the file.
pub fn write_empty_window_session(user: &Path, session_id: &str) -> PathBuf {
    let dir = user.join("globalStorage/emptyWindowChatSessions");
    std::fs::create_dir_all(&dir).expect("create emptyWindowChatSessions");
    let mut document = session_document();
    document["sessionId"] = json!(session_id);
    document["requests"] = json!([]);
    let path = dir.join(format!("{session_id}.json"));
    std::fs::write(&path, document.to_string()).expect("write session");
    path
}

/// Write window `workspace_id`'s editing state for the synthetic session
/// (`chatEditingSessions/<id>/state.json` and one snapshot). Returns the
/// files.
pub fn write_editing_state(user: &Path, workspace_id: &str) -> Vec<PathBuf> {
    let dir = user
        .join("workspaceStorage")
        .join(workspace_id)
        .join("chatEditingSessions")
        .join(SESSION_ID);
    std::fs::create_dir_all(dir.join("contents")).expect("create chatEditingSessions");
    let state = dir.join("state.json");
    std::fs::write(
        &state,
        json!({"version": 2, "sessionId": SESSION_ID, "initialFileContents": [], "linearHistory": [], "linearHistoryIndex": 0, "recentSnapshot": {"entries": []}}).to_string(),
    )
    .expect("write state.json");
    let snapshot = dir.join("contents/0f1e2d3c");
    std::fs::write(&snapshot, "fn helper() {}").expect("write snapshot");
    vec![state, snapshot]
}
