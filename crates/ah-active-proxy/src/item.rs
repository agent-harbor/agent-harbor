// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Provider-neutral immutable logical items.
//!
//! A [`LogicalItem`] is the complete, provider-neutral form of one model output
//! item (a tool call or a text part) reconstructed from every provider frame
//! that carried it. It is the unit the Active Proxy correction pipeline
//! evaluates (see `specs/Active-Proxy.md` §"Programmable correction
//! interface"): never a token, delta, SSE event, or WebSocket message.
//!
//! Every item is immutable once assembled and is shared as an
//! `Arc<LogicalItem>`. The item retains its *raw-frame correlation*: the list
//! of [`Representation`]s names every provider frame (by [`FrameId`]) and the
//! JSON pointer inside that frame where the item was represented. An unchanged
//! item can therefore be released as the exact provider bytes, and a later
//! encoder knows every repeated representation it must regenerate when an item
//! is corrected.

use std::fmt;

use ah_domain_types::active_proxy::ItemKind;
use serde::{Deserialize, Serialize};

/// Provider wire format of one response.
///
/// These are the JSON/SSE inference surfaces the raw TLS MITM in
/// `crates/llm-api-proxy/src/mitm.rs` (`is_known_llm_inference_endpoint`)
/// intercepts. Cursor's Connect/protobuf wire and Amp's RivetKit WebSocket
/// protocol are not JSON/SSE response formats and are not represented here.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireFormat {
    /// OpenAI Chat Completions (`/v1/chat/completions` and OpenAI-compatible
    /// mounts such as DashScope, xAI, and the Grok CLI chat proxy).
    /// <https://platform.openai.com/docs/api-reference/chat-streaming>
    OpenAiChatCompletions,
    /// OpenAI Responses (`/v1/responses`, the ChatGPT Codex backend, and the
    /// xAI Responses mounts).
    /// <https://platform.openai.com/docs/api-reference/responses-streaming>
    OpenAiResponses,
    /// Anthropic Messages (`/v1/messages`).
    /// <https://docs.anthropic.com/en/docs/build-with-claude/streaming>
    AnthropicMessages,
    /// Google Gemini `generateContent` / `streamGenerateContent`, including the
    /// Code Assist `{"response": ...}` envelope used by Gemini CLI.
    /// <https://ai.google.dev/api/generate-content>
    GeminiGenerateContent,
}

impl WireFormat {
    /// Every supported format, in a stable order.
    pub const ALL: [WireFormat; 4] = [
        WireFormat::OpenAiChatCompletions,
        WireFormat::OpenAiResponses,
        WireFormat::AnthropicMessages,
        WireFormat::GeminiGenerateContent,
    ];

    /// Classify an inference request path (without query string) into the
    /// response wire format it produces.
    ///
    /// This mirrors the path families accepted by the MITM's inference gate so
    /// the proxy can select an assembler for exactly the exchanges it already
    /// treats as LLM inference. Unknown paths return `None`; the caller then
    /// leaves the response on the untouched pass-through path.
    pub fn from_inference_path(path: &str) -> Option<Self> {
        let path = path.split('?').next().unwrap_or(path);
        if path.contains(":generateContent") || path.contains(":streamGenerateContent") {
            return Some(Self::GeminiGenerateContent);
        }
        if path == "/v1/messages" {
            return Some(Self::AnthropicMessages);
        }
        if path.ends_with("/chat/completions") {
            return Some(Self::OpenAiChatCompletions);
        }
        if path.ends_with("/responses")
            || path.contains("/backend-api/codex/responses")
            || path.contains("/responses/") && path.ends_with("/events")
        {
            return Some(Self::OpenAiResponses);
        }
        None
    }
}

/// How the provider frames one response for the assembler.
///
/// HTTP/2 is not a separate transport here: an HTTP/2 response body is the
/// same JSON or SSE byte stream carried in DATA frames, whose boundaries carry
/// no meaning (RFC 9113 §6.1), so an item assembled from HTTP/2 DATA frames
/// is the identical item assembled from the HTTP/1.1 body
/// ([`crate::Http2ResponseSource`] adds only the stream-level framing). A
/// WebSocket response is framed by messages instead of bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    /// One complete non-streaming JSON document.
    Json,
    /// A `text/event-stream` body.
    /// <https://html.spec.whatwg.org/multipage/server-sent-events.html>
    Sse,
    /// WebSocket messages, one provider event per text or binary message
    /// (RFC 6455; OpenAI Responses as Codex uses it).
    WebSocket,
}

