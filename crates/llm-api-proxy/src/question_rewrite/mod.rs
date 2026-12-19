// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Asynchronous question rewrite (`specs/Active-Proxy.md` § "Asynchronous
//! question rewrite", AP-AREQ1).
//!
//! When the operator enables `active-proxy.rewrite-sync-questions`, a blocking
//! question tool call the model emits (`AskUserQuestion`, `ask_question`,
//! `request_user_input`, …) is rewritten, in flight, into a call of the
//! session's shell tool that runs one of
//!
//! ```text
//! <target-cmd> [<'extra-arg'> …] --tool <name> --payload-file /tmp/ah-syncq-<hex>.json --unlink
//! <target-cmd> [<'extra-arg'> …] --tool <name> <<'AHQ_<hex>'
//! <the raw JSON arguments>
//! AHQ_<hex>
//! ```
//!
//! The agent's harness runs that command on its own host; the command submits
//! the question asynchronously and prints the question id and status pointers,
//! which become the tool result the model reads.
//!
//! **Tokens.** The rewritten call stays in the agent's history and is replayed
//! on every later turn, so its size is paid again and again. A proxy on the
//! agent's host (`payload = "file"`, the `auto` choice there) writes the
//! arguments to a `0600` file and the history holds only its path, about 20
//! tokens. Elsewhere the arguments travel once, as written, in a single-quoted
//! here-document. Base64 would cost about 2.5 times as many tokens.
//!
//! **Shell safety.** A single-quoted here-document delimiter disables every
//! expansion in its body (POSIX Shell Command Language §2.7.4,
//! <https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_07_04>),
//! and the delimiter is chosen so that no line of the body equals it. Every
//! other word of the command is validated configuration
//! ([`ah_config_types::active_proxy::is_plain_word`]), a generated path, or
//! single-quoted.
//!
//! This module owns the decision: the live tool catalog of the request
//! ([`QuestionRewriter::plan`]), the shell-tool arguments built from that
//! tool's declared schema, and the `agent-harbor.question-rewrite.v1` ledger
//! every decision is recorded in before delivery. [`stream`] applies the
//! decision to each provider wire.

pub mod stream;

use std::collections::HashMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use ah_config_types::active_proxy::{PayloadMode, ResolvedQuestionRewrite, is_plain_word};
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use crate::notification_injection::NoteWire;

pub use stream::QuestionRewriteStream;

/// The ledger record schema.
pub const LEDGER_SCHEMA: &str = "agent-harbor.question-rewrite.v1";

/// The ledger's file name inside a capture output directory.
pub const LEDGER_FILE_NAME: &str = "question-rewrite-ledger.jsonl";

/// Shell tools, in selection order, with the argument their command goes in
/// when the catalog carries no schema for them. `shell` (Codex) takes an argv
/// array.
const SHELL_TOOLS: [(&str, &str); 6] = [
    ("Bash", "command"),
    ("exec_command", "cmd"),
    ("shell_command", "command"),
    ("shell", "command"),
    ("run_command", "CommandLine"),
    ("run_shell_command", "command"),
];

/// Argument names a shell tool's command may go in.
const COMMAND_FIELDS: [&str; 3] = ["command", "cmd", "CommandLine"];

/// Declared explanation fields, given [`EXPLANATION`].
const EXPLANATION_FIELDS: [&str; 3] = ["description", "toolSummary", "justification"];

/// The explanation the rewritten shell call carries where its tool has a
/// field for one.
/// Short on purpose: it is replayed with the call on every later turn.
pub const EXPLANATION: &str = "Async question";

/// AntiGravity `run_command`: how long the harness waits before backgrounding
/// the command. The submission returns in well under this.
const WAIT_MS_BEFORE_ASYNC: u64 = 30_000;

/// The session's question rewrite: its validated configuration and ledger.
#[derive(Debug)]
pub struct QuestionRewriter {
    config: ResolvedQuestionRewrite,
    /// `file` or `heredoc` (never `auto`).
    payload: PayloadMode,
    ledger: PathBuf,
    ledger_lock: Mutex<()>,
}

/// A shell tool the agent declared, and its argument schema when declared.
#[derive(Debug, Clone, PartialEq)]
pub struct ShellTool {
    /// The tool's name.
    pub name: String,
    /// Its JSON Schema (`properties`, `required`), when the catalog has one.
    pub schema: Option<Value>,
}

