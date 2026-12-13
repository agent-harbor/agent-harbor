// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Read an AntiGravity conversation from its trajectory store instead of a
//! transcript mirror.
//!
//! AntiGravity keeps every conversation as a trajectory of steps. The CLI
//! (`agy`) and the current app write it to the SQLite store
//! `<root>/conversations/<id>.db` (one `steps` row per step, its
//! `step_payload` a `gemini_coder.Step` protobuf message). The IDE wrote it
//! to `<root>/conversations/<id>.pb`: one `gemini_coder.Trajectory` message
//! (its field 2 the repeated steps), encrypted with AES-256-GCM. The
//! `brain/<id>/.system_generated/logs/transcript*.jsonl` mirrors exist only
//! for conversations `agy` mirrored; a conversation the IDE held, or one whose
//! mirror is gone, has only the store (FSA2m classes M4 and M5).
//!
//! This module renders each step as the JSON record the transcript mirror
//! would hold for it (`step_index`, `source`, `type`, `status`,
//! `created_at`, `content`, `thinking`, `tool_calls`), so the one transcript
//! parser ([`crate::session_watchers::AntiGravitySessionWatcher`]) converts
//! both sources. A store records more than the mirror, and the rendering
//! keeps two of those facts because they make the conversion exact:
//!
//! - `tool_calls[].id`: the call ID `agy` gives every call
//!   (`ChatToolCall.id`);
//! - `tool_call`: the call a tool step answers (`CortexStepMetadata.tool_call`),
//!   with the same ID. A planner step whose content was cleared still has its
//!   calls recorded on the steps that answer them.
//!
//! # Where the field numbers come from
//!
//! Neither store carries a schema. The field numbers below are those of the
//! `FileDescriptorProto`s embedded in `agy` 1.3.6 and in the Antigravity
//! 2.24.0 language server (`third_party/gemini_coder/proto/trajectory.proto`,
//! `third_party/jetski/cortex_pb/cortex.proto` and
//! `third_party/jetski/codeium_common_pb/codeium_common.proto`); both binaries
//! agree on every field used here. Messages are decoded with `prost` against
//! structs that declare only the fields read, so every other field is skipped
//! as the protobuf wire format allows
//! (<https://protobuf.dev/programming-guides/encoding/>). The oneof `step`
//! of `gemini_coder.Step` is declared as independent optional fields, which
//! is wire-compatible. `docs/research/AntiGravity-Session-File-Format.md`
//! ("The trajectory stores") records the derivation.
//!
//! # The `.pb` encryption
//!
//! The language server's `proto_saver.DiskSaver` seals each file with
//! AES-256-GCM: a 12-byte random nonce, then the ciphertext and its 16-byte
//! tag, with no associated data
//! (<https://pkg.go.dev/crypto/cipher#NewGCM>). The key is a 32-byte constant
//! compiled into the language server (`setUpTrajectorySaver` passes it to
//! `proto_saver.WithEncryptionKey`); it is the same in every build observed
//! and involves no per-user secret, Keychain item or prompt. The plaintext
//! is an uncompressed protobuf message.
//!
//! Everything here reads its input and nothing else: the SQLite store is
//! opened read-only with the untrusted-database hardening of
//! `ah-foreign-sqlite`, and a `.pb` file is read whole and decrypted in
//! memory.

use std::path::{Path, PathBuf};

use aes_gcm::aead::{Aead, KeyInit};
use aes_gcm::{Aes256Gcm, Nonce};
use prost::Message as _;
use serde_json::{Map, Value, json};

use crate::session_watchers::read_bounded_blocking;
use crate::session_watchers::store_value_bounds::{
    CappedValueReader, MAX_RECORD_VALUE_BYTES, StoreValue, limit_value_length,
};

/// The key the AntiGravity language server seals `conversations/<id>.pb`
/// with (see the module docs). A compiled-in constant of the vendor's
/// binary, not a secret of the user.
const PB_ENCRYPTION_KEY: &[u8; 32] = b"safeCodeiumworldKeYsecretBalloon";

/// The AES-GCM nonce length (`cipher.NewGCM`'s standard nonce size).
const PB_NONCE_LEN: usize = 12;

/// The AES-GCM tag length.
const PB_TAG_LEN: usize = 16;

/// Which trajectory store a path is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgyStoreKind {
    /// `conversations/<id>.db`, the SQLite trajectory store.
    Database,
    /// `conversations/<id>.pb`, the IDE's encrypted protobuf trajectory.
    Protobuf,
}

impl AgyStoreKind {
    /// The store kind a path names by its layout: a `<uuid>.db` or
    /// `<uuid>.pb` file. Purely structural; it never reads the filesystem.
    pub fn of_path(path: &Path) -> Option<Self> {
        let stem = path.file_stem()?.to_str()?;
        if uuid::Uuid::parse_str(stem).is_err() {
            return None;
        }
        match path.extension()?.to_str()? {
            "db" => Some(Self::Database),
            "pb" => Some(Self::Protobuf),
            _ => None,
        }
    }

    /// Can a store file of `len` bytes hold any step at all?
    ///
    /// A SQLite database starts with its 100-byte header
    /// (<https://www.sqlite.org/fileformat.html#the_database_header>), and a
    /// sealed `.pb` is at least its nonce and tag. A shorter file (an empty
    /// placeholder, a truncated copy) holds no trajectory, so it must not
    /// shadow a transcript of the same conversation
    /// ([`super::source::AgyCopyCompleteness`]). Size is all that is checked:
    /// discovery ranks hundreds of copies and must not open each one.
    pub fn may_hold_steps(self, len: u64) -> bool {
        const SQLITE_HEADER_LEN: u64 = 100;
        match self {
            Self::Database => len >= SQLITE_HEADER_LEN,
            Self::Protobuf => len >= (PB_NONCE_LEN + PB_TAG_LEN) as u64,
        }
    }

    /// The value of a rendered record's `record_origin` field.
    pub fn record_origin(self) -> &'static str {
        match self {
            Self::Database => "conversation-database",
            Self::Protobuf => "conversation-protobuf",
        }
    }
}

/// Why a trajectory store could not be read.
#[derive(Debug, thiserror::Error)]
pub enum AgyStoreError {
    #[error("{} is not an AntiGravity trajectory store (conversations/<id>.db or .pb)", .0.display())]
    NotAStore(PathBuf),
    #[error("cannot read AntiGravity trajectory store {}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot open AntiGravity conversation database {}: {source}", .path.display())]
    Open {
        path: PathBuf,
        source: Box<ah_foreign_sqlite::ForeignSqliteError>,
    },
    #[error("cannot read the steps of AntiGravity conversation database {}: {source}", .path.display())]
    Query {
        path: PathBuf,
        source: rusqlite::Error,
    },
    #[error(
        "cannot decrypt AntiGravity conversation {}: it is not sealed with the language \
         server's AES-256-GCM key (a different AntiGravity release, or not a trajectory)",
        .0.display()
    )]
    Decrypt(PathBuf),
    #[error(
        "cannot decode AntiGravity trajectory {} as gemini_coder.Trajectory (has the format \
         changed?): {source}",
        .path.display()
    )]
    Decode {
        path: PathBuf,
        source: prost::DecodeError,
    },
}

// ---------------------------------------------------------------------------
// The messages read (field numbers: see the module docs)
// ---------------------------------------------------------------------------

/// `google.protobuf.Timestamp`.
#[derive(Clone, PartialEq, prost::Message)]
struct Timestamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

/// `gemini_coder.Trajectory`.
#[derive(Clone, PartialEq, prost::Message)]
struct Trajectory {
    #[prost(string, tag = "1")]
    trajectory_id: String,
    #[prost(message, repeated, tag = "2")]
    steps: Vec<Step>,
    #[prost(string, tag = "6")]
    cascade_id: String,
    /// `exa.cortex_pb.CortexTrajectoryMetadata`, decoded by
    /// [`super::metadata::decode_workspace_uris`].
    #[prost(bytes = "vec", optional, tag = "7")]
    metadata: Option<Vec<u8>>,
}

/// `exa.codeium_common_pb.ChatToolCall`.
#[derive(Clone, PartialEq, prost::Message)]
struct ChatToolCall {
    #[prost(string, tag = "1")]
    id: String,
    #[prost(string, tag = "2")]
    name: String,
    #[prost(string, tag = "3")]
    arguments_json: String,
}

/// `exa.cortex_pb.CortexStepMetadata`.
#[derive(Clone, PartialEq, prost::Message)]
struct StepMetadata {
    #[prost(message, optional, tag = "1")]
    created_at: Option<Timestamp>,
    #[prost(int32, tag = "3")]
    source: i32,
    #[prost(message, optional, tag = "4")]
    tool_call: Option<ChatToolCall>,
}