impl Transport {
    /// Select the byte-stream transport from a response `Content-Type`
    /// value. A WebSocket upgrade has no response body; its caller selects
    /// [`Transport::WebSocket`] directly.
    pub fn from_content_type(content_type: &str) -> Self {
        if content_type.to_ascii_lowercase().contains("text/event-stream") {
            Self::Sse
        } else {
            Self::Json
        }
    }
}

/// Stable handle for one item within one response, assigned in the order the
/// provider opened items. It is independent of how the byte stream was
/// fragmented.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ItemRef(pub u32);

impl fmt::Display for ItemRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "item#{}", self.0)
    }
}

/// Stable handle for one raw provider frame (one SSE event, one JSON body, or
/// one WebSocket message), assigned in stream order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct FrameId(pub u64);

impl fmt::Display for FrameId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frame#{}", self.0)
    }
}

/// Half-open byte range `[start, end)` in the decoded response body (for a
/// WebSocket response, in the concatenation of its message payloads).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ByteSpan {
    /// Offset of the first byte.
    pub start: u64,
    /// Offset one past the last byte.
    pub end: u64,
}

impl ByteSpan {
    /// Number of bytes in the span.
    pub fn len(&self) -> u64 {
        self.end - self.start
    }

    /// Whether the span is empty.
    pub fn is_empty(&self) -> bool {
        self.end == self.start
    }
}

/// Provider position of an item inside its response. Positions are only
/// meaningful within one [`WireFormat`]:
///
/// | format     | `choice`         | `index`                        | `content_index` |
/// |------------|------------------|--------------------------------|-----------------|
/// | Chat       | `choices[].index`| `tool_calls[].index`, 0 = text | —               |
/// | Responses  | 0                | `output_index`                 | text part index |
/// | Anthropic  | 0                | content block `index`          | —               |
/// | Gemini     | candidate index  | function-call / text-run ordinal | —             |
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemPosition {
    /// Choice (OpenAI Chat) or candidate (Gemini) index.
    pub choice: u32,
    /// Item index within the choice or response.
    pub index: u32,
    /// Content-part index for Responses message text.
    pub content_index: Option<u32>,
}

/// Provider identifiers of an item. Identifiers are preserved verbatim; the
/// Active Proxy never derives or replaces them (`specs/Active-Proxy.md`
/// §"Identifier preservation").
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ItemIdentity {
    /// Provider response identifier (`chatcmpl-…`, `resp_…`, `msg_…`,
    /// Gemini `responseId`).
    pub response_id: Option<String>,
    /// Provider output-item identifier (Responses `fc_…`/`msg_…`/`ctc_…`).
    pub item_id: Option<String>,
    /// The identifier the matching tool result must echo (Chat and Responses
    /// `call_…`, Anthropic `toolu_…`, Gemini `functionCall.id`).
    pub call_id: Option<String>,
    /// Provider position of the item.
    pub position: ItemPosition,
}

/// How a provider carries tool arguments. The encoder must regenerate the
/// same carrier when it re-encodes a corrected item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArgumentCarrier {
    /// Arguments are a JSON document *encoded as a JSON string* (OpenAI
    /// `function.arguments` / Responses `arguments`).
    JsonString,
    /// Arguments are a structured JSON value (Anthropic `input`, Gemini
    /// `args`).
    JsonValue,
}

/// JSON tool arguments exactly as the provider produced them.
///
/// `text` is the exact argument text: the decoded `arguments` string, the
/// concatenated `partial_json` fragments, or the raw bytes of a structured
/// argument value. It may be malformed, since repairing malformed tool calls
/// is the Active Proxy's purpose; `value` is `None` in that case.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JsonArguments {
    text: String,
    #[serde(default, deserialize_with = "crate::plain_json::deserialize_option")]
    value: Option<serde_json::Value>,
    carrier: ArgumentCarrier,
}

