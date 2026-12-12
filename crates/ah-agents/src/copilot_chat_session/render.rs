// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Render a Copilot Chat session document as records.
//!
//! The document is VS Code's `ISerializableChatData` (versions 1 to 3,
//! `src/vs/workbench/contrib/chat/common/model/chatModel.ts`,
//! <https://github.com/microsoft/vscode/blob/main/src/vs/workbench/contrib/chat/common/model/chatModel.ts>):
//! session fields and `requests[]`, each request holding the user's
//! `message`, its attachments (`variableData.variables`), the response as
//! the list of parts the chat view rendered (`response[]`, the
//! `SerializedChatResponsePart` union of `chatService.ts`), and the agent's
//! `result`, whose `metadata` is what the Copilot Chat extension recorded
//! about the turn (`toolCallRounds`: the model's calls with their exact
//! arguments; `toolCallResults`: what each returned).
//!
//! One record is rendered per unit of the conversation, as one JSON object
//! with a `type` ([`crate::session_watchers::CopilotChatSessionWatcher`]
//! converts them; `ah session-file audit` accounts for each):
//!
//! | `type` | from | converts to |
//! |-|-|-|
//! | `session` | the document | `SessionHeader` |
//! | `request` | `requests[].message`, attachments, model | `UserMessage` |
//! | `markdown` | a run of consecutive markdown parts (`{value}`, a plain string, `markdownContent`, `markdownVuln`) and the `inlineReference` parts inside it | `AgentMessage` |
//! | `thinking` | a `thinking` part (or, when the response has none, a `toolCallRounds[].thinking`) | `AgentMessage` (thinking) |
//! | `tool_call` | a `toolInvocationSerialized` (or live `toolInvocation`) part | `ToolUse` and `ToolResult` |
//! | `references` | `requests[].contentReferences` | nothing: context the model was given (`injected-context`) |
//! | `error` | `requests[].result.errorDetails` | nothing: an error notice (`error-notice`) |
//! | `response_part` | any other part, with its `kind` | nothing by design for the kinds of [`ignored_part_reason`], else `Unknown` |
//! | `rejected_log_entries` | the lines of a `.jsonl` log that were not JSON or did not apply ([`super::mutation_log::replay`]), counted; last | `Unknown`: their content is lost |
//!
//! # Tool calls
//!
//! A tool invocation part names the tool (`toolId`) and its own call id
//! (`toolCallId`), the messages the view showed (`invocationMessage`,
//! `pastTenseMessage`), and, for some tools, its input and output
//! (`resultDetails`, `toolSpecificData`). The exact arguments and results
//! are in `result.metadata.toolCallRounds[].toolCalls[]` (`{id, name,
//! arguments}`) and `toolCallResults[id]`, under the model's call ids, which
//! the invocation parts do not repeat. When a request's rounds hold exactly
//! as many calls as its response holds invocations, they are the same calls
//! in the same order (the extension invokes a round's calls in order and
//! the view appends a part per invocation), and each invocation takes its
//! call's arguments and result (`"args_source": "model"`). Otherwise
//! (a cancelled turn, a confirmation the user denied) each takes what its
//! own part records (`"args_source": "view"`).
//!
//! A tool result is a list of parts (`LanguageModelTextPart`, `$mid` 21,
//! `{value}`; `LanguageModelPromptTsxPart`, `$mid` 22, a prompt-tsx node
//! tree whose text nodes are `type` 2 `{text, lineBreakBefore}`; a data
//! part, `$mid` 23, `{mimeType, data}`), rendered as text, data as a marker.
//!
//! # Times
//!
//! A request records when it was sent (`timestamp`, epoch milliseconds);
//! its response parts record no time of their own, except tool invocations
//! of recent releases (`startedAt`). A part takes its own time when it has
//! one, else its request's.

use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Map, Value, json};

use super::paths::{CopilotChatSourceKind, WorkspaceFolder};