/// `exa.cortex_pb.CortexErrorDetails`.
#[derive(Clone, PartialEq, prost::Message)]
struct ErrorDetails {
    #[prost(string, tag = "1")]
    user_error_message: String,
    #[prost(string, tag = "2")]
    short_error: String,
    #[prost(string, tag = "3")]
    full_error: String,
    #[prost(string, tag = "9")]
    model_error_message: String,
}

impl ErrorDetails {
    /// The most specific message the details hold.
    fn message(&self) -> Option<&str> {
        [
            &self.user_error_message,
            &self.short_error,
            &self.model_error_message,
            &self.full_error,
        ]
        .into_iter()
        .map(|text| text.trim())
        .find(|text| !text.is_empty())
    }
}

/// `exa.codeium_common_pb.TextOrScopeItem` (the `text` chunk only).
#[derive(Clone, PartialEq, prost::Message)]
struct TextOrScopeItem {
    #[prost(string, optional, tag = "1")]
    text: Option<String>,
}

/// `exa.cortex_pb.CortexStepUserInput`.
#[derive(Clone, PartialEq, prost::Message)]
struct UserInput {
    #[prost(string, tag = "1")]
    query: String,
    #[prost(string, tag = "2")]
    user_response: String,
    #[prost(message, repeated, tag = "3")]
    items: Vec<TextOrScopeItem>,
}

/// `exa.cortex_pb.CortexStepPlannerResponse`.
#[derive(Clone, PartialEq, prost::Message)]
struct PlannerResponse {
    #[prost(string, tag = "1")]
    response: String,
    #[prost(string, tag = "3")]
    thinking: String,
    #[prost(message, repeated, tag = "7")]
    tool_calls: Vec<ChatToolCall>,
    #[prost(string, tag = "8")]
    modified_response: String,
}

/// `exa.cortex_pb.CortexStepViewFile`.
#[derive(Clone, PartialEq, prost::Message)]
struct ViewFile {
    #[prost(string, tag = "1")]
    absolute_path_uri: String,
    #[prost(string, tag = "4")]
    content: String,
    #[prost(string, tag = "9")]
    raw_content: String,
}

/// `exa.cortex_pb.ListDirectoryResult`.
#[derive(Clone, PartialEq, prost::Message)]
struct ListDirectoryResult {
    #[prost(string, tag = "1")]
    name: String,
    #[prost(bool, tag = "2")]
    is_dir: bool,
}

/// `exa.cortex_pb.CortexStepListDirectory`.
#[derive(Clone, PartialEq, prost::Message)]
struct ListDirectory {
    #[prost(string, tag = "1")]
    directory_path_uri: String,
    #[prost(string, repeated, tag = "2")]
    children: Vec<String>,
    #[prost(message, repeated, tag = "3")]
    results: Vec<ListDirectoryResult>,
}

/// `exa.cortex_pb.CortexStepCodeAction`.
#[derive(Clone, PartialEq, prost::Message)]
struct CodeAction {
    #[prost(string, tag = "8")]
    code_instruction: String,
    #[prost(string, tag = "26")]
    description: String,
}

/// `exa.cortex_pb.GrepSearchResult`.
#[derive(Clone, PartialEq, prost::Message)]
struct GrepSearchResult {
    #[prost(string, tag = "1")]
    relative_path: String,
    #[prost(uint32, tag = "2")]
    line_number: u32,
    #[prost(string, tag = "3")]
    content: String,
}

/// `exa.cortex_pb.CortexStepGrepSearch`.
#[derive(Clone, PartialEq, prost::Message)]
struct GrepSearch {
    #[prost(string, tag = "1")]
    query: String,
    #[prost(string, tag = "3")]
    raw_output: String,
    #[prost(message, repeated, tag = "4")]
    results: Vec<GrepSearchResult>,
    #[prost(string, tag = "5")]
    grep_error: String,
}

/// `exa.cortex_pb.CortexStepFind`.
#[derive(Clone, PartialEq, prost::Message)]
struct Find {
    #[prost(string, tag = "8")]
    find_error: String,
    #[prost(string, tag = "11")]
    raw_output: String,
    #[prost(string, tag = "14")]
    truncated_output: String,
}

/// `exa.cortex_pb.RunCommandOutput`.
#[derive(Clone, PartialEq, prost::Message)]
struct RunCommandOutput {
    #[prost(string, tag = "1")]
    full: String,
    #[prost(string, tag = "2")]
    truncated: String,
}

impl RunCommandOutput {
    fn text(&self) -> &str {
        if self.full.is_empty() {
            &self.truncated
        } else {
            &self.full
        }
    }
}

/// `exa.cortex_pb.CortexStepRunCommand`.
#[derive(Clone, PartialEq, prost::Message)]
struct RunCommand {
    #[prost(string, tag = "1")]
    command: String,
    #[prost(string, tag = "4")]
    stdout: String,
    #[prost(string, tag = "5")]
    stderr: String,
    #[prost(int32, optional, tag = "6")]
    exit_code: Option<i32>,
    #[prost(message, optional, tag = "21")]
    combined_output: Option<RunCommandOutput>,
    #[prost(string, tag = "23")]
    command_line: String,
}

/// `exa.cortex_pb.CortexStepCommandStatus`.
#[derive(Clone, PartialEq, prost::Message)]
struct CommandStatus {
    #[prost(string, tag = "3")]
    stdout: String,
    #[prost(string, tag = "4")]
    stderr: String,
    #[prost(int32, optional, tag = "5")]
    exit_code: Option<i32>,
    #[prost(string, tag = "9")]
    combined: String,
}

/// `exa.cortex_pb.CortexStepSendCommandInput`.
#[derive(Clone, PartialEq, prost::Message)]
struct SendCommandInput {
    #[prost(string, tag = "2")]
    input: String,
    #[prost(message, optional, tag = "8")]
    output: Option<RunCommandOutput>,
}

/// `exa.codeium_common_pb.KnowledgeBaseItem` (the text it carries).
#[derive(Clone, PartialEq, prost::Message)]
struct KnowledgeBaseItem {
    #[prost(string, tag = "2")]
    text: String,
    #[prost(string, tag = "3")]
    url: String,
    #[prost(string, tag = "4")]
    title: String,
    #[prost(string, tag = "7")]
    summary: String,
}

/// `exa.cortex_pb.CortexStepReadUrlContent`.
#[derive(Clone, PartialEq, prost::Message)]
struct ReadUrlContent {
    #[prost(string, tag = "1")]
    url: String,
    #[prost(message, optional, tag = "2")]
    web_document: Option<KnowledgeBaseItem>,
}

/// `exa.cortex_pb.CortexStepSearchWeb`.
#[derive(Clone, PartialEq, prost::Message)]
struct SearchWeb {
    #[prost(string, tag = "1")]
    query: String,
    #[prost(message, repeated, tag = "2")]
    web_documents: Vec<KnowledgeBaseItem>,
    #[prost(string, tag = "5")]
    summary: String,
}

/// `exa.cortex_pb.CortexStepMcpTool` (its text result).
#[derive(Clone, PartialEq, prost::Message)]
struct McpTool {
    #[prost(string, optional, tag = "3")]
    result_string: Option<String>,
}

/// A step message whose payload is one `content` string (field 1):
/// `CortexStepConversationHistory`, `CortexStepKnowledgeArtifacts`,
/// `CortexStepEphemeralMessage` and `CortexStepDirectoryRules`.
#[derive(Clone, PartialEq, prost::Message)]
struct ContentOnly {
    #[prost(string, tag = "1")]
    content: String,
}

/// `exa.cortex_pb.CortexStepSystemMessage`.
#[derive(Clone, PartialEq, prost::Message)]
struct SystemMessage {
    #[prost(string, tag = "1")]
    message: String,
}

/// `exa.cortex_pb.CortexStepErrorMessage`.
#[derive(Clone, PartialEq, prost::Message)]
struct ErrorMessage {
    #[prost(message, optional, tag = "3")]
    error: Option<ErrorDetails>,
}

/// `exa.cortex_pb.CortexStepCheckpoint` (the summaries it carries).
#[derive(Clone, PartialEq, prost::Message)]
struct Checkpoint {
    #[prost(string, tag = "4")]
    user_intent: String,
    #[prost(string, tag = "5")]
    session_summary: String,
    #[prost(string, tag = "6")]
    code_change_summary: String,
}

/// `exa.cortex_pb.SubagentSpec`.
#[derive(Clone, PartialEq, prost::Message)]
struct SubagentSpec {
    #[prost(string, tag = "1")]
    type_name: String,
    #[prost(string, tag = "2")]
    role: String,
    #[prost(string, tag = "3")]
    initial_prompt: String,
}

/// `exa.cortex_pb.SubagentResult`.
#[derive(Clone, PartialEq, prost::Message)]
struct SubagentResult {
    #[prost(string, tag = "1")]
    conversation_id: String,
}