impl JsonArguments {
    /// Build arguments from their exact text; the parsed value is derived,
    /// as plain JSON (no key changes how the text is read).
    pub fn new(text: String, carrier: ArgumentCarrier) -> Self {
        let value = crate::plain_json::from_str(&text).ok();
        Self {
            text,
            value,
            carrier,
        }
    }

    /// Exact argument text as produced by the provider.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Parsed argument value, or `None` when the text is not valid JSON.
    pub fn value(&self) -> Option<&serde_json::Value> {
        self.value.as_ref()
    }

    /// Provider carrier of the arguments.
    pub fn carrier(&self) -> ArgumentCarrier {
        self.carrier
    }

    /// Provider-neutral equality: equal parsed values, or equal exact text
    /// when either side is malformed. Whitespace differences between an
    /// Anthropic `partial_json` stream and the compact non-streaming `input`
    /// object do not make two otherwise identical calls different.
    pub fn equivalent(&self, other: &Self) -> bool {
        match (&self.value, &other.value) {
            (Some(left), Some(right)) => left == right,
            _ => self.text == other.text,
        }
    }
}

/// Input of a tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolInput {
    /// JSON arguments.
    Json(JsonArguments),
    /// Free-form text input (Responses `custom_tool_call`, e.g. Codex's
    /// grammar-constrained `apply_patch`).
    Freeform {
        /// Exact input text.
        text: String,
    },
}

impl ToolInput {
    /// Provider-neutral equality; see [`JsonArguments::equivalent`].
    pub fn equivalent(&self, other: &Self) -> bool {
        match (self, other) {
            (ToolInput::Json(left), ToolInput::Json(right)) => left.equivalent(right),
            (ToolInput::Freeform { text: left }, ToolInput::Freeform { text: right }) => {
                left == right
            }
            _ => false,
        }
    }
}

/// A complete tool call.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolCallItem {
    /// Tool name as emitted by the model.
    pub name: String,
    /// Complete tool input.
    pub input: ToolInput,
}

/// Channel of a text item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextChannel {
    /// Ordinary assistant output text.
    Output,
    /// A model refusal (OpenAI `refusal`).
    Refusal,
}

/// A complete text item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextItem {
    /// Text channel.
    pub channel: TextChannel,
    /// Complete text.
    pub text: String,
}

/// Provider-neutral content of a logical item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ItemBody {
    /// A complete tool call.
    ToolCall(ToolCallItem),
    /// A complete text item.
    Text(TextItem),
}

impl ItemBody {
    /// Item kind used by Active Proxy manifests and applicability filters.
    pub fn kind(&self) -> ItemKind {
        match self {
            ItemBody::ToolCall(_) => ItemKind::ToolCall,
            ItemBody::Text(_) => ItemKind::Text,
        }
    }

    /// Provider-neutral equality of two bodies.
    pub fn equivalent(&self, other: &Self) -> bool {
        match (self, other) {
            (ItemBody::ToolCall(left), ItemBody::ToolCall(right)) => {
                left.name == right.name && left.input.equivalent(&right.input)
            }
            (ItemBody::Text(left), ItemBody::Text(right)) => left == right,
            _ => false,
        }
    }
}

/// What part of an item a provider frame represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepresentationRole {
    /// The item's opening event (Chat first tool delta, Responses
    /// `output_item.added`, Anthropic `content_block_start`, Responses
    /// `content_part.added`).
    Start,
    /// An argument or text fragment.
    Delta,
    /// A completed-content snapshot preceding the item terminal
    /// (`function_call_arguments.done`, `output_text.done`).
    ContentDone,
    /// The item's own terminal event (`output_item.done`,
    /// `content_part.done`, `content_block_stop`, Chat `finish_reason`).
    Terminal,
    /// A complete item inside a single frame (non-streaming JSON body, or a
    /// Gemini `functionCall` part, which is never split).
    Snapshot,
    /// A restatement of an already completed item in a later frame
    /// (Responses `response.completed.output`, `output_item.done` of the
    /// message containing a finished text part). Echoes never belong to the
    /// immutable item; they are listed on the frame only.
    Echo,
}