/// One rendered record: a key stable across re-reads of a growing session
/// (the request id and the part's position), so that a watcher emits each
/// record once, and the record as one line of JSON.
pub type CopilotChatRecord = crate::session_watchers::rendered::RenderedRecord;

/// What the session file says beyond the document.
#[derive(Debug, Clone, Default)]
pub struct RenderContext {
    pub kind: Option<CopilotChatSourceKind>,
    pub workspace: WorkspaceFolder,
    /// The session id the file name gives, used when the document has none.
    pub path_session_id: Option<String>,
}

/// Why the converter does not convert a response part of `kind`, by
/// design, as an [`crate::session_watchers::IgnoredRecordReason`] name; `None`
/// for a kind it converts or does not know.
pub fn ignored_part_reason(kind: &str) -> Option<crate::session_watchers::IgnoredRecordReason> {
    use crate::session_watchers::IgnoredRecordReason as Reason;
    Some(match kind {
        // The edit a tool call or an edit-mode response applied to a file
        // (`textEditGroup`, `notebookEditGroup`, `workspaceEdit`), and the
        // link of a response's code block to the file it edits
        // (`codeblockUri`). The call, or the code block of the markdown, is
        // the conversation; VS Code's editing session keeps the edits.
        "textEditGroup" | "notebookEditGroup" | "notebookEdit" | "workspaceEdit" | "textEdit"
        | "codeblockUri" | "externalEdits" | "externalEdit" => Reason::AppliedEdit,
        // The editing session's undo checkpoint.
        "undoStop" => Reason::FileHistory,
        // Status lines and widgets the view shows while it works: progress
        // messages and tasks, the MCP servers starting, a tool being
        // prepared (the invocation part that follows is the call), a
        // command button, a confirmation prompt (the request records the
        // choice in `confirmation`).
        "progressMessage"
        | "progressTask"
        | "progressTaskSerialized"
        | "progressTaskResult"
        | "mcpServersStarting"
        | "mcpServersStartingSlow"
        | "prepareToolInvocation"
        | "command"
        | "confirmation"
        | "info"
        | "systemNotification"
        | "autoModeResolution" => Reason::UiNotice,
        "warning" => Reason::ErrorNotice,
        // Token and context accounting.
        "usage" | "usedContext" => Reason::RuntimeState,
        "reference" | "codeCitation" => Reason::InjectedContext,
        _ => return None,
    })
}

/// The epoch-milliseconds `value` as RFC 3339, when it is one.
fn millis_rfc3339(value: Option<&Value>) -> Option<String> {
    let millis = value?.as_i64().or_else(|| value?.as_f64().map(|float| float as i64))?;
    let time: DateTime<Utc> = Utc.timestamp_millis_opt(millis).single()?;
    Some(time.to_rfc3339())
}

/// The text of a VS Code markdown string (`IMarkdownString`, `{value}`) or a
/// plain string.
pub fn markdown_text(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => Some(text),
        Value::Object(map) => map.get("value").and_then(Value::as_str),
        _ => None,
    }
}

/// A readable spelling of a serialized `URI` (`{scheme, path, fsPath?,
/// external?}`), a `Location` (`{uri, range}`), or a symbol reference
/// (`{name, location}`): a `file` URI's path, any other its external form.
pub fn uri_text(value: &Value) -> Option<String> {
    let map = value.as_object()?;
    if let Some(name) = map.get("name").and_then(Value::as_str) {
        return Some(name.to_string());
    }
    if let Some(inner) = map.get("uri").or_else(|| map.get("location")) {
        return uri_text(inner);
    }
    let text = |key: &str| map.get(key).and_then(Value::as_str);
    if text("scheme") == Some("file") {
        if let Some(path) = text("fsPath").or_else(|| text("path")) {
            return Some(path.to_string());
        }
    }
    if let Some(external) = text("external") {
        return Some(external.to_string());
    }
    let scheme = text("scheme")?;
    Some(format!("{scheme}:{}", text("path").unwrap_or_default()))
}