/// `exa.cortex_pb.CortexStepInvokeSubagent`.
#[derive(Clone, PartialEq, prost::Message)]
struct InvokeSubagent {
    #[prost(string, tag = "1")]
    subagent_name: String,
    #[prost(string, tag = "2")]
    prompt: String,
    #[prost(string, tag = "5")]
    conversation_id: String,
    #[prost(message, repeated, tag = "9")]
    subagents: Vec<SubagentSpec>,
    #[prost(message, repeated, tag = "10")]
    results: Vec<SubagentResult>,
}

/// `exa.cortex_pb.GenericStepResult` (its text result).
#[derive(Clone, PartialEq, prost::Message)]
struct GenericStepResult {
    #[prost(string, tag = "1")]
    result: String,
}

/// `exa.cortex_pb.CortexStepGeneric`.
#[derive(Clone, PartialEq, prost::Message)]
struct Generic {
    #[prost(message, optional, tag = "2")]
    result: Option<GenericStepResult>,
}

/// `exa.cortex_pb.AskQuestionEntry`.
#[derive(Clone, PartialEq, prost::Message)]
struct AskQuestionEntry {
    #[prost(string, tag = "1")]
    question: String,
    #[prost(string, tag = "5")]
    write_in_response: String,
}

/// `exa.cortex_pb.CortexStepAskQuestion`.
#[derive(Clone, PartialEq, prost::Message)]
struct AskQuestion {
    #[prost(message, repeated, tag = "1")]
    questions: Vec<AskQuestionEntry>,
}

/// `exa.cortex_pb.CortexStepCodeAcknowledgement`.
#[derive(Clone, PartialEq, prost::Message)]
struct CodeAcknowledgement {
    #[prost(bool, tag = "3")]
    is_accept: bool,
    #[prost(string, tag = "4")]
    written_feedback: String,
}

/// `exa.cortex_pb.CortexStepWriteToFile`.
#[derive(Clone, PartialEq, prost::Message)]
struct WriteToFile {
    #[prost(string, tag = "1")]
    target_file_uri: String,
    #[prost(string, repeated, tag = "2")]
    code_content: Vec<String>,
}

/// `exa.cortex_pb.CortexStepNotifyUser`.
#[derive(Clone, PartialEq, prost::Message)]
struct NotifyUser {
    #[prost(string, tag = "2")]
    notification_content: String,
}

/// `exa.cortex_pb.CortexStepTaskBoundary`.
#[derive(Clone, PartialEq, prost::Message)]
struct TaskBoundary {
    #[prost(string, tag = "1")]
    task_name: String,
    #[prost(string, tag = "3")]
    task_summary: String,
}

/// `exa.cortex_pb.CortexStepFinish`.
#[derive(Clone, PartialEq, prost::Message)]
struct Finish {
    #[prost(string, tag = "2")]
    output_string: String,
}

/// `gemini_coder.Step`, with the oneof `step` members it renders.
#[derive(Clone, PartialEq, prost::Message)]
struct Step {
    #[prost(int32, tag = "1")]
    step_type: i32,
    #[prost(int32, tag = "4")]
    status: i32,
    #[prost(message, optional, tag = "5")]
    metadata: Option<StepMetadata>,
    #[prost(message, optional, tag = "31")]
    error: Option<ErrorDetails>,
    #[prost(message, optional, tag = "10")]
    code_action: Option<CodeAction>,
    #[prost(message, optional, tag = "12")]
    finish: Option<Finish>,
    #[prost(message, optional, tag = "13")]
    grep_search: Option<GrepSearch>,
    #[prost(message, optional, tag = "14")]
    view_file: Option<ViewFile>,
    #[prost(message, optional, tag = "15")]
    list_directory: Option<ListDirectory>,
    #[prost(message, optional, tag = "19")]
    user_input: Option<UserInput>,
    #[prost(message, optional, tag = "20")]
    planner_response: Option<PlannerResponse>,
    #[prost(message, optional, tag = "23")]
    write_to_file: Option<WriteToFile>,
    #[prost(message, optional, tag = "24")]
    error_message: Option<ErrorMessage>,
    #[prost(message, optional, tag = "28")]
    run_command: Option<RunCommand>,
    #[prost(message, optional, tag = "30")]
    checkpoint: Option<Checkpoint>,
    #[prost(message, optional, tag = "34")]
    find: Option<Find>,
    #[prost(message, optional, tag = "37")]
    command_status: Option<CommandStatus>,
    #[prost(message, optional, tag = "40")]
    read_url_content: Option<ReadUrlContent>,
    #[prost(message, optional, tag = "42")]
    search_web: Option<SearchWeb>,
    #[prost(message, optional, tag = "47")]
    mcp_tool: Option<McpTool>,
    #[prost(message, optional, tag = "93")]
    task_boundary: Option<TaskBoundary>,
    #[prost(message, optional, tag = "94")]
    notify_user: Option<NotifyUser>,
    #[prost(message, optional, tag = "95")]
    code_acknowledgement: Option<CodeAcknowledgement>,
    #[prost(message, optional, tag = "103")]
    ephemeral_message: Option<ContentOnly>,
    #[prost(message, optional, tag = "111")]
    conversation_history: Option<ContentOnly>,
    #[prost(message, optional, tag = "112")]
    knowledge_artifacts: Option<ContentOnly>,
    #[prost(message, optional, tag = "113")]
    send_command_input: Option<SendCommandInput>,
    #[prost(message, optional, tag = "114")]
    system_message: Option<SystemMessage>,
    #[prost(message, optional, tag = "140")]
    generic: Option<Generic>,
    #[prost(message, optional, tag = "143")]
    invoke_subagent: Option<InvokeSubagent>,
    #[prost(message, optional, tag = "154")]
    ask_question: Option<AskQuestion>,
    #[prost(message, optional, tag = "156")]
    directory_rules: Option<ContentOnly>,
}

// ---------------------------------------------------------------------------
// Enum names (from the embedded descriptors)
// ---------------------------------------------------------------------------

/// `exa.cortex_pb.CortexStepType` without its `CORTEX_STEP_TYPE_` prefix:
/// the `type` value the transcript mirror writes for the step.
pub fn step_type_name(value: i32) -> Option<&'static str> {
    Some(match value {
        0 => "UNSPECIFIED",
        1 => "DUMMY",
        2 => "FINISH",
        3 => "PLAN_INPUT",
        4 => "MQUERY",
        5 => "CODE_ACTION",
        6 => "GIT_COMMIT",
        7 => "GREP_SEARCH",
        8 => "VIEW_FILE",
        9 => "LIST_DIRECTORY",
        10 => "COMPILE",
        13 => "VIEW_CODE_ITEM",
        14 => "USER_INPUT",
        15 => "PLANNER_RESPONSE",
        17 => "ERROR_MESSAGE",
        21 => "RUN_COMMAND",
        23 => "CHECKPOINT",
        24 => "PROPOSE_CODE",
        25 => "FIND",
        27 => "SUGGESTED_RESPONSES",
        28 => "COMMAND_STATUS",
        29 => "MEMORY",
        31 => "READ_URL_CONTENT",
        32 => "VIEW_CONTENT_CHUNK",
        33 => "SEARCH_WEB",
        34 => "RETRIEVE_MEMORY",
        38 => "MCP_TOOL",
        39 => "MANAGER_FEEDBACK",
        40 => "TOOL_CALL_PROPOSAL",
        41 => "TOOL_CALL_CHOICE",
        42 => "TRAJECTORY_CHOICE",
        45 => "CLIPBOARD",
        47 => "VIEW_FILE_OUTLINE",
        49 => "POST_PR_REVIEW",
        51 => "LIST_RESOURCES",
        52 => "READ_RESOURCE",
        53 => "LINT_DIFF",
        54 => "FIND_ALL_REFERENCES",
        55 => "BRAIN_UPDATE",
        56 => "OPEN_BROWSER_URL",
        57 => "RUN_EXTENSION_CODE",
        59 => "PROPOSAL_FEEDBACK",
        60 => "TRAJECTORY_SEARCH",
        61 => "EXECUTE_BROWSER_JAVASCRIPT",
        62 => "LIST_BROWSER_PAGES",
        63 => "CAPTURE_BROWSER_SCREENSHOT",
        64 => "CLICK_BROWSER_PIXEL",
        65 => "READ_TERMINAL",
        66 => "CAPTURE_BROWSER_CONSOLE_LOGS",
        67 => "READ_BROWSER_PAGE",
        68 => "BROWSER_GET_DOM",
        73 => "CODE_SEARCH",
        74 => "BROWSER_INPUT",
        75 => "BROWSER_MOVE_MOUSE",
        76 => "BROWSER_SELECT_OPTION",
        77 => "BROWSER_SCROLL_UP",
        78 => "BROWSER_SCROLL_DOWN",
        79 => "BROWSER_CLICK_ELEMENT",
        80 => "BROWSER_PRESS_KEY",
        81 => "TASK_BOUNDARY",
        82 => "NOTIFY_USER",
        83 => "CODE_ACKNOWLEDGEMENT",
        84 => "INTERNAL_SEARCH",
        85 => "BROWSER_SUBAGENT",
        86 => "FILE_CHANGE",
        87 => "MOVE",
        88 => "BROWSER_SCROLL",
        89 => "KNOWLEDGE_GENERATION",
        90 => "EPHEMERAL_MESSAGE",
        91 => "GENERATE_IMAGE",
        92 => "DELETE_DIRECTORY",
        93 => "COMPILE_APPLET",
        94 => "INSTALL_APPLET_DEPENDENCIES",
        95 => "INSTALL_APPLET_PACKAGE",
        96 => "BROWSER_RESIZE_WINDOW",
        97 => "BROWSER_DRAG_PIXEL_TO_PIXEL",
        98 => "CONVERSATION_HISTORY",
        99 => "KNOWLEDGE_ARTIFACTS",
        100 => "SEND_COMMAND_INPUT",
        101 => "SYSTEM_MESSAGE",
        102 => "WAIT",
        103 => "AGENCY_TOOL_CALL",
        104 => "CIDER_AGENT_DUMMY",
        105 => "BUILD_CLEANER",
        106 => "BLAZE_BUILD_TARGETS",
        107 => "BLAZE_TEST_TARGETS",
        108 => "SET_UP_FIREBASE",
        109 => "MOMA",
        110 => "RESTART_DEV_SERVER",
        111 => "DEPLOY_FIREBASE",
        112 => "SHELL_EXEC",
        113 => "BROWSER_MOUSE_WHEEL",
        114 => "LINT_APPLET",
        116 => "KI_INSERTION",
        117 => "RETRIEVE_CONTENT",
        118 => "CRITIQUE",
        119 => "FINDINGS",
        120 => "BROWSER_MOUSE_UP",
        121 => "BROWSER_MOUSE_DOWN",
        122 => "WORKSPACE_API",
        123 => "BROWSER_LIST_NETWORK_REQUESTS",
        124 => "BROWSER_GET_NETWORK_REQUEST",
        125 => "BROWSER_REFRESH_PAGE",
        126 => "EDIT_NOTEBOOK",
        127 => "INVOKE_SUBAGENT",
        128 => "WRITE_BLOB",
        129 => "READ_NOTEBOOK",
        130 => "PROPOSE_AI_COMMENTS",
        131 => "START_CODE_REVIEW",
        132 => "GENERIC",
        133 => "SET_UP_CLOUD_SQL",
        134 => "EXECUTE_NOTEBOOK",
        135 => "CLOUD_SQL_UPDATE_SCHEMA",
        136 => "RPC_ACTION",
        137 => "CLOUD_SQL_EXECUTE_SQL",
        138 => "ASK_QUESTION",
        139 => "DIRECTORY_RULES",
        140 => "TOOL_SEARCH",
        _ => return None,
    })
}