/// One inference request's view of the rewrite: the configuration and the
/// shell tool its catalog declares (`None`: every question passes through).
#[derive(Debug, Clone)]
pub struct RewritePlan {
    rewriter: Arc<QuestionRewriter>,
    wire: NoteWire,
    shell: Option<ShellTool>,
}

/// A complete question tool call, as the provider emitted it.
#[derive(Debug, Clone, Copy)]
pub struct QuestionCall<'a> {
    /// The tool the model called.
    pub tool: &'a str,
    /// Its `tool_use` id / `call_id` / Gemini `functionCall.id`.
    pub call_id: Option<&'a str>,
    /// The raw JSON arguments (empty means `{}`).
    pub raw_args: &'a [u8],
}

/// What becomes of a question call.
#[derive(Debug, Clone, PartialEq)]
pub enum Decision {
    /// Deliver a call of `shell_tool` with `arguments` instead.
    Rewrite {
        /// The shell tool's name.
        shell_tool: String,
        /// Its arguments.
        arguments: Map<String, Value>,
    },
    /// Deliver the provider's call unchanged.
    Passthrough(&'static str),
}

impl QuestionRewriter {
    /// A rewriter that records its decisions in `ledger` (appended to,
    /// JSONL). `agent_host` says the proxy runs on the agent's host, where a
    /// `payload = "auto"` configuration writes payload files.
    pub fn new(
        config: ResolvedQuestionRewrite,
        ledger: impl Into<PathBuf>,
        agent_host: bool,
    ) -> Self {
        let payload = match config.payload {
            PayloadMode::Auto if agent_host => PayloadMode::File,
            PayloadMode::Auto => PayloadMode::Heredoc,
            chosen => chosen,
        };
        Self {
            config,
            payload,
            ledger: ledger.into(),
            ledger_lock: Mutex::new(()),
        }
    }

    /// How payloads travel: [`PayloadMode::File`] or [`PayloadMode::Heredoc`].
    pub fn payload_mode(&self) -> PayloadMode {
        self.payload
    }

    /// The configuration.
    pub fn config(&self) -> &ResolvedQuestionRewrite {
        &self.config
    }

    /// The ledger path.
    pub fn ledger_path(&self) -> &Path {
        &self.ledger
    }

    /// Whether `tool` is a question tool this rewriter rewrites.
    pub fn is_question_tool(&self, tool: &str) -> bool {
        self.config.tools.iter().any(|t| t == tool)
    }

    /// The plan for one inference request on `wire` whose JSON body is
    /// `request`: which shell tool its live catalog declares.
    pub fn plan(self: &Arc<Self>, wire: NoteWire, request: &Value) -> RewritePlan {
        RewritePlan {
            rewriter: Arc::clone(self),
            wire,
            shell: select_shell_tool(&tool_catalog(request)),
        }
    }

    fn record(&self, record: &Value) -> std::io::Result<()> {
        let mut line = serde_json::to_vec(record)?;
        line.push(b'\n');
        let _guard = self.ledger_lock.lock().unwrap_or_else(|poison| poison.into_inner());
        if let Some(parent) = self.ledger.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&self.ledger)?;
        file.write_all(&line)?;
        file.flush()
    }
}

impl RewritePlan {
    /// The wire this plan's response is in.
    pub fn wire(&self) -> NoteWire {
        self.wire
    }

    /// The shell tool the catalog declared, if any.
    pub fn shell(&self) -> Option<&ShellTool> {
        self.shell.as_ref()
    }

    /// Whether `tool` is a question tool to hold and decide.
    pub fn is_question_tool(&self, tool: &str) -> bool {
        self.rewriter.is_question_tool(tool)
    }