/// One raw provider representation of an item.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Representation {
    /// Frame carrying the representation.
    pub frame: FrameId,
    /// Role of the representation.
    pub role: RepresentationRole,
    /// RFC 6901 JSON pointer to the representation inside the frame's JSON
    /// payload (`""` is the whole payload).
    pub pointer: String,
    /// Exact byte span of the represented JSON value in the response body,
    /// when it is known (always for non-streaming JSON bodies).
    pub value_span: Option<ByteSpan>,
}

/// A complete, immutable provider-neutral logical item.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LogicalItem {
    /// Stream-local handle.
    pub item_ref: ItemRef,
    /// Provider wire format the item was decoded from.
    pub format: WireFormat,
    /// Response transport the item was decoded from.
    pub transport: Transport,
    /// Provider identifiers.
    pub identity: ItemIdentity,
    /// Provider-neutral content.
    pub body: ItemBody,
    /// Every raw representation up to and including completion, in frame
    /// order.
    pub representations: Vec<Representation>,
    /// Raw provider bytes that were buffered for this item (the size charged
    /// against `AssemblyLimits::max_item_bytes`).
    pub buffered_bytes: u64,
}

impl LogicalItem {
    /// Item kind used by Active Proxy manifests and applicability filters.
    pub fn kind(&self) -> ItemKind {
        self.body.kind()
    }

    /// Tool call content, when the item is a tool call.
    pub fn tool_call(&self) -> Option<&ToolCallItem> {
        match &self.body {
            ItemBody::ToolCall(call) => Some(call),
            ItemBody::Text(_) => None,
        }
    }

    /// Text content, when the item is text.
    pub fn text(&self) -> Option<&TextItem> {
        match &self.body {
            ItemBody::Text(text) => Some(text),
            ItemBody::ToolCall(_) => None,
        }
    }

    /// Provider-neutral equivalence: same wire format, identifiers, position,
    /// and content, regardless of transport and raw framing.
    pub fn equivalent(&self, other: &Self) -> bool {
        self.format == other.format
            && self.identity == other.identity
            && self.body.equivalent(&other.body)
    }

    /// Classify a tool call as a file-write candidate using caller-supplied
    /// agent tool shapes.
    pub fn file_write_candidate(&self, shapes: &[FileWriteShape]) -> Option<FileWriteCandidate> {
        let call = self.tool_call()?;
        let ToolInput::Json(arguments) = &call.input else {
            return None;
        };
        let value = arguments.value()?;
        shapes.iter().find_map(|shape| {
            if shape.tool_name != call.name {
                return None;
            }
            let path = value.pointer(&shape.path_pointer)?.as_str()?;
            let content = value.pointer(&shape.content_pointer)?.as_str()?;
            Some(FileWriteCandidate {
                item_ref: self.item_ref,
                call_id: self.identity.call_id.clone(),
                tool_name: call.name.clone(),
                path: path.to_owned(),
                content: content.to_owned(),
                path_pointer: shape.path_pointer.clone(),
                content_pointer: shape.content_pointer.clone(),
            })
        })
    }
}

/// Argument shape of a tool that writes one whole file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FileWriteShape {
    /// Exact tool name.
    pub tool_name: String,
    /// RFC 6901 pointer to the path argument.
    pub path_pointer: String,
    /// RFC 6901 pointer to the complete file content argument.
    pub content_pointer: String,
}

impl FileWriteShape {
    /// Build a shape.
    pub fn new(tool_name: &str, path_pointer: &str, content_pointer: &str) -> Self {
        Self {
            tool_name: tool_name.to_owned(),
            path_pointer: path_pointer.to_owned(),
            content_pointer: content_pointer.to_owned(),
        }
    }

    /// Whole-file write tools of the agents Agent Harbor drives, as their
    /// native tool shapes are produced by
    /// `crates/llm-api-proxy/src/scenario/tool_profiles.rs`: Claude Code
    /// `Write`, Gemini CLI / Qwen Code `write_file`, OpenCode `write`
    /// (`filePath`), and Grok `write` (`file_path`). Provider profiles may
    /// pass a different table; the correction pipeline never guesses.
    pub fn builtin_agent_shapes() -> Vec<FileWriteShape> {
        vec![
            FileWriteShape::new("Write", "/file_path", "/content"),
            FileWriteShape::new("write_file", "/file_path", "/content"),
            FileWriteShape::new("write", "/filePath", "/content"),
            FileWriteShape::new("write", "/file_path", "/content"),
        ]
    }
}