/// `exa.cortex_pb.CortexStepStatus` without its prefix, as the mirror
/// writes it (`DONE`, `RUNNING`, …).
fn step_status_name(value: i32) -> String {
    match value {
        0 => "UNSPECIFIED",
        1 => "PENDING",
        2 => "RUNNING",
        3 => "DONE",
        4 => "INVALID",
        5 => "CLEARED",
        6 => "CANCELED",
        7 => "ERROR",
        8 => "GENERATING",
        9 => "WAITING",
        11 => "QUEUED",
        12 => "INTERRUPTED",
        other => return format!("STATUS_{other}"),
    }
    .to_string()
}

/// `exa.cortex_pb.CortexStepSource` without its prefix, as the mirror
/// writes it (`MODEL`, `USER_EXPLICIT`, `SYSTEM`).
fn step_source_name(value: i32) -> String {
    match value {
        0 => "UNSPECIFIED",
        2 => "MODEL",
        3 => "USER_IMPLICIT",
        4 => "USER_EXPLICIT",
        5 => "SYSTEM",
        6 => "SYSTEM_SDK",
        other => return format!("SOURCE_{other}"),
    }
    .to_string()
}

// ---------------------------------------------------------------------------
// Reading a store
// ---------------------------------------------------------------------------

/// One step of a trajectory store, rendered as a transcript record.
#[derive(Debug, Clone, PartialEq)]
pub struct AgyStoreRecord {
    /// The step's index (`steps.idx`, or its position in the trajectory).
    pub step_index: u64,
    /// The rendered record as one line of JSON, without a newline.
    pub json: String,
}

/// A trajectory store read whole.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AgyStoreRead {
    /// Every step in index order.
    pub records: Vec<AgyStoreRecord>,
    /// A `.pb` trajectory's `cascade_id` (else its `trajectory_id`). A `.db`
    /// names its conversation in `trajectory_meta`, which
    /// [`super::metadata::read_conversation_metadata`] reads.
    pub conversation_id: Option<String>,
    /// A `.pb` trajectory's `CortexTrajectoryMetadata`, undecoded.
    pub trajectory_metadata: Option<Vec<u8>>,
}

/// Read every step of the trajectory store at `path` and render it
/// ([`render_step`]).
pub fn read_store(path: &Path) -> Result<AgyStoreRead, AgyStoreError> {
    match AgyStoreKind::of_path(path) {
        Some(AgyStoreKind::Database) => read_database(path, 0),
        Some(AgyStoreKind::Protobuf) => read_protobuf(path),
        None => Err(AgyStoreError::NotAStore(path.to_path_buf())),
    }
}

/// Read the steps of the SQLite store at `database` whose index is at least
/// `from_index`, rendered, in index order.
pub fn read_database(database: &Path, from_index: u64) -> Result<AgyStoreRead, AgyStoreError> {
    read_database_within(database, from_index, u64::MAX)
}

/// [`read_database`], ending after the step whose values take the bytes
/// read past `budget`: a watcher reads the rest from the next step on its
/// next poll, so one poll's memory is bounded (SEC-681). Each value is fetched
/// only when it is at most a record's length ([`MAX_RECORD_VALUE_BYTES`]):
/// a longer payload renders the step from its plain columns, as a payload
/// that does not decode does, and is never read.
pub fn read_database_within(
    database: &Path,
    from_index: u64,
    budget: u64,
) -> Result<AgyStoreRead, AgyStoreError> {
    let conn = open_database(database)?;
    let query_error = |source| AgyStoreError::Query {
        path: database.to_path_buf(),
        source,
    };
    // The blob columns are never selected: their `typeof()` is (answered
    // from the record header), and each value is fetched by `rowid` through
    // a reader that measures it first (SEC-681, `store_value_bounds`).
    let mut stmt = conn
        .prepare(
            "SELECT idx, step_type, status, rowid, typeof(metadata), typeof(error_details), \
             typeof(step_payload) FROM steps WHERE idx >= ?1 ORDER BY idx",
        )
        .map_err(query_error)?;
    let mut metadata_values = step_values(&conn, "metadata");
    let mut error_values = step_values(&conn, "error_details");
    let mut payload_values = step_values(&conn, "step_payload");
    let from = i64::try_from(from_index).unwrap_or(i64::MAX);
    let mut rows = stmt.query([from]).map_err(query_error)?;
    let mut read = AgyStoreRead::default();
    let mut spent = 0_u64;
    while let Some(row) = rows.next().map_err(query_error)? {
        let idx: i64 = row.get(0).map_err(query_error)?;
        let step_type: Option<i64> = row.get(1).map_err(query_error)?;
        let status: Option<i64> = row.get(2).map_err(query_error)?;
        let rowid: i64 = row.get(3).map_err(query_error)?;
        let Ok(step_index) = u64::try_from(idx) else {
            continue;
        };
        let mut fetch = |values: &mut CappedValueReader<'_>, column: usize| {
            let value_type: String = row.get(column)?;
            let value = values.read(rowid, &value_type)?;
            if let StoreValue::Bytes(bytes) = &value {
                spent = spent.saturating_add(bytes.len() as u64);
            }
            Ok::<_, rusqlite::Error>(value)
        };
        let metadata = fetch(&mut metadata_values, 4).map_err(query_error)?;
        let error = fetch(&mut error_values, 5).map_err(query_error)?;
        let payload = fetch(&mut payload_values, 6).map_err(query_error)?;
        let decoded = match &payload {
            StoreValue::Bytes(bytes) => Step::decode(bytes.as_slice()).ok(),
            StoreValue::Missing | StoreValue::OverCap(_) => None,
        };
        let step = match decoded {
            Some(step) => step,
            // A row without a payload, or one that does not decode or is
            // longer than a record: render what the plain columns say, so
            // the step is still accounted for.
            None => Step {
                step_type: step_type.and_then(|v| i32::try_from(v).ok()).unwrap_or_default(),
                status: status.and_then(|v| i32::try_from(v).ok()).unwrap_or_default(),
                metadata: value_bytes(&metadata).and_then(|bytes| StepMetadata::decode(bytes).ok()),
                error: value_bytes(&error).and_then(|bytes| ErrorDetails::decode(bytes).ok()),
                ..Step::default()
            }
            .with_undecodable_payload(!matches!(payload, StoreValue::Missing)),
        };
        read.records.push(AgyStoreRecord {
            step_index,
            json: render_step(step_index, &step, AgyStoreKind::Database).to_string(),
        });
        if spent >= budget {
            break;
        }
    }
    Ok(read)
}