    /// Decide a complete question call and record the decision in the ledger
    /// before it is delivered. A decision the ledger cannot record is a
    /// pass-through.
    pub fn decide(&self, call: QuestionCall<'_>, streaming: bool) -> Decision {
        let raw: &[u8] = if call.raw_args.iter().all(u8::is_ascii_whitespace) {
            b"{}"
        } else {
            call.raw_args
        };
        let (decision, payload_file) = self.evaluate(call.tool, raw);
        let (decision_name, reason, delivered) = match &decision {
            Decision::Rewrite { arguments, .. } => (
                "rewritten",
                Value::Null,
                Some(serde_json::to_vec(arguments).unwrap_or_default()),
            ),
            Decision::Passthrough(reason) => ("passthrough", json!(reason), None),
        };
        let record = json!({
            "schema": LEDGER_SCHEMA,
            "recorded_at": chrono::Utc::now().to_rfc3339(),
            "decision": decision_name,
            "reason": reason,
            "wire": self.wire.as_str(),
            "streaming": streaming,
            "tool": call.tool,
            "call_id": call.call_id,
            "shell_tool": self.shell.as_ref().map(|s| s.name.as_str()),
            "target_cmd": self.rewriter.config.target_cmd.join(" "),
            "payload_mode": delivered.as_ref().map(|_| if payload_file.is_some() { "file" } else { "heredoc" }),
            "payload_file": payload_file.as_ref().map(|p| p.display().to_string()),
            "payload_sha256": hex::encode(Sha256::digest(raw)),
            "payload_bytes": raw.len(),
            "delivered_args_sha256": delivered.as_deref().map(|d| hex::encode(Sha256::digest(d))),
        });
        if let Err(error) = self.rewriter.record(&record) {
            tracing::warn!(
                component = "llm-api-proxy",
                operation = "question_rewrite",
                ledger = %self.rewriter.ledger.display(),
                %error,
                "the question-rewrite ledger cannot record the decision; the question passes through"
            );
            if let Some(path) = payload_file {
                let _ = std::fs::remove_file(path);
            }
            return Decision::Passthrough("ledger_unwritable");
        }
        tracing::info!(
            component = "llm-api-proxy",
            operation = "question_rewrite",
            decision = decision_name,
            tool = call.tool,
            call_id = call.call_id.unwrap_or_default(),
            wire = self.wire.as_str(),
            "question tool call decided"
        );
        decision
    }

    /// The decision, and the payload file it wrote (removed again when the
    /// call is not rewritten).
    fn evaluate(&self, tool: &str, raw: &[u8]) -> (Decision, Option<PathBuf>) {
        let Some(shell) = &self.shell else {
            return (Decision::Passthrough("no_shell_tool"), None);
        };
        if !is_plain_word(tool) {
            return (Decision::Passthrough("tool_name_not_plain"), None);
        }
        match serde_json::from_slice::<Value>(raw) {
            Ok(Value::Object(_)) => {}
            _ => return (Decision::Passthrough("arguments_not_object"), None),
        }
        let Ok(text) = std::str::from_utf8(raw) else {
            return (Decision::Passthrough("arguments_not_object"), None);
        };
        let config = &self.rewriter.config;
        let mut payload_file = None;
        if self.rewriter.payload == PayloadMode::File {
            match write_payload_file(Path::new(&config.payload_dir), raw) {
                Ok(path) => payload_file = Some(path),
                Err(error) => tracing::warn!(
                    component = "llm-api-proxy",
                    operation = "question_rewrite",
                    dir = %config.payload_dir,
                    %error,
                    "cannot write the question payload file; sending it as a here-document"
                ),
            }
        }
        let (command, argv) = match &payload_file {
            Some(path) => {
                let argv = file_argv(config, tool, &path.to_string_lossy());
                (join_words(&argv), argv)
            }
            None => {
                let command = heredoc_command(config, tool, text);
                let argv = vec!["sh".to_string(), "-c".to_string(), command.clone()];
                (command, argv)
            }
        };
        match shell_arguments(shell, &command, &argv) {
            Ok(arguments) => (
                Decision::Rewrite {
                    shell_tool: shell.name.clone(),
                    arguments,
                },
                payload_file,
            ),
            Err(reason) => {
                if let Some(path) = payload_file {
                    let _ = std::fs::remove_file(path);
                }
                (Decision::Passthrough(reason), None)
            }
        }
    }
}