/// A tool call recognized as writing one complete file (the formatter pilot's
/// mutation target in `specs/Active-Proxy.md` §"Pilot 2").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileWriteCandidate {
    /// Tool-call item carrying the write.
    pub item_ref: ItemRef,
    /// Call identifier of the tool call.
    pub call_id: Option<String>,
    /// Tool name.
    pub tool_name: String,
    /// Target path argument.
    pub path: String,
    /// Complete file content argument.
    pub content: String,
    /// Pointer to the path argument.
    pub path_pointer: String,
    /// Pointer to the content argument.
    pub content_pointer: String,
}

/// Response lifecycle transition.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleKind {
    /// Response started (`response.created`, `message_start`, first Chat
    /// chunk, first Gemini chunk).
    ResponseStarted,
    /// Provider progress notification (`response.in_progress`,
    /// `response.queued`).
    ResponseInProgress,
    /// A choice, candidate, or message reported its stop reason (`detail`).
    FinishReason,
    /// The response completed (`response.completed`, `message_stop`).
    ResponseCompleted,
    /// The provider reported an incomplete response (`response.incomplete`).
    ResponseIncomplete,
    /// The provider reported a failed response (`response.failed`).
    ResponseFailed,
    /// An in-stream provider error event.
    ProviderError,
    /// The OpenAI-style `data: [DONE]` sentinel.
    DoneSentinel,
    /// A keep-alive (`ping` event or SSE comment).
    KeepAlive,
}

/// A lifecycle event decoded from one frame.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LifecycleEvent {
    /// Frame carrying the event.
    pub frame: FrameId,
    /// Transition kind.
    pub kind: LifecycleKind,
    /// Provider response identifier, when known.
    pub response_id: Option<String>,
    /// Stop reason, status, or error type.
    pub detail: Option<String>,
}

/// Normalized cache-aware token accounting. Fields the provider did not report
/// are `None`; nothing is estimated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NormalizedUsage {
    /// Input tokens as reported (OpenAI includes cached tokens here;
    /// Anthropic reports uncached input only).
    pub input_tokens: Option<u64>,
    /// Output tokens.
    pub output_tokens: Option<u64>,
    /// Input tokens read from the provider prompt cache.
    pub cache_read_tokens: Option<u64>,
    /// Input tokens written to the provider prompt cache.
    pub cache_write_tokens: Option<u64>,
    /// Reasoning / thinking tokens.
    pub reasoning_tokens: Option<u64>,
    /// Total tokens, when reported.
    pub total_tokens: Option<u64>,
}