/// The text of a tool result's parts (see the module docs).
fn tool_result_text(result: &Value) -> String {
    let parts = result
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let mut out = String::new();
    for part in parts {
        let text = match part.get("value") {
            Some(Value::String(text)) => text.clone(),
            Some(value @ Value::Object(_)) => {
                let mut text = String::new();
                prompt_tsx_text(value.get("node").unwrap_or(value), &mut text);
                text
            }
            _ => match part.get("mimeType").and_then(Value::as_str) {
                Some(mime) => format!("[data: {mime}]"),
                None => String::new(),
            },
        };
        if !text.is_empty() {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&text);
        }
    }
    out
}

/// Append the text nodes of a prompt-tsx tree (`type` 2 `{text,
/// lineBreakBefore}`, elements `type` 1 with `children`) to `out`.
fn prompt_tsx_text(node: &Value, out: &mut String) {
    if let Some(text) = node.get("text").and_then(Value::as_str) {
        if node.get("lineBreakBefore").and_then(Value::as_bool) == Some(true) && !out.is_empty() {
            out.push('\n');
        }
        out.push_str(text);
    }
    for child in node.get("children").and_then(Value::as_array).into_iter().flatten() {
        prompt_tsx_text(child, out);
    }
}

/// The output text of an invocation's own `resultDetails`: `{input,
/// output[], isError}` or a list of the URIs it found.
fn view_result(details: Option<&Value>) -> Option<(String, bool)> {
    match details? {
        Value::Object(map) => {
            let mut text = String::new();
            for output in map.get("output").and_then(Value::as_array).into_iter().flatten() {
                let part = match output.get("value").and_then(Value::as_str) {
                    Some(value) if output.get("type").and_then(Value::as_str) != Some("data") => {
                        value.to_string()
                    }
                    _ => match output.get("mimeType").and_then(Value::as_str) {
                        Some(mime) => format!("[data: {mime}]"),
                        None => continue,
                    },
                };
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&part);
            }
            let is_error = map.get("isError").and_then(Value::as_bool).unwrap_or(false);
            Some((text, is_error))
        }
        Value::Array(items) => {
            let found: Vec<String> = items.iter().filter_map(uri_text).collect();
            Some((found.join("\n"), false))
        }
        _ => None,
    }
}

/// The arguments an invocation's own part records: its input
/// (`resultDetails.input`, a JSON string), a terminal command, or a raw
/// input; else the message the view showed.
fn view_args(part: &Value) -> Value {
    if let Some(input) = part.pointer("/resultDetails/input").and_then(Value::as_str) {
        return crate::session_watchers::parse_embedded_json(input)
            .unwrap_or_else(|| json!({"input": input}));
    }
    if let Some(data) = part.get("toolSpecificData").filter(|data| data.is_object()) {
        match data.get("kind").and_then(Value::as_str) {
            Some("terminal") => {
                let command = data
                    .pointer("/commandLine/original")
                    .or_else(|| data.pointer("/commandLine/toolEdited"))
                    .or_else(|| data.get("command"))
                    .and_then(Value::as_str);
                if let Some(command) = command {
                    return json!({"command": command});
                }
            }
            Some("input") => {
                if let Some(raw) = data.get("rawInput") {
                    return raw.clone();
                }
            }
            _ => {}
        }
    }
    match part.get("invocationMessage").and_then(markdown_text) {
        Some(message) => json!({"invocation_message": message}),
        None => json!({}),
    }
}

/// The user's attachments (`variableData.variables[]`): their kind, name
/// and the file they name, never their content.
fn attachments(request: &Value) -> Vec<Value> {
    request
        .pointer("/variableData/variables")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|variable| {
            let mut attachment = Map::new();
            for key in ["kind", "name"] {
                if let Some(text) = variable.get(key).and_then(Value::as_str) {
                    attachment.insert(key.to_string(), Value::String(text.to_string()));
                }
            }
            if let Some(uri) = variable.get("value").and_then(uri_text) {
                attachment.insert("uri".to_string(), Value::String(uri));
            }
            Value::Object(attachment)
        })
        .collect()
}