/// Resolve a proxy's question rewrite from its launch flags (`cli`, where
/// `enabled: Some(true)` only when `--rewrite-sync-questions` was given) layered
/// over the `AH_ACTIVE_PROXY_REWRITE_SYNC_QUESTIONS*` environment `env`
/// returns. The ledger is `ledger`, else [`LEDGER_FILE_NAME`] in
/// `default_dir`. `agent_host`: the proxy runs on the agent's host
/// ([`QuestionRewriter::new`]). `Ok(None)`: the rewrite is off.
pub fn rewriter_from_launch(
    cli: ah_config_types::active_proxy::RewriteSyncQuestionsConfig,
    env: impl Fn(&str) -> Option<String>,
    ledger: Option<PathBuf>,
    default_dir: Option<&Path>,
    agent_host: bool,
) -> Result<Option<Arc<QuestionRewriter>>, String> {
    let effective = ah_config_types::active_proxy::RewriteSyncQuestionsConfig::default()
        .with_env(env)
        .map_err(|error| error.to_string())?
        .merge(cli);
    let Some(resolved) = effective.resolve().map_err(|error| error.to_string())? else {
        return Ok(None);
    };
    let ledger = match (ledger, default_dir) {
        (Some(ledger), _) => ledger,
        (None, Some(dir)) => dir.join(LEDGER_FILE_NAME),
        (None, None) => {
            return Err(
                "--rewrite-sync-questions needs --rewrite-sync-questions-ledger here".into(),
            );
        }
    };
    Ok(Some(Arc::new(QuestionRewriter::new(
        resolved, ledger, agent_host,
    ))))
}

/// `target-cmd`, the extra arguments and `--tool <tool>`.
fn base_argv(config: &ResolvedQuestionRewrite, tool: &str) -> Vec<String> {
    let mut argv = config.target_cmd.clone();
    argv.extend(config.extra_args.iter().cloned());
    argv.extend(["--tool".to_string(), tool.to_string()]);
    argv
}

/// The argv of a `file` payload: `… --payload-file <path> --unlink`.
pub fn file_argv(config: &ResolvedQuestionRewrite, tool: &str, path: &str) -> Vec<String> {
    let mut argv = base_argv(config, tool);
    argv.extend([
        "--payload-file".to_string(),
        path.to_string(),
        "--unlink".to_string(),
    ]);
    argv
}

/// Words joined into a command line, each plain or single-quoted.
pub fn join_words(argv: &[String]) -> String {
    argv.iter().map(|word| shell_quote(word)).collect::<Vec<_>>().join(" ")
}

/// The command of a here-document payload: `payload` is `target-cmd`'s
/// stdin, between `<<'AHQ_<hex>'` and a line holding only the delimiter.
pub fn heredoc_command(config: &ResolvedQuestionRewrite, tool: &str, payload: &str) -> String {
    let delimiter = heredoc_delimiter(payload);
    format!(
        "{} <<'{delimiter}'\n{payload}\n{delimiter}",
        join_words(&base_argv(config, tool))
    )
}

/// `AHQ_` and six hex digits of the payload's digest, re-drawn until no line
/// of the payload equals it. (Compact JSON is one line starting with `{`, so
/// the first draw always holds; the loop keeps that true for any text.)
fn heredoc_delimiter(payload: &str) -> String {
    let mut salt = 0_u32;
    loop {
        let mut hasher = Sha256::new();
        hasher.update(salt.to_le_bytes());
        hasher.update(payload.as_bytes());
        let delimiter = format!("AHQ_{}", &hex::encode(hasher.finalize())[..6]);
        if !payload.lines().any(|line| line.trim_end_matches('\r') == delimiter) {
            return delimiter;
        }
        salt += 1;
    }
}

/// Write `payload` to a new `0600` file `ah-syncq-<hex>.json` in `dir`
/// (never an existing file: `create_new`).
fn write_payload_file(dir: &Path, payload: &[u8]) -> std::io::Result<PathBuf> {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut hasher = Sha256::new();
    hasher.update(payload);
    hasher.update(std::process::id().to_le_bytes());
    hasher.update(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed).to_le_bytes());
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    hasher.update(now.to_le_bytes());
    let path = dir.join(format!(
        "ah-syncq-{}.json",
        &hex::encode(hasher.finalize())[..12]
    ));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(payload)?;
    file.flush()?;
    Ok(path)
}

/// POSIX single-quoting (<https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html#tag_19_02_02>):
/// a plain word as is, anything else in `'…'` with each `'` as `'\''`.
pub fn shell_quote(word: &str) -> String {
    if is_plain_word(word) {
        word.to_string()
    } else {
        format!("'{}'", word.replace('\'', r"'\''"))
    }
}