/// Provider usage decoded from one frame. `provider_fields` is the provider's
/// usage object verbatim; it stays authoritative (`specs/Active-Proxy.md`
/// §"Provider protocol encoder").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UsageReport {
    /// Frame carrying the usage.
    pub frame: FrameId,
    /// Verbatim provider usage object.
    #[serde(deserialize_with = "crate::plain_json::deserialize")]
    pub provider_fields: serde_json::Value,
    /// Normalized view.
    pub normalized: NormalizedUsage,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(name: &str, text: &str, carrier: ArgumentCarrier) -> LogicalItem {
        LogicalItem {
            item_ref: ItemRef(0),
            format: WireFormat::AnthropicMessages,
            transport: Transport::Sse,
            identity: ItemIdentity {
                response_id: Some("msg_1".to_owned()),
                item_id: None,
                call_id: Some("toolu_1".to_owned()),
                position: ItemPosition::default(),
            },
            body: ItemBody::ToolCall(ToolCallItem {
                name: name.to_owned(),
                input: ToolInput::Json(JsonArguments::new(text.to_owned(), carrier)),
            }),
            representations: Vec::new(),
            buffered_bytes: 0,
        }
    }

    #[test]
    fn equivalence_ignores_framing_but_not_content_or_identity() {
        crate::test_log::run_logged(
            "equivalence_ignores_framing_but_not_content_or_identity",
            |_log| {
                let streamed = call(
                    "Write",
                    r#"{"file_path": "a.rs", "content": "x"}"#,
                    ArgumentCarrier::JsonValue,
                );
                let compact = call(
                    "Write",
                    r#"{"file_path":"a.rs","content":"x"}"#,
                    ArgumentCarrier::JsonValue,
                );
                assert!(streamed.equivalent(&compact));

                let other_value = call(
                    "Write",
                    r#"{"file_path":"b.rs","content":"x"}"#,
                    ArgumentCarrier::JsonValue,
                );
                let other_name = call(
                    "Edit",
                    r#"{"file_path":"a.rs","content":"x"}"#,
                    ArgumentCarrier::JsonValue,
                );
                let mut other_call = compact.clone();
                other_call.identity.call_id = Some("toolu_2".to_owned());
                let mut other_format = compact.clone();
                other_format.format = WireFormat::GeminiGenerateContent;
                for different in [&other_value, &other_name, &other_call, &other_format] {
                    assert!(!compact.equivalent(different));
                }

                // Malformed arguments compare by exact text.
                let broken = call(
                    "Write",
                    r#"{"file_path": "a.rs""#,
                    ArgumentCarrier::JsonValue,
                );
                let broken_compact = call(
                    "Write",
                    r#"{"file_path":"a.rs""#,
                    ArgumentCarrier::JsonValue,
                );
                assert!(broken.equivalent(&broken.clone()));
                assert!(!broken.equivalent(&broken_compact));
                assert!(!broken.equivalent(&compact));

                // Free-form and text bodies.
                let freeform = |text: &str| ToolInput::Freeform {
                    text: text.to_owned(),
                };
                assert!(freeform("patch").equivalent(&freeform("patch")));
                assert!(!freeform("patch").equivalent(&freeform("other")));
                let json = ToolInput::Json(JsonArguments::new(
                    "{}".to_owned(),
                    ArgumentCarrier::JsonString,
                ));
                assert!(!freeform("{}").equivalent(&json));
                assert!(!json.equivalent(&freeform("{}")));
                let text = |t: &str| {
                    ItemBody::Text(TextItem {
                        channel: TextChannel::Output,
                        text: t.to_owned(),
                    })
                };
                assert!(text("a").equivalent(&text("a")));
                assert!(!text("a").equivalent(&text("b")));
                assert!(!text("a").equivalent(&compact.body));
                assert!(!compact.body.equivalent(&text("a")));
            },
        );
    }

    #[test]
    fn file_write_candidates_match_name_and_both_pointers() {
        crate::test_log::run_logged(
            "file_write_candidates_match_name_and_both_pointers",
            |_log| {
                let shapes = FileWriteShape::builtin_agent_shapes();
                let opencode = call(
                    "write",
                    r#"{"filePath":"a.rs","content":"x"}"#,
                    ArgumentCarrier::JsonString,
                );
                let candidate = opencode.file_write_candidate(&shapes).expect("OpenCode write");
                assert_eq!(
                    (candidate.path.as_str(), candidate.content.as_str()),
                    ("a.rs", "x")
                );
                assert_eq!(candidate.path_pointer, "/filePath");
                assert_eq!(candidate.call_id.as_deref(), Some("toolu_1"));
                let grok = call(
                    "write",
                    r#"{"file_path":"b.rs","content":"y"}"#,
                    ArgumentCarrier::JsonString,
                );
                assert_eq!(
                    grok.file_write_candidate(&shapes).map(|c| c.path),
                    Some("b.rs".to_owned())
                );
                // Same argument names on a tool that is not a whole-file write.
                let shell = call(
                    "shell",
                    r#"{"file_path":"a.rs","content":"x"}"#,
                    ArgumentCarrier::JsonString,
                );
                assert!(shell.file_write_candidate(&shapes).is_none());
                // Missing content, non-string content, and malformed arguments.
                for args in [
                    r#"{"file_path":"a.rs"}"#,
                    r#"{"file_path":"a.rs","content":1}"#,
                    r#"{"file_path":"#,
                ] {
                    assert!(
                        call("Write", args, ArgumentCarrier::JsonValue)
                            .file_write_candidate(&shapes)
                            .is_none()
                    );
                }
            },
        );
    }
}