/// The user's prompt: `message.text`, or the old string form.
fn request_text(request: &Value) -> String {
    match request.get("message") {
        Some(Value::String(text)) => text.clone(),
        Some(message) => {
            message.get("text").and_then(Value::as_str).unwrap_or_default().to_string()
        }
        None => String::new(),
    }
}

/// The model-facing calls of a request, in order, with their results:
/// `(id, name, arguments, result)` (see the module docs).
fn model_calls(request: &Value) -> Vec<(String, String, Value, Option<String>)> {
    let metadata = request.pointer("/result/metadata");
    let results = metadata.and_then(|metadata| metadata.get("toolCallResults"));
    metadata
        .and_then(|metadata| metadata.get("toolCallRounds"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|round| round.get("toolCalls").and_then(Value::as_array).into_iter().flatten())
        .map(|call| {
            let id = call.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
            let name = call.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
            let args = match call.get("arguments") {
                Some(Value::String(text)) => crate::session_watchers::parse_embedded_json(text)
                    .unwrap_or_else(|| Value::String(text.clone())),
                Some(other) => other.clone(),
                None => json!({}),
            };
            let result = results.and_then(|results| results.get(&id)).map(tool_result_text);
            (id, name, args, result)
        })
        .collect()
}

/// The kind of a response part: its `kind`, or `markdown` for a markdown
/// string (`{value}` without a kind, or a plain string).
fn part_kind(part: &Value) -> &str {
    match part {
        Value::String(_) => "markdown",
        Value::Object(map) => match map.get("kind").and_then(Value::as_str) {
            Some(kind) => kind,
            None if map.get("value").is_some_and(Value::is_string) => "markdown",
            None => "<none>",
        },
        _ => "<none>",
    }
}

/// The text a part adds to a markdown run, when it is part of one.
fn markdown_run_text(part: &Value) -> Option<String> {
    match part_kind(part) {
        "markdown" | "markdownContent" => {
            markdown_text(part.get("content").unwrap_or(part)).map(str::to_string)
        }
        "markdownVuln" => part.get("content").and_then(markdown_text).map(str::to_string),
        "inlineReference" => {
            let name = part.get("name").and_then(Value::as_str).map(str::to_string);
            let target = part.get("inlineReference").and_then(uri_text);
            Some(format!("`{}`", name.or(target).unwrap_or_default()))
        }
        _ => None,
    }
}

/// The record that says `count` lines of a session's log did not apply
/// (see the module docs).
pub fn rejected_log_entries_record(count: u64) -> CopilotChatRecord {
    CopilotChatRecord {
        key: "rejected-log-entries".to_string(),
        json: json!({"type": "rejected_log_entries", "count": count}).to_string(),
    }
}

/// Render the session `document` (see the module docs).
pub fn render(document: &Value, context: &RenderContext) -> Vec<CopilotChatRecord> {
    let mut records = Vec::new();
    let mut push = |key: String, record: Value| {
        records.push(CopilotChatRecord {
            key,
            json: record.to_string(),
        });
    };
    let text = |key: &str| document.get(key).and_then(Value::as_str);
    let session_id = text("sessionId")
        .filter(|id| !id.trim().is_empty())
        .map(str::to_string)
        .or_else(|| context.path_session_id.clone())
        .unwrap_or_default();
    // A sessions-window session records its working directory (a URI; a
    // remote one names no directory here); a window's session takes its
    // folder's.
    let cwd = text("workingDirectory")
        .and_then(|uri| {
            crate::cursor_session::paths::file_uri_path(uri).or_else(|| {
                let path = std::path::Path::new(uri);
                path.is_absolute().then(|| path.to_path_buf())
            })
        })
        .or_else(|| context.workspace.path.clone())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    let requests = document
        .get("requests")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    // The model of the session: the last request's, else the one the input
    // box had selected.
    let model = requests
        .iter()
        .rev()
        .find_map(|request| request.get("modelId").and_then(Value::as_str))
        .or_else(|| {
            document.pointer("/inputState/selectedModel/identifier").and_then(Value::as_str)
        });
    push(
        "session".to_string(),
        json!({
            "type": "session",
            "session_id": session_id,
            "cwd": cwd,
            "workspace_uri": context.workspace.uri,
            "format_version": document.get("version"),
            "title": text("customTitle").or_else(|| text("computedTitle")),
            "responder": text("responderUsername"),
            "initial_location": text("initialLocation"),
            "model": model,
            "store": context.kind.map(|kind| kind.store.as_str()),
            "store_format": context.kind.map(|kind| kind.format.as_str()),
            "timestamp": millis_rfc3339(document.get("creationDate")),
        }),
    );
    for (request_index, request) in requests.iter().enumerate() {
        render_request(request_index, request, &mut push);
    }
    records
}

fn render_request(index: usize, request: &Value, push: &mut impl FnMut(String, Value)) {
    let request_id = request
        .get("requestId")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("request-{index}"));
    let time = millis_rfc3339(request.get("timestamp"));
    push(
        format!("{request_id}:request"),
        json!({
            "type": "request",
            "request_id": request_id,
            "timestamp": time,
            "text": request_text(request),
            "attachments": attachments(request),
            "model_id": request.get("modelId"),
            "agent_id": request.pointer("/agent/id"),
            "mode": request.pointer("/modeInfo/kind"),
            "is_canceled": request.get("isCanceled"),
            "confirmation": request.get("confirmation"),
        }),
    );
    let parts = request
        .get("response")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let invocations = parts
        .iter()
        .filter(|part| {
            matches!(
                part_kind(part),
                "toolInvocationSerialized" | "toolInvocation"
            )
        })
        .count();
    let calls = model_calls(request);
    let paired = !calls.is_empty() && calls.len() == invocations;
    let mut calls = calls.into_iter();
    let has_thinking = parts.iter().any(|part| part_kind(part) == "thinking");
    // A markdown run: its first part's index and its text.
    let mut run: Option<(usize, String)> = None;
    let flush = |run: &mut Option<(usize, String)>, push: &mut dyn FnMut(String, Value)| {
        if let Some((first, text)) = run.take() {
            push(
                format!("{request_id}:{first}"),
                json!({
                    "type": "markdown",
                    "request_id": request_id,
                    "part_index": first,
                    "timestamp": time,
                    "text": text,
                }),
            );
        }
    };
    for (part_index, part) in parts.iter().enumerate() {
        if let Some(text) = markdown_run_text(part) {
            match &mut run {
                Some((_, run_text)) => run_text.push_str(&text),
                None => run = Some((part_index, text)),
            }
            continue;
        }
        flush(&mut run, push);
        let key = format!("{request_id}:{part_index}");
        let own_time = millis_rfc3339(part.get("startedAt")).or_else(|| time.clone());
        match part_kind(part) {
            "thinking" => {
                let text = match part.get("value") {
                    Some(Value::Array(pieces)) => {
                        pieces.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("")
                    }
                    Some(value) => markdown_text(value).unwrap_or_default().to_string(),
                    None => String::new(),
                };
                push(
                    key,
                    json!({
                        "type": "thinking",
                        "request_id": request_id,
                        "part_index": part_index,
                        "timestamp": own_time,
                        "text": text,
                    }),
                );
            }
            "toolInvocationSerialized" | "toolInvocation" => {
                let tool_call_id = part.get("toolCallId").and_then(Value::as_str);
                let tool_id = part.get("toolId").and_then(Value::as_str);
                let (args, result, is_error, source, model_call_id) =
                    match paired.then(|| calls.next()).flatten() {
                        Some((id, _name, args, result)) => {
                            let is_error = view_result(part.get("resultDetails"))
                                .is_some_and(|(_, is_error)| is_error);
                            (args, result, is_error, "model", Some(id))
                        }
                        None => {
                            let (result, is_error) = match view_result(part.get("resultDetails")) {
                                Some((text, is_error)) => (Some(text), is_error),
                                None => (
                                    part.get("pastTenseMessage")
                                        .and_then(markdown_text)
                                        .map(str::to_string),
                                    false,
                                ),
                            };
                            (view_args(part), result, is_error, "view", None)
                        }
                    };
                push(
                    key,
                    json!({
                        "type": "tool_call",
                        "request_id": request_id,
                        "part_index": part_index,
                        "timestamp": own_time,
                        "tool_call_id": tool_call_id,
                        "model_call_id": model_call_id,
                        "tool_id": tool_id,
                        "args": args,
                        "args_source": source,
                        "is_complete": part.get("isComplete"),
                        "result": result,
                        "is_error": is_error || part.get("resultError").is_some_and(|error| !error.is_null()),
                    }),
                );
            }
            kind => {
                push(
                    key,
                    json!({
                        "type": "response_part",
                        "kind": kind,
                        "request_id": request_id,
                        "part_index": part_index,
                        "timestamp": own_time,
                    }),
                );
            }
        }
    }
    flush(&mut run, push);
    // Reasoning only the model-facing rounds recorded (releases that did not
    // show it in the view).
    if !has_thinking {
        let rounds = request
            .pointer("/result/metadata/toolCallRounds")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        for (round_index, round) in rounds.iter().enumerate() {
            let Some(thinking) = round.get("thinking").filter(|thinking| thinking.is_object())
            else {
                continue;
            };
            let text = match thinking.get("text") {
                Some(Value::Array(pieces)) => {
                    pieces.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("")
                }
                Some(Value::String(text)) => text.clone(),
                _ => String::new(),
            };
            push(
                format!("{request_id}:round-thinking:{round_index}"),
                json!({
                    "type": "thinking",
                    "source": "tool-call-round",
                    "request_id": request_id,
                    "round_index": round_index,
                    "timestamp": time,
                    "text": text,
                }),
            );
        }
    }
    let references: Vec<String> = request
        .get("contentReferences")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|reference| reference.get("reference").and_then(uri_text))
        .collect();
    if !references.is_empty() {
        push(
            format!("{request_id}:references"),
            json!({
                "type": "references",
                "request_id": request_id,
                "timestamp": time,
                "references": references,
            }),
        );
    }
    if let Some(error) = request.pointer("/result/errorDetails").filter(|error| error.is_object()) {
        push(
            format!("{request_id}:error"),
            json!({
                "type": "error",
                "request_id": request_id,
                "timestamp": time,
                "message": error.get("message").and_then(Value::as_str),
                "response_is_incomplete": error.get("responseIsIncomplete"),
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session_cwd(working_directory: &str) -> String {
        let document =
            json!({"sessionId": "s", "requests": [], "workingDirectory": working_directory});
        let records = render(&document, &RenderContext::default());
        let session: Value = serde_json::from_str(&records[0].json).expect("json");
        session["cwd"].as_str().unwrap_or_default().to_string()
    }

    #[test]
    #[serial_test::parallel(env)]
    fn only_a_local_working_directory_is_a_cwd() {
        assert_eq!(session_cwd("file:///work/project"), "/work/project");
        // A Windows session's directory, read on any host.
        assert_eq!(session_cwd("file:///c%3A/work/project"), r"c:\work\project");
        assert_eq!(
            session_cwd("vscode-remote://ssh-remote%2Bhost/work/project"),
            ""
        );
    }
}