/// A reader of the `steps` column `column`, capped at a record's length.
fn step_values<'conn>(
    conn: &'conn rusqlite::Connection,
    column: &'static str,
) -> CappedValueReader<'conn> {
    CappedValueReader::new(conn, "steps", column, MAX_RECORD_VALUE_BYTES)
}

/// The bytes of a value read within its cap.
fn value_bytes(value: &StoreValue) -> Option<&[u8]> {
    match value {
        StoreValue::Bytes(bytes) => Some(bytes),
        StoreValue::Missing | StoreValue::OverCap(_) => None,
    }
}

/// Read and decrypt the IDE trajectory at `path`.
pub fn read_protobuf(path: &Path) -> Result<AgyStoreRead, AgyStoreError> {
    // At most a record's length, opened without following a symlink or
    // blocking on a FIFO (SEC-681): a longer one is not read.
    let io_error = |source| AgyStoreError::Io {
        path: path.to_path_buf(),
        source,
    };
    let sealed = read_bounded_blocking(path, MAX_RECORD_VALUE_BYTES)
        .map_err(io_error)?
        .ok_or_else(|| {
            io_error(std::io::Error::new(
                std::io::ErrorKind::FileTooLarge,
                format!("longer than the {MAX_RECORD_VALUE_BYTES} bytes a trajectory may be"),
            ))
        })?;
    let plain =
        decrypt_protobuf(&sealed).ok_or_else(|| AgyStoreError::Decrypt(path.to_path_buf()))?;
    let trajectory =
        Trajectory::decode(plain.as_slice()).map_err(|source| AgyStoreError::Decode {
            path: path.to_path_buf(),
            source,
        })?;
    let conversation_id = [&trajectory.cascade_id, &trajectory.trajectory_id]
        .into_iter()
        .map(|id| id.trim())
        .find(|id| !id.is_empty())
        .map(str::to_string);
    let records = trajectory
        .steps
        .iter()
        .enumerate()
        .map(|(index, step)| {
            let step_index = index as u64;
            AgyStoreRecord {
                step_index,
                json: render_step(step_index, step, AgyStoreKind::Protobuf).to_string(),
            }
        })
        .collect();
    Ok(AgyStoreRead {
        records,
        conversation_id,
        trajectory_metadata: trajectory.metadata,
    })
}

/// Decrypt a sealed `.pb` file (nonce, then ciphertext and tag); `None`
/// when it is too short or does not authenticate under the key.
pub fn decrypt_protobuf(sealed: &[u8]) -> Option<Vec<u8>> {
    if sealed.len() < PB_NONCE_LEN + PB_TAG_LEN {
        return None;
    }
    let cipher = Aes256Gcm::new_from_slice(PB_ENCRYPTION_KEY).ok()?;
    let (nonce, ciphertext) = sealed.split_at(PB_NONCE_LEN);
    cipher.decrypt(Nonce::from_slice(nonce), ciphertext).ok()
}

/// Seal `plain` as the language server does, with `nonce`. For tests that
/// build synthetic `.pb` fixtures; the reader never writes.
pub fn seal_protobuf_for_test(plain: &[u8], nonce: [u8; PB_NONCE_LEN]) -> Vec<u8> {
    let cipher = Aes256Gcm::new_from_slice(PB_ENCRYPTION_KEY).expect("32-byte key");
    let mut sealed = nonce.to_vec();
    sealed.extend(cipher.encrypt(Nonce::from_slice(&nonce), plain).expect("encrypt"));
    sealed
}

/// The call that the step at `step_index` of `database` answers
/// (`CortexStepMetadata.tool_call`), as `{"id","name","args"}` in the
/// transcript's argument encoding, or `None` when the step records none.
///
/// A transcript mirror drops the call of a planner step whose content was
/// cleared, which orphans the tool step that answered it; the store still
/// names the call on that tool step (FSA2m class M9).
pub fn recorded_tool_call(
    conn: &rusqlite::Connection,
    step_index: u64,
) -> Result<Option<Value>, rusqlite::Error> {
    let Ok(idx) = i64::try_from(step_index) else {
        return Ok(None);
    };
    // The step's `rowid` and its blobs' types; the blobs are fetched through
    // capped readers, never selected (SEC-681).
    let row: Option<(i64, String, String)> = conn
        .query_row(
            "SELECT rowid, typeof(step_payload), typeof(metadata) FROM steps WHERE idx = ?1",
            [idx],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .map(Some)
        .or_else(|error| match error {
            rusqlite::Error::QueryReturnedNoRows => Ok(None),
            other => Err(other),
        })?;
    let Some((rowid, payload_type, metadata_type)) = row else {
        return Ok(None);
    };
    let fetch = |column: &'static str, value_type: &str| {
        step_values(conn, column).read(rowid, value_type).map(|value| match value {
            StoreValue::Bytes(bytes) => Some(bytes),
            StoreValue::Missing | StoreValue::OverCap(_) => None,
        })
    };
    let payload = fetch("step_payload", &payload_type)?;
    let metadata = fetch("metadata", &metadata_type)?;
    let metadata = payload
        .as_deref()
        .and_then(|bytes| Step::decode(bytes).ok())
        .and_then(|step| step.metadata)
        .or_else(|| metadata.as_deref().and_then(|bytes| StepMetadata::decode(bytes).ok()));
    Ok(metadata
        .and_then(|metadata| metadata.tool_call)
        .filter(|call| !call.name.trim().is_empty())
        .map(|call| tool_call_record(&call)))
}

/// Open `database` read-only with the untrusted-database hardening, creating
/// and writing no file beside it, as [`super::metadata`] does: the WAL is
/// honoured through an existing `-shm`, and a store without a usable one is
/// read as an immutable snapshot
/// (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`).
pub fn open_database(database: &Path) -> Result<rusqlite::Connection, AgyStoreError> {
    use ah_foreign_sqlite::{ForeignOpenOptions, open_foreign_sqlite};
    let conn = open_foreign_sqlite(database, ForeignOpenOptions::new().without_side_files())
        .map_err(|source| AgyStoreError::Open {
            path: database.to_path_buf(),
            source: Box::new(source),
        })?;
    // No value longer than a record is loaded: the step blobs are fetched
    // through capped readers, and any other value that long fails the query
    // (SEC-681).
    limit_value_length(&conn);
    Ok(conn)
}

// ---------------------------------------------------------------------------
// Rendering a step
// ---------------------------------------------------------------------------

impl Step {
    /// Mark a step rendered from its columns because its payload did not
    /// decode, so the rendering says so instead of passing for an empty step.
    fn with_undecodable_payload(self, undecodable: bool) -> Self {
        if undecodable {
            Self {
                error: Some(ErrorDetails {
                    short_error: "step_payload does not decode as gemini_coder.Step".into(),
                    ..ErrorDetails::default()
                }),
                ..self
            }
        } else {
            self
        }
    }
}

/// A call as the transcript writes it: `args` maps each argument to its
/// JSON encoding (the mirror double-encodes argument values), plus the
/// call's `id`.
fn tool_call_record(call: &ChatToolCall) -> Value {
    let args = match crate::session_watchers::parse_embedded_json::<Value>(&call.arguments_json) {
        Some(Value::Object(map)) => Value::Object(
            map.into_iter()
                .map(|(key, value)| (key, Value::String(value.to_string())))
                .collect(),
        ),
        // Not an object: keep the text, decoded by nobody.
        _ if call.arguments_json.trim().is_empty() => Value::Object(Map::new()),
        _ => json!({ "arguments_json": Value::String(call.arguments_json.clone()) }),
    };
    json!({ "id": call.id, "name": call.name, "args": args })
}