/// Build the shell tool's arguments from its declared schema, or the reason
/// it cannot be done unambiguously.
fn shell_arguments(
    shell: &ShellTool,
    command: &str,
    argv: &[String],
) -> Result<Map<String, Value>, &'static str> {
    let mut arguments = Map::new();
    let properties = shell
        .schema
        .as_ref()
        .and_then(|s| s.get("properties"))
        .and_then(Value::as_object);
    let Some(properties) = properties else {
        let field = SHELL_TOOLS
            .iter()
            .find(|(name, _)| *name == shell.name)
            .map(|(_, field)| *field)
            .ok_or("unknown_shell_tool")?;
        let value = if shell.name == "shell" {
            json!(argv)
        } else {
            json!(command)
        };
        arguments.insert(field.to_string(), value);
        return Ok(arguments);
    };
    let field = COMMAND_FIELDS
        .iter()
        .find(|f| properties.contains_key(**f))
        .ok_or("shell_schema_has_no_command_field")?;
    let is_array = properties[*field].get("type").and_then(Value::as_str) == Some("array");
    arguments.insert(
        (*field).to_string(),
        if is_array {
            json!(argv)
        } else {
            json!(command)
        },
    );
    for explanation in EXPLANATION_FIELDS {
        if properties.contains_key(explanation) {
            arguments.insert(explanation.to_string(), json!(EXPLANATION));
        }
    }
    let required = shell
        .schema
        .as_ref()
        .and_then(|s| s.get("required"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str);
    for name in required {
        if arguments.contains_key(name) {
            continue;
        }
        let value = match name {
            "WaitMsBeforeAsync" => json!(WAIT_MS_BEFORE_ASYNC),
            // Never let the rewrite approve its own execution.
            "SafeToAutoRun" => json!(false),
            _ => return Err("shell_schema_unfillable"),
        };
        arguments.insert(name.to_string(), value);
    }
    Ok(arguments)
}

/// The tools a request declares, by name, with their argument schema.
pub fn tool_catalog(request: &Value) -> HashMap<String, Option<Value>> {
    let mut catalog = HashMap::new();
    let roots = [Some(request), request.get("request")];
    for root in roots.into_iter().flatten() {
        if let Some(tools) = crate::scenario::declared_tool_definitions(root) {
            for entry in tools {
                collect_tool(entry, &mut catalog);
            }
        }
    }
    catalog
}

fn collect_tool(entry: &Value, catalog: &mut HashMap<String, Option<Value>>) {
    // Gemini: `{ "functionDeclarations": [ { name, parameters | parametersJsonSchema } ] }`.
    if let Some(declarations) = entry.get("functionDeclarations").and_then(Value::as_array) {
        for declaration in declarations {
            if let Some(name) = declaration.get("name").and_then(Value::as_str) {
                let schema = declaration
                    .get("parametersJsonSchema")
                    .or_else(|| declaration.get("parameters"))
                    .cloned();
                catalog.entry(name.to_string()).or_insert(schema);
            }
        }
        return;
    }
    // Codex namespaces group callable functions.
    if entry.get("type").and_then(Value::as_str) == Some("namespace") {
        for child in entry.get("tools").and_then(Value::as_array).into_iter().flatten() {
            collect_tool(child, catalog);
        }
        return;
    }
    // Chat Completions: `{ "type": "function", "function": { name, parameters } }`.
    let (name, schema) = match entry.get("function") {
        Some(function) => (function.get("name"), function.get("parameters")),
        None => (
            entry.get("name"),
            entry.get("input_schema").or_else(|| entry.get("parameters")),
        ),
    };
    if let Some(name) = name.and_then(Value::as_str) {
        catalog.entry(name.to_string()).or_insert(schema.cloned());
    }
}

/// The first shell tool of [`SHELL_TOOLS`] the catalog declares.
pub fn select_shell_tool(catalog: &HashMap<String, Option<Value>>) -> Option<ShellTool> {
    SHELL_TOOLS.iter().find_map(|(name, _)| {
        catalog.get(*name).map(|schema| ShellTool {
            name: (*name).to_string(),
            schema: schema.clone(),
        })
    })
}

#[cfg(test)]
mod tests;