/// Lines joined with `\n`, skipping empty ones.
fn join_lines<'a>(lines: impl IntoIterator<Item = &'a str>) -> String {
    lines
        .into_iter()
        .filter(|line| !line.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// `text` when non-empty, else `fallback`.
fn non_empty<'a>(text: &'a str, fallback: &'a str) -> &'a str {
    if text.trim().is_empty() {
        fallback
    } else {
        text
    }
}

/// A command's text output followed by its exit code, the way the mirror's
/// `RUN_COMMAND` content ends.
fn command_output(output: &str, exit_code: Option<i32>) -> String {
    match exit_code {
        Some(code) => join_lines([output, &format!("Exit code: {code}")]),
        None => output.to_string(),
    }
}

/// The text a step carries, for its `content`: what the transcript mirror
/// shows for the step (the prompt, the response, a tool's output), or
/// `None` for a step whose payload this module does not declare.
fn step_content(step: &Step) -> Option<String> {
    if let Some(input) = &step.user_input {
        let items = join_lines(input.items.iter().filter_map(|item| item.text.as_deref()));
        let query = non_empty(&input.query, &items);
        return Some(non_empty(query, &input.user_response).to_string());
    }
    if let Some(planner) = &step.planner_response {
        return Some(non_empty(&planner.modified_response, &planner.response).to_string());
    }
    if let Some(view) = &step.view_file {
        let body = non_empty(&view.content, &view.raw_content);
        return Some(join_lines([view.absolute_path_uri.as_str(), body]));
    }
    if let Some(list) = &step.list_directory {
        let names: Vec<String> = if list.results.is_empty() {
            list.children.clone()
        } else {
            list.results
                .iter()
                .map(|entry| {
                    if entry.is_dir {
                        format!("{}/", entry.name)
                    } else {
                        entry.name.clone()
                    }
                })
                .collect()
        };
        let mut lines = vec![list.directory_path_uri.as_str()];
        lines.extend(names.iter().map(String::as_str));
        return Some(join_lines(lines));
    }
    if let Some(action) = &step.code_action {
        return Some(non_empty(&action.description, &action.code_instruction).to_string());
    }
    if let Some(grep) = &step.grep_search {
        let results = grep
            .results
            .iter()
            .map(|hit| format!("{}:{}: {}", hit.relative_path, hit.line_number, hit.content))
            .collect::<Vec<_>>()
            .join("\n");
        let output = non_empty(&grep.raw_output, &results);
        return Some(join_lines([output, grep.grep_error.as_str()]));
    }
    if let Some(find) = &step.find {
        let output = non_empty(&find.raw_output, &find.truncated_output);
        return Some(join_lines([output, find.find_error.as_str()]));
    }
    if let Some(run) = &step.run_command {
        let combined = run.combined_output.as_ref().map(RunCommandOutput::text).unwrap_or_default();
        let output = non_empty(combined, "");
        let output = if output.is_empty() {
            join_lines([run.stdout.as_str(), run.stderr.as_str()])
        } else {
            output.to_string()
        };
        let command = non_empty(&run.command_line, &run.command);
        return Some(join_lines([
            command,
            &command_output(&output, run.exit_code),
        ]));
    }
    if let Some(status) = &step.command_status {
        let output = if status.combined.trim().is_empty() {
            join_lines([status.stdout.as_str(), status.stderr.as_str()])
        } else {
            status.combined.clone()
        };
        return Some(command_output(&output, status.exit_code));
    }
    if let Some(send) = &step.send_command_input {
        let output = send.output.as_ref().map(RunCommandOutput::text).unwrap_or_default();
        return Some(join_lines([send.input.as_str(), output]));
    }
    if let Some(read) = &step.read_url_content {
        let text = read.web_document.as_ref().map(|doc| doc.text.as_str()).unwrap_or_default();
        return Some(join_lines([read.url.as_str(), text]));
    }
    if let Some(search) = &step.search_web {
        let mut lines = vec![search.query.as_str(), search.summary.as_str()];
        for doc in &search.web_documents {
            lines.extend([doc.title.as_str(), doc.url.as_str(), doc.summary.as_str()]);
        }
        return Some(join_lines(lines));
    }
    if let Some(mcp) = &step.mcp_tool {
        return Some(mcp.result_string.clone().unwrap_or_default());
    }
    if let Some(message) = &step.system_message {
        return Some(message.message.clone());
    }
    if let Some(error) = &step.error_message {
        return Some(
            error
                .error
                .as_ref()
                .and_then(ErrorDetails::message)
                .unwrap_or_default()
                .to_string(),
        );
    }
    if let Some(checkpoint) = &step.checkpoint {
        return Some(join_lines([
            checkpoint.user_intent.as_str(),
            checkpoint.session_summary.as_str(),
            checkpoint.code_change_summary.as_str(),
        ]));
    }
    if let Some(invoke) = &step.invoke_subagent {
        let mut lines = vec![invoke.subagent_name.as_str(), invoke.prompt.as_str()];
        for spec in &invoke.subagents {
            lines.extend([
                spec.type_name.as_str(),
                spec.role.as_str(),
                spec.initial_prompt.as_str(),
            ]);
        }
        let linked = subagent_conversations(invoke);
        let linked_lines: Vec<String> =
            linked.iter().map(|id| format!("Sub-agent conversation: {id}")).collect();
        lines.extend(linked_lines.iter().map(String::as_str));
        return Some(join_lines(lines));
    }
    if let Some(generic) = &step.generic {
        return Some(
            generic.result.as_ref().map(|result| result.result.clone()).unwrap_or_default(),
        );
    }
    if let Some(ask) = &step.ask_question {
        return Some(join_lines(ask.questions.iter().flat_map(|question| {
            [
                question.question.as_str(),
                question.write_in_response.as_str(),
            ]
        })));
    }
    if let Some(ack) = &step.code_acknowledgement {
        return Some(ack.written_feedback.clone());
    }
    if let Some(write) = &step.write_to_file {
        let mut lines = vec![write.target_file_uri.as_str()];
        lines.extend(write.code_content.iter().map(String::as_str));
        return Some(join_lines(lines));
    }
    if let Some(notify) = &step.notify_user {
        return Some(notify.notification_content.clone());
    }
    if let Some(task) = &step.task_boundary {
        return Some(join_lines([
            task.task_name.as_str(),
            task.task_summary.as_str(),
        ]));
    }
    if let Some(finish) = &step.finish {
        return Some(finish.output_string.clone());
    }
    [
        &step.ephemeral_message,
        &step.conversation_history,
        &step.knowledge_artifacts,
        &step.directory_rules,
    ]
    .into_iter()
    .flatten()
    .next()
    .map(|content| content.content.clone())
}

/// The conversations an `INVOKE_SUBAGENT` step started (`results[]`, then
/// the single `conversation_id`), de-duplicated.
fn subagent_conversations(invoke: &InvokeSubagent) -> Vec<String> {
    let mut ids: Vec<String> = Vec::new();
    for id in invoke
        .results
        .iter()
        .map(|result| result.conversation_id.as_str())
        .chain([invoke.conversation_id.as_str()])
    {
        let id = id.trim();
        if !id.is_empty() && !ids.iter().any(|seen| seen == id) {
            ids.push(id.to_string());
        }
    }
    ids
}

/// Render one step as the record the transcript mirror writes for it, plus
/// the store-only facts the converter uses (see the module docs):
///
/// - `step_index`, `source`, `type`, `status`, `created_at` (RFC 3339,
///   UTC), as in the mirror;
/// - `content` (the step's text, see [`step_content`]); `thinking` and
///   `tool_calls` (with `id`) on a planner step;
/// - `tool_call` on a step that answers a call, `error` when the step
///   failed, `subagent_conversations` on an `INVOKE_SUBAGENT` step;
/// - `record_origin`: which store the record was read from.
///
/// A step type this module has no payload struct for keeps its `type` name
/// and gets no `content`; the converter carries such a step raw unless it
/// answers a call.
fn render_step(step_index: u64, step: &Step, kind: AgyStoreKind) -> Value {
    let mut record = Map::new();
    record.insert("step_index".into(), json!(step_index));
    let metadata = step.metadata.clone().unwrap_or_default();
    record.insert("source".into(), json!(step_source_name(metadata.source)));
    let type_name = step_type_name(step.step_type)
        .map(str::to_string)
        .unwrap_or_else(|| format!("STEP_TYPE_{}", step.step_type));
    record.insert("type".into(), json!(type_name));
    record.insert("status".into(), json!(step_status_name(step.status)));
    if let Some(created_at) = metadata.created_at.as_ref().and_then(rfc3339) {
        record.insert("created_at".into(), json!(created_at));
    }
    if let Some(content) = step_content(step).filter(|content| !content.is_empty()) {
        record.insert("content".into(), json!(content));
    }
    if let Some(planner) = &step.planner_response {
        if !planner.thinking.trim().is_empty() {
            record.insert("thinking".into(), json!(planner.thinking));
        }
        if !planner.tool_calls.is_empty() {
            record.insert(
                "tool_calls".into(),
                Value::Array(planner.tool_calls.iter().map(tool_call_record).collect()),
            );
        }
    }
    if let Some(call) = metadata.tool_call.as_ref().filter(|call| !call.name.trim().is_empty()) {
        record.insert("tool_call".into(), tool_call_record(call));
    }
    let error = step.error.as_ref().and_then(ErrorDetails::message).or_else(|| {
        step.error_message
            .as_ref()
            .and_then(|e| e.error.as_ref())
            .and_then(ErrorDetails::message)
    });
    if let Some(error) = error {
        record.insert("error".into(), json!(error));
    }
    if let Some(invoke) = &step.invoke_subagent {
        let linked = subagent_conversations(invoke);
        if !linked.is_empty() {
            record.insert("subagent_conversations".into(), json!(linked));
        }
    }
    if let Some(ack) = &step.code_acknowledgement {
        record.insert("accepted".into(), json!(ack.is_accept));
    }
    record.insert("record_origin".into(), json!(kind.record_origin()));
    Value::Object(record)
}

/// A protobuf timestamp as RFC 3339 in UTC, or `None` when unset or out of
/// range.
fn rfc3339(timestamp: &Timestamp) -> Option<String> {
    if timestamp.seconds == 0 && timestamp.nanos == 0 {
        return None;
    }
    let nanos = u32::try_from(timestamp.nanos).ok()?;
    chrono::DateTime::from_timestamp(timestamp.seconds, nanos)
        .map(|time| time.to_rfc3339_opts(chrono::SecondsFormat::AutoSi, true))
}

// ---------------------------------------------------------------------------
// Synthetic stores, for tests across the workspace
// ---------------------------------------------------------------------------

/// Builders of synthetic trajectory stores. Every value is invented; the
/// shapes are those the module docs describe.
pub mod fixture {
    use super::*;

    /// A synthetic call: `(id, name, arguments_json)`.
    pub type FixtureCall = (String, String, String);

    /// A synthetic step: its type, status, source, creation time (seconds),
    /// and the parts the renderer reads.
    #[derive(Debug, Clone, Default)]
    pub struct FixtureStep {
        pub step_type: i32,
        pub status: i32,
        pub source: i32,
        pub created_at: i64,
        /// `(id, name, arguments_json)` of the call this step answers.
        pub answers: Option<FixtureCall>,
        /// The planner's `(response, thinking, calls)`.
        pub planner: Option<(String, String, Vec<FixtureCall>)>,
        pub user_query: Option<String>,
        /// A `VIEW_FILE` step's `(uri, content)`.
        pub view_file: Option<(String, String)>,
        /// A `RUN_COMMAND` step's `(command_line, output, exit_code)`.
        pub run_command: Option<(String, String, i32)>,
        pub conversation_history: Option<String>,
        pub ephemeral: Option<String>,
        pub system_message: Option<String>,
        /// An `INVOKE_SUBAGENT` step's `(name, prompt, conversation ids)`.
        pub invoke_subagent: Option<(String, String, Vec<String>)>,
        /// A `GENERIC` step's result text.
        pub generic: Option<String>,
    }

    fn call((id, name, arguments_json): &FixtureCall) -> ChatToolCall {
        ChatToolCall {
            id: id.clone(),
            name: name.clone(),
            arguments_json: arguments_json.clone(),
        }
    }

    impl FixtureStep {
        /// The `gemini_coder.Step` wire encoding.
        pub fn encode(&self) -> Vec<u8> {
            let step = Step {
                step_type: self.step_type,
                status: self.status,
                metadata: Some(StepMetadata {
                    created_at: Some(Timestamp {
                        seconds: self.created_at,
                        nanos: 0,
                    }),
                    source: self.source,
                    tool_call: self.answers.as_ref().map(call),
                }),
                planner_response: self.planner.as_ref().map(|(response, thinking, calls)| {
                    PlannerResponse {
                        response: response.clone(),
                        thinking: thinking.clone(),
                        tool_calls: calls.iter().map(call).collect(),
                        ..PlannerResponse::default()
                    }
                }),
                user_input: self.user_query.as_ref().map(|query| UserInput {
                    query: query.clone(),
                    ..UserInput::default()
                }),
                view_file: self.view_file.as_ref().map(|(uri, content)| ViewFile {
                    absolute_path_uri: uri.clone(),
                    content: content.clone(),
                    ..ViewFile::default()
                }),
                run_command: self.run_command.as_ref().map(|(line, output, code)| RunCommand {
                    command_line: line.clone(),
                    combined_output: Some(RunCommandOutput {
                        full: output.clone(),
                        ..RunCommandOutput::default()
                    }),
                    exit_code: Some(*code),
                    ..RunCommand::default()
                }),
                conversation_history: self.conversation_history.as_ref().map(|content| {
                    ContentOnly {
                        content: content.clone(),
                    }
                }),
                ephemeral_message: self.ephemeral.as_ref().map(|content| ContentOnly {
                    content: content.clone(),
                }),
                system_message: self.system_message.as_ref().map(|message| SystemMessage {
                    message: message.clone(),
                }),
                invoke_subagent: self.invoke_subagent.as_ref().map(|(name, prompt, ids)| {
                    InvokeSubagent {
                        subagent_name: name.clone(),
                        prompt: prompt.clone(),
                        results: ids
                            .iter()
                            .map(|id| SubagentResult {
                                conversation_id: id.clone(),
                            })
                            .collect(),
                        ..InvokeSubagent::default()
                    }
                }),
                generic: self.generic.as_ref().map(|result| Generic {
                    result: Some(GenericStepResult {
                        result: result.clone(),
                    }),
                }),
                ..Step::default()
            };
            step.encode_to_vec()
        }

        /// The `metadata` column value (`CortexStepMetadata`).
        pub fn encode_metadata(&self) -> Vec<u8> {
            StepMetadata {
                created_at: Some(Timestamp {
                    seconds: self.created_at,
                    nanos: 0,
                }),
                source: self.source,
                tool_call: self.answers.as_ref().map(call),
            }
            .encode_to_vec()
        }
    }

    /// The `steps` table schema `agy` 1.3.6 creates, plus `trajectory_meta`.
    pub const DATABASE_SCHEMA: &str = "\
        CREATE TABLE trajectory_meta (trajectory_id text, cascade_id text, \
            trajectory_type integer, source integer, PRIMARY KEY (trajectory_id));\
        CREATE TABLE steps (idx integer, step_type integer NOT NULL DEFAULT 0, \
            status integer NOT NULL DEFAULT 0, has_subtrajectory numeric NOT NULL DEFAULT false, \
            metadata blob, error_details blob, permissions blob, task_details blob, \
            render_info blob, step_payload blob, step_format integer NOT NULL DEFAULT 0, \
            PRIMARY KEY (idx));\
        CREATE TABLE trajectory_metadata_blob (id text DEFAULT \"main\", data blob, PRIMARY KEY (id));";

    /// Write a conversation database with `steps` at `path`.
    pub fn write_database(path: &Path, conversation_id: &str, steps: &[FixtureStep]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create conversations dir");
        }
        let conn = rusqlite::Connection::open(path).expect("create fixture database");
        conn.execute_batch(DATABASE_SCHEMA).expect("create fixture schema");
        conn.execute(
            "INSERT INTO trajectory_meta (trajectory_id, cascade_id, trajectory_type, source) \
             VALUES (?1, ?1, 0, 0)",
            [conversation_id],
        )
        .expect("insert trajectory_meta");
        for (idx, step) in steps.iter().enumerate() {
            conn.execute(
                "INSERT INTO steps (idx, step_type, status, metadata, step_payload) \
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                rusqlite::params![
                    idx as i64,
                    step.step_type,
                    step.status,
                    step.encode_metadata(),
                    step.encode()
                ],
            )
            .expect("insert step");
        }
    }

    /// Write an IDE trajectory (`.pb`) with `steps` and one workspace URI,
    /// sealed as the language server seals it.
    pub fn write_protobuf(
        path: &Path,
        conversation_id: &str,
        workspace_uri: Option<&str>,
        steps: &[FixtureStep],
    ) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create conversations dir");
        }
        let steps = steps
            .iter()
            .map(|step| Step::decode(step.encode().as_slice()).expect("re-decode fixture step"))
            .collect();
        // `CortexTrajectoryMetadata.workspace_uris` is field 7 (repeated
        // string): tag 7, wire type 2.
        let metadata = workspace_uri.map(|uri| {
            let mut bytes = vec![(7 << 3) | 2];
            prost::encoding::encode_varint(uri.len() as u64, &mut bytes);
            bytes.extend_from_slice(uri.as_bytes());
            bytes
        });
        let trajectory = Trajectory {
            trajectory_id: conversation_id.to_string(),
            steps,
            cascade_id: conversation_id.to_string(),
            metadata,
        };
        let sealed = seal_protobuf_for_test(&trajectory.encode_to_vec(), [7; PB_NONCE_LEN]);
        std::fs::write(path, sealed).expect("write fixture trajectory");
    }

    /// `CortexStepType` values used by fixtures.
    pub mod step_type {
        pub const CODE_ACTION: i32 = 5;
        pub const GREP_SEARCH: i32 = 7;
        pub const VIEW_FILE: i32 = 8;
        pub const USER_INPUT: i32 = 14;
        pub const PLANNER_RESPONSE: i32 = 15;
        pub const RUN_COMMAND: i32 = 21;
        pub const EPHEMERAL_MESSAGE: i32 = 90;
        pub const CONVERSATION_HISTORY: i32 = 98;
        pub const SYSTEM_MESSAGE: i32 = 101;
        pub const INVOKE_SUBAGENT: i32 = 127;
        pub const GENERIC: i32 = 132;
    }

    /// `CortexStepSource` values.
    pub mod source {
        pub const MODEL: i32 = 2;
        pub const USER_EXPLICIT: i32 = 4;
        pub const SYSTEM: i32 = 5;
    }

    /// `CortexStepStatus` values.
    pub mod status {
        pub const DONE: i32 = 3;
        pub const CLEARED: i32 = 5;
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{FixtureStep, source, status, step_type};
    use super::*;

    fn s(text: &str) -> String {
        text.to_string()
    }

    fn records(read: &AgyStoreRead) -> Vec<Value> {
        read.records
            .iter()
            .map(|record| serde_json::from_str(&record.json).expect("rendered JSON"))
            .collect()
    }

    /// A conversation: a prompt, a planner step with one call, the tool
    /// step answering it (which names the call), a cleared planner step
    /// whose call only its answering step records, and that step.
    fn conversation() -> Vec<FixtureStep> {
        vec![
            FixtureStep {
                step_type: step_type::USER_INPUT,
                status: status::DONE,
                source: source::USER_EXPLICIT,
                created_at: 1_700_000_000,
                user_query: Some(s("Find the widget")),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_001,
                planner: Some((
                    s("Looking."),
                    s("Where?"),
                    vec![(
                        s("call-1"),
                        s("view_file"),
                        s(r#"{"AbsolutePath":"/w/a.txt"}"#),
                    )],
                )),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::VIEW_FILE,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_002,
                answers: Some((
                    s("call-1"),
                    s("view_file"),
                    s(r#"{"AbsolutePath":"/w/a.txt"}"#),
                )),
                view_file: Some((s("file:///w/a.txt"), s("widget = 1"))),
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::PLANNER_RESPONSE,
                status: status::CLEARED,
                source: source::MODEL,
                created_at: 1_700_000_003,
                ..FixtureStep::default()
            },
            FixtureStep {
                step_type: step_type::RUN_COMMAND,
                status: status::DONE,
                source: source::MODEL,
                created_at: 1_700_000_004,
                answers: Some((s("call-2"), s("run_command"), s(r#"{"CommandLine":"ls"}"#))),
                run_command: Some((s("ls"), s("a.txt"), 0)),
                ..FixtureStep::default()
            },
        ]
    }

    /// M5: a `.db` conversation renders every step as a transcript record,
    /// with the call IDs the store keeps.
    #[test]
    #[serial_test::parallel(env)]
    fn a_database_renders_every_step_as_a_transcript_record() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "11111111-2222-4333-8444-555555555555";
        let db = dir.path().join("conversations").join(format!("{id}.db"));
        fixture::write_database(&db, id, &conversation());

        let read = read_store(&db).expect("read store");
        let records = records(&read);
        assert_eq!(records.len(), 5);
        assert_eq!(records[0]["type"], "USER_INPUT");
        assert_eq!(records[0]["source"], "USER_EXPLICIT");
        assert_eq!(records[0]["content"], "Find the widget");
        assert_eq!(records[0]["created_at"], "2023-11-14T22:13:20Z");
        assert_eq!(records[1]["type"], "PLANNER_RESPONSE");
        assert_eq!(records[1]["thinking"], "Where?");
        assert_eq!(records[1]["tool_calls"][0]["id"], "call-1");
        // Argument values are encoded the way the mirror encodes them.
        assert_eq!(
            records[1]["tool_calls"][0]["args"]["AbsolutePath"],
            "\"/w/a.txt\""
        );
        assert_eq!(records[2]["tool_call"]["id"], "call-1");
        assert_eq!(records[2]["content"], "file:///w/a.txt\nwidget = 1");
        assert_eq!(records[3]["status"], "CLEARED");
        assert!(records[3].get("content").is_none());
        assert_eq!(records[4]["tool_call"]["name"], "run_command");
        assert_eq!(records[4]["content"], "ls\na.txt\nExit code: 0");
        assert!(records.iter().all(|r| r["record_origin"] == "conversation-database"));
    }

    /// agy's conversation database belongs to agy: reading its steps and its
    /// metadata leaves its directory as it was, creating no `-wal` or `-shm`
    /// and writing none (`ah_foreign_sqlite::ForeignOpenMode::NoSideFiles`,
    /// FSA2m class M6).
    #[test]
    #[serial_test::parallel(env)]
    fn reading_a_database_creates_and_writes_no_file_beside_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "11111111-2222-4333-8444-555555555555";
        let db = dir.path().join("conversations").join(format!("{id}.db"));
        fixture::write_database(&db, id, &conversation());
        crate::test_support::assert_reads_leave_store_untouched("agy_conversation_db", &db, |db| {
            assert_eq!(records(&read_store(db).expect("read store")).len(), 5);
            let metadata = crate::agy_session::metadata::read_conversation_metadata(db)
                .expect("read the metadata");
            assert_eq!(metadata.conversation_id.as_deref(), Some(id));
        });
    }

    /// M4: an IDE `.pb` trajectory decrypts with the language server's key
    /// and renders like a database, naming its conversation.
    #[test]
    #[serial_test::parallel(env)]
    fn a_sealed_protobuf_trajectory_decrypts_and_renders() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "21111111-2222-4333-8444-555555555555";
        let pb = dir.path().join("conversations").join(format!("{id}.pb"));
        fixture::write_protobuf(&pb, id, Some("file:///w"), &conversation());

        let read = read_store(&pb).expect("read store");
        assert_eq!(read.conversation_id.as_deref(), Some(id));
        let uris = super::super::metadata::decode_workspace_uris(
            read.trajectory_metadata.as_deref().expect("metadata"),
        )
        .expect("decode metadata");
        assert_eq!(uris, vec!["file:///w".to_string()]);
        let records = records(&read);
        assert_eq!(records.len(), 5);
        assert_eq!(records[2]["tool_call"]["id"], "call-1");
        assert!(records.iter().all(|r| r["record_origin"] == "conversation-protobuf"));
    }

    /// A `.pb` that is not sealed with the key is reported, not guessed at.
    #[test]
    #[serial_test::parallel(env)]
    fn a_protobuf_sealed_otherwise_is_a_decrypt_error() {
        let dir = tempfile::tempdir().expect("tempdir");
        let pb = dir.path().join("31111111-2222-4333-8444-555555555555.pb");
        std::fs::write(&pb, [0x5a_u8; 64]).expect("write");
        assert!(matches!(read_store(&pb), Err(AgyStoreError::Decrypt(_))));
    }

    /// M9: the store names the call a cleared planner step made on the tool
    /// step that answers it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_call_a_tool_step_answers_is_read_from_the_database() {
        let dir = tempfile::tempdir().expect("tempdir");
        let id = "41111111-2222-4333-8444-555555555555";
        let db = dir.path().join("conversations").join(format!("{id}.db"));
        fixture::write_database(&db, id, &conversation());
        let conn = open_database(&db).expect("open");

        let call = recorded_tool_call(&conn, 4).expect("query").expect("a call");
        assert_eq!(call["id"], "call-2");
        assert_eq!(call["name"], "run_command");
        assert_eq!(call["args"]["CommandLine"], "\"ls\"");
        assert_eq!(recorded_tool_call(&conn, 3).expect("query"), None);
        assert_eq!(recorded_tool_call(&conn, 99).expect("query"), None);
    }

    /// An `INVOKE_SUBAGENT` step links the conversations it started.
    #[test]
    #[serial_test::parallel(env)]
    fn an_invoke_subagent_step_links_its_conversations() {
        let step = FixtureStep {
            step_type: step_type::INVOKE_SUBAGENT,
            status: status::DONE,
            source: source::MODEL,
            created_at: 1_700_000_000,
            answers: Some((s("call-9"), s("invoke_subagent"), s("{}"))),
            invoke_subagent: Some((
                s("researcher"),
                s("Look it up"),
                vec![s("51111111-2222-4333-8444-555555555555")],
            )),
            ..FixtureStep::default()
        };
        let decoded = Step::decode(step.encode().as_slice()).expect("decode");
        let record = render_step(7, &decoded, AgyStoreKind::Database);
        assert_eq!(record["type"], "INVOKE_SUBAGENT");
        assert_eq!(
            record["subagent_conversations"],
            json!(["51111111-2222-4333-8444-555555555555"])
        );
        assert!(
            record["content"]
                .as_str()
                .is_some_and(|c| c.contains("Sub-agent conversation: 51111111"))
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn store_kind_is_structural() {
        let id = "61111111-2222-4333-8444-555555555555";
        assert_eq!(
            AgyStoreKind::of_path(Path::new(&format!("/r/conversations/{id}.db"))),
            Some(AgyStoreKind::Database)
        );
        assert_eq!(
            AgyStoreKind::of_path(Path::new(&format!("/r/conversations/{id}.pb"))),
            Some(AgyStoreKind::Protobuf)
        );
        assert_eq!(
            AgyStoreKind::of_path(Path::new("/r/conversation_summaries.db")),
            None
        );
        assert_eq!(
            AgyStoreKind::of_path(Path::new(&format!("/r/{id}.{id}.tmp"))),
            None
        );
    }
}
