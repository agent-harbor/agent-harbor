// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The single request-capture mechanism for the LLM API proxy.
//!
//! Every agent request the proxy observes — whatever wire protocol carried it —
//! is turned into one [`CapturedRequest`] and written to one consolidated JSONL
//! sink by one [`RequestRecorder`]. This replaces the two hand-rolled
//! `{"type":"request","body":…}` writers that used to live in
//! [`crate::scenario::ScenarioPlayer::log_request`] and the amp backend's
//! `mirror_tools_to_request_log`, and the standalone
//! `scripts/extract-agent-request.py` scanner that re-derived which record
//! carried tools.
//!
//! ## What is single-sourced here
//!
//! - **Writing** the request dump: [`RequestRecorder::record`] is the only place
//!   a request record is serialised. Each wire adapter fills
//!   [`CapturedRequest::tools`] (the sole legitimate per-protocol difference —
//!   chat parses `tools` from the HTTP body, amp parses them from its
//!   `executor_tools_register` frame, cursor carries them client-side and so
//!   records an empty set) and everything downstream is shared.
//! - **Which record carries the tools**: the recorder records the extracted
//!   tool array *explicitly*, so [`extract_from_log`] never has to re-scan the
//!   body — it just picks the first record whose `tools` is non-empty.
//! - **canonicalization + corpus projection**: [`project_corpus`],
//!   [`project_change_points`] and [`extract_from_log`] all funnel through the
//!   one canonicalization function [`crate::scenario::canonical_tool_definitions`] via
//!   [`crate::scenario::capture_agent_request`]. There is no second (bash /
//!   python) canonicalization function.
//!
//! The consolidated sink is JSONL where each entry is
//! `{"type":"request","agent":…,"version":…,"wire":…,"request_id":…,
//!   "timestamp":…,"tools":[…],"body":{…}, …extra}`. `body` carries the full
//! request payload so tests that must assert on the system prompt can read it
//! directly. Entries are concatenated JSON values (pretty or compact), parsed
//! back with a streaming deserializer so both layouts round-trip.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

use ah_config_types::monitoring::RawBodyCaptureSink;
use ah_config_types::session_trust::SessionTrustClass;
use ah_third_party_sinks::request_capture::{RequestCaptureSink, RequestMetadataRecord};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::error::{Error, Result};
use crate::scenario::{
    AGENT_REQUEST_FIXTURE_FILE, canonical_tool_definitions, capture_agent_request,
    declared_tool_definitions,
};

// ── Personal-content guard ──────────────────────────────────────────────────
//
// A capture is a RECORDING: whatever the capturing machine held is what the
// agent sent, and the committed fixture is that recording verbatim. The first
// 26 committed fixtures carried the capturing developer's home paths and the
// complete text of their personal `~/.claude/CLAUDE.md`, because the agent
// walked its ancestor directories for instruction files — correct agent
// behavior — from a workspace that sat under `$HOME`
// (`issues/2026-09-30-recorded-agent-request-fixtures-carry-personal-files.org`).
//
// The guard below is the single rule for "this body may not become a committed
// fixture", and it REFUSES rather than scrubs. A silently truncated fixture is
// harder to debug than one that was never written: the canonical `tools.json`
// a scrub produced would still look plausible, so the capture would be trusted
// while the recorded wire shape no longer matched what the agent sent. A
// refusal names the offending content and stops the capture at the point a
// human can fix the real problem — where the agent was run.

/// Account names that vendor documentation uses as placeholders in example
/// paths. The corpus legitimately quotes `/home/user/project/file.txt` (qwen)
/// and `/Users/name` (opencode) from the agents' OWN tool descriptions, so a
/// bare `/home/<something>` match cannot be the rule — the account component
/// has to be something no real machine would be named.
const PLACEHOLDER_ACCOUNT_NAMES: &[&str] = &[
    "example",
    "me",
    "name",
    "someone",
    "user",
    "username",
    "you",
    "your-username",
    "youruser",
];

/// An absolute path into a user account's home directory, on any of the three
/// layouts the agents run under.
static HOME_PATH_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:/home/|/Users/|[A-Za-z]:\\Users\\)([A-Za-z0-9_][A-Za-z0-9._-]*)")
        .expect("static home-path regex compiles")
});

/// The marker an agent emits when it has quoted an instruction file's BODY into
/// the request (`Contents of <path>.md (project instructions, …):`). The path
/// alone is caught by [`HOME_PATH_RE`]; this catches the quote even when the
/// instruction file was reached by a relative path.
static INSTRUCTION_QUOTE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)Contents of [^\n]{0,300}\.(?:md|mdc|markdown) \(")
        .expect("static instruction-quote regex compiles")
});

/// One reason a recorded body may not be written as a committed capture
/// fixture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonalContentFinding {
    /// Which rule fired, for the error message.
    pub rule: &'static str,
    /// The matched text, trimmed to something safe to print in a test failure.
    pub excerpt: String,
}

impl std::fmt::Display for PersonalContentFinding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.rule, self.excerpt)
    }
}

/// Every string leaf of a JSON value, so the scan sees the decoded text rather
/// than its escaped serialization.
fn string_leaves<'a>(value: &'a JsonValue, out: &mut Vec<&'a str>) {
    match value {
        JsonValue::String(s) => out.push(s.as_str()),
        JsonValue::Array(items) => {
            for item in items {
                string_leaves(item, out);
            }
        }
        JsonValue::Object(map) => {
            for item in map.values() {
                string_leaves(item, out);
            }
        }
        _ => {}
    }
}

/// Scan a recorded request body for content that belongs to the capturing
/// machine rather than to the project.
///
/// Findings are deduplicated and returned in a stable order so an error message
/// is reproducible.
pub fn personal_content_findings(body: &JsonValue) -> Vec<PersonalContentFinding> {
    let mut leaves = Vec::new();
    string_leaves(body, &mut leaves);

    let mut findings: Vec<PersonalContentFinding> = Vec::new();
    let mut push = |rule: &'static str, excerpt: String| {
        if !findings.iter().any(|f| f.rule == rule && f.excerpt == excerpt) {
            findings.push(PersonalContentFinding { rule, excerpt });
        }
    };

    for leaf in leaves {
        for capture in HOME_PATH_RE.captures_iter(leaf) {
            let account = &capture[1];
            if PLACEHOLDER_ACCOUNT_NAMES.contains(&account.to_ascii_lowercase().as_str()) {
                continue;
            }
            push("absolute home path", capture[0].to_string());
        }
        for found in INSTRUCTION_QUOTE_RE.find_iter(leaf) {
            push(
                "quoted instruction-file body",
                found.as_str().trim_end().to_string(),
            );
        }
    }
    findings.sort_by(|a, b| (a.rule, &a.excerpt).cmp(&(b.rule, &b.excerpt)));
    findings
}

/// Refuse a body that carries personal content, naming what was found and what
/// to do about it. `what` identifies the artifact the caller was about to
/// write.
pub fn ensure_no_personal_content(body: &JsonValue, what: &str) -> Result<()> {
    let findings = personal_content_findings(body);
    if findings.is_empty() {
        return Ok(());
    }
    let detail = findings.iter().map(|f| format!("\n  - {f}")).collect::<String>();
    Err(Error::Scenario {
        message: format!(
            "refusing to write {what}: the recorded request carries content from the \
             capturing machine, not from the project:{detail}\n\
             A capture must run with its workspace OUTSIDE $HOME so the agent's \
             instruction-file walk cannot reach personal configuration — see \
             docs/contributors/recording-agent-archives.md. Re-run the capture there \
             rather than editing the fixture by hand."
        ),
    })
}

/// The wire protocol an agent used to declare its tools. The only per-protocol
/// difference the recorder tracks; every other field is shared.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WireProtocol {
    /// HTTP chat / messages / responses (OpenAI, Anthropic, OpenAI-Responses,
    /// and the Codex WebSocket warmup). Tools live on the request body.
    Chat,
    /// amp thread-actor RivetKit protocol — tools are declared client-side via
    /// the `executor_tools_register` frame (server-side inference means amp
    /// never sends an OpenAI/Anthropic `tools` request the proxy could log).
    Amp,
    /// Cursor Connect/protobuf — tools are carried client-side, so the recorded
    /// tool set is empty and cursor is corpus-exempt AS DATA (no `tools.json`
    /// is ever projected), not via a special case scattered across scripts.
    Cursor,
}

impl WireProtocol {
    /// The protocol's stable id, as it appears in a capture record.
    ///
    /// Public since TPWI M29 unit D2: it is also the value
    /// [`ah_third_party_sinks::request_capture::RequestMetadataRecord::of`]
    /// checks against its allowlist, so the two sinks name the same protocol
    /// with the same string instead of transcribing it twice.
    pub fn as_str(self) -> &'static str {
        match self {
            WireProtocol::Chat => "chat",
            WireProtocol::Amp => "amp",
            WireProtocol::Cursor => "cursor",
        }
    }
}

/// One captured agent request, the unit written to the consolidated sink.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedRequest {
    /// Agent slug (`claude-code`, `codex`, `amp`, …). May be empty when the
    /// wire adapter cannot resolve it (the corpus version is supplied by the
    /// capture command instead).
    pub agent: String,
    /// Agent version, when known to the adapter.
    pub version: String,
    /// Wire protocol that carried the request.
    pub wire: WireProtocol,
    /// The declared tool catalogue — the only per-protocol-different content.
    /// Empty for corpus-exempt wires (cursor) and requests that declare no
    /// tools.
    pub tools: Vec<JsonValue>,
    /// The full request body, so consumers that must assert on the system
    /// prompt / sampling params can read it without a second capture path.
    pub full_body: JsonValue,
    /// RFC3339 capture timestamp.
    pub timestamp: String,
    /// The proxy request id, when available.
    pub request_id: String,
    /// Adapter-specific debug metadata (chat records headers / scenario /
    /// api_key / path / client_format here). Kept open so the consolidated
    /// dump remains a superset of the per-adapter debug logs it replaced.
    #[serde(default, skip_serializing_if = "JsonMap::is_empty")]
    pub extra: JsonMap<String, JsonValue>,
}

impl CapturedRequest {
    /// Build a minimal captured request. Callers set [`Self::extra`] afterwards
    /// when they carry adapter-specific debug metadata.
    pub fn new(
        agent: impl Into<String>,
        version: impl Into<String>,
        wire: WireProtocol,
        tools: Vec<JsonValue>,
        full_body: JsonValue,
        request_id: impl Into<String>,
    ) -> Self {
        CapturedRequest {
            agent: agent.into(),
            version: version.into(),
            wire,
            tools,
            full_body,
            timestamp: chrono::Utc::now().to_rfc3339(),
            request_id: request_id.into(),
            extra: JsonMap::new(),
        }
    }

    /// Serialise into the on-disk record shape (a JSON object). `body` mirrors
    /// [`Self::full_body`] so the record stays compatible with consumers that
    /// read `entry.body`.
    fn to_record(&self) -> JsonValue {
        let mut map = JsonMap::new();
        map.insert("type".into(), JsonValue::String("request".into()));
        map.insert(
            "timestamp".into(),
            JsonValue::String(self.timestamp.clone()),
        );
        map.insert("agent".into(), JsonValue::String(self.agent.clone()));
        map.insert("version".into(), JsonValue::String(self.version.clone()));
        map.insert("wire".into(), JsonValue::String(self.wire.as_str().into()));
        map.insert(
            "request_id".into(),
            JsonValue::String(self.request_id.clone()),
        );
        map.insert("tools".into(), JsonValue::Array(self.tools.clone()));
        map.insert("body".into(), self.full_body.clone());
        for (k, v) in &self.extra {
            map.entry(k.clone()).or_insert_with(|| v.clone());
        }
        JsonValue::Object(map)
    }
}

/// The one writer of request dumps. Cheap to construct per request (chat
/// resolves a per-scenario/per-key sink path) or once per session (amp).
///
/// Cloning shares the same write-lock (an `Arc<Mutex<()>>`), so a recorder cloned
/// into several concurrent tasks — the transparent MITM path spawns one task per
/// HTTP/2 stream — serialises its appends and never interleaves two JSONL
/// records. The serial mock path is unaffected: it holds a single recorder and
/// the lock is always uncontended.
#[derive(Debug, Clone, Default)]
pub struct RequestRecorder {
    /// Resolved sink path, or `"stdout"`, or `None` (recording disabled).
    sink: Option<String>,
    /// Emit compact single-line JSON instead of pretty (matches the caller's
    /// `minimize_logs` setting).
    minimize: bool,
    /// Serialises concurrent [`Self::record`] calls so records from separate
    /// tasks (e.g. HTTP/2 streams) are appended whole, never interleaved. Shared
    /// across clones because it is an `Arc`.
    write_lock: Arc<Mutex<()>>,
    /// Whether a trusted-local session's lines carry the request body
    /// (`specs/LLM-Request-Capture.md` LRC-AREQ8: only when fixtures are asked
    /// for). Without it every line is the metadata record a granted session
    /// writes. `true` unless [`Self::without_bodies`] says otherwise.
    bodies: bool,
}

impl RequestRecorder {
    /// Create a recorder writing to `sink` (`None` disables recording;
    /// `"stdout"` writes to stdout; any other value is a file path).
    pub fn new(sink: Option<impl Into<String>>) -> Self {
        RequestRecorder {
            sink: sink.map(Into::into),
            minimize: false,
            write_lock: Arc::new(Mutex::new(())),
            bodies: true,
        }
    }

    /// Write each request's metadata record instead of its body, in every
    /// session (LRC-AREQ8: an ordinary session writes no request bodies).
    #[must_use]
    pub fn without_bodies(mut self) -> Self {
        self.bodies = false;
        self
    }

    /// Toggle compact serialisation.
    pub fn with_minimize(mut self, minimize: bool) -> Self {
        self.minimize = minimize;
        self
    }

    /// Whether this recorder will write anything.
    pub fn is_active(&self) -> bool {
        self.sink.as_deref().is_some_and(|s| s != "none")
    }

    /// Append one captured request to the consolidated sink.
    ///
    /// # The boundary this append crosses (TPWI M29 unit D2)
    ///
    /// `requests.jsonl` carries [`CapturedRequest::full_body`] — the complete
    /// request payload — so it is one of the two raw-body sinks
    /// `platform/specs/Third-Party-Web-Integration.md` §"Data handling,
    /// no-store, and redaction" governs. Since M29 unit D2 the append goes
    /// through [`RequestCaptureSink`], and which of its two surfaces is reached
    /// is decided by the session trust class rather than by a flag:
    ///
    /// * a **trusted-local** session holds the witness, so a
    ///   [`RawBodyCaptureSink`] can be constructed and the record is written
    ///   with its body, byte for byte as before; and
    /// * a session under a **third-party grant** cannot construct one at all,
    ///   so the body-bearing surface is unreachable and one
    ///   [`RequestMetadataRecord`] line is written instead — digested
    ///   identifiers, the wire id, the tool count, the body's length and its
    ///   SHA-256, which is §"Request-capture defaults"'s *"metadata/hashes
    ///   only"*.
    ///
    /// Recording *nothing* for a granted session was the other option and it is
    /// the wrong one: an absence from a sink nobody writes to is not evidence,
    /// which is the empty sweep that section rejects by name.
    pub fn record(&self, captured: &CapturedRequest) -> Result<()> {
        let Some(sink) = self.sink.as_deref() else {
            return Ok(());
        };
        if sink == "none" {
            return Ok(());
        }

        let record = captured.to_record();
        let json = if self.minimize {
            serde_json::to_string(&record).unwrap_or_else(|_| "{}".to_string())
        } else {
            serde_json::to_string_pretty(&record).unwrap_or_else(|_| "{}".to_string())
        };

        // Serialise the whole append so concurrent recorders (one per HTTP/2
        // stream task on the transparent MITM path) never interleave records. A
        // poisoned lock still lets us write — the guarded data is unit, so a
        // panic in another writer left nothing half-written to recover.
        let _write_guard = self.write_lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

        if sink == "stdout" {
            // stdout is not the capture plane: it is a developer's terminal, it
            // is not a durable sink, and the trust-class decision for it is the
            // launcher's `--request-log` choice rather than this writer's. Left
            // exactly as it was so the decision has one home.
            let _ = writeln!(std::io::stdout(), "{}", json);
            return Ok(());
        }

        let class = session_trust_class();
        match class {
            SessionTrustClass::TrustedLocal(witness) if self.bodies => {
                let capability = RawBodyCaptureSink::for_trusted_local(witness, Path::new(sink));
                RequestCaptureSink::raw_body(&capability).append_request_body(&json).map_err(
                    |refusal| Error::Scenario {
                        message: format!("Failed to write request log {sink}: {refusal}"),
                    },
                )?;
            }
            // A granted session, or one that did not ask for fixtures
            // (LRC-AREQ8): the metadata record, which cannot hold a body.
            SessionTrustClass::TrustedLocal(_) | SessionTrustClass::ThirdPartyNoStore(_) => {
                let body = serde_json::to_vec(&captured.full_body).unwrap_or_else(|_| Vec::new());
                let metadata = RequestMetadataRecord::of(
                    class,
                    &captured.request_id,
                    &captured.agent,
                    captured.wire.as_str(),
                    u32::try_from(captured.tools.len()).unwrap_or(u32::MAX),
                    &body,
                    captured_at_ms(&captured.timestamp),
                )
                .map_err(|refusal| Error::Scenario {
                    message: format!(
                        "Failed to build a request-capture metadata record: {refusal}"
                    ),
                })?;
                RequestCaptureSink::metadata_only(Path::new(sink))
                    .append_request_metadata(&metadata)
                    .map_err(|refusal| Error::Scenario {
                        message: format!("Failed to write request log {sink}: {refusal}"),
                    })?;
            }
        }
        Ok(())
    }
}

/// This process's session trust class, resolved once from the
/// executor-propagated environment marker.
///
/// The same resolution `ah_rest_server::ahr_events` uses, and for the same
/// reason: the class is fixed at launch, the marker exists precisely so
/// unrelated call sites can read one spelling of it, and
/// [`SessionTrustClass::from_env`] is **fail-safe** — anything other than an
/// explicitly falsy or absent marker reads as a grant, so a drifted spelling
/// errs toward recording metadata rather than bodies.
///
/// Resolved once rather than per record, so one session's sink cannot be half
/// bodies and half summaries.
fn session_trust_class() -> &'static SessionTrustClass {
    static CLASS: OnceLock<SessionTrustClass> = OnceLock::new();
    CLASS.get_or_init(SessionTrustClass::from_env)
}

/// [`CapturedRequest::timestamp`] as milliseconds since the Unix epoch.
///
/// Zero when the RFC 3339 string does not parse, rather than `now()`: a
/// metadata record is evidence about when a request was captured, and
/// substituting the current time would make an unparseable timestamp look like
/// a successfully recorded one.
fn captured_at_ms(timestamp: &str) -> i64 {
    chrono::DateTime::parse_from_rfc3339(timestamp)
        .map(|parsed| parsed.timestamp_millis())
        .unwrap_or(0)
}

/// The consolidated [`RequestRecorder`] plus the CLI-supplied `agent`/`version`
/// the transparent MITM path cannot infer from the wire.
///
/// This is how the REAL raw-TLS-MITM capture path feeds the SAME single
/// [`RequestRecorder`] the mock path uses (both stacks converge on one
/// mechanism): the launcher builds one tee and hands a clone to each
/// per-connection / per-stream MITM context. Because the recorder shares its
/// write-lock across clones, concurrent HTTP/2 stream tasks record without
/// interleaving. `agent`/`version` are carried here rather than sniffed from
/// headers, per the [`CapturedRequest`] contract.
#[derive(Debug, Clone)]
pub struct RequestRecordTee {
    /// The single consolidated request-capture sink, shared with the mock path.
    pub recorder: RequestRecorder,
    /// Agent slug for recorded requests (CLI-supplied).
    pub agent: String,
    /// Agent version for recorded requests (CLI-supplied; may be empty).
    pub version: String,
}

/// Summary of a corpus projection run.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProjectionSummary {
    /// Fixtures (re)written.
    pub written: usize,
    /// Fixtures left untouched (tool definitions unchanged).
    pub unchanged: usize,
    /// Redundant version directories pruned (change-point mode only).
    pub pruned: usize,
}

/// Read every value from a consolidated recorder sink (JSONL of concatenated
/// JSON objects, pretty or compact).
fn read_records(log: &Path) -> Result<Vec<JsonValue>> {
    let raw = std::fs::read_to_string(log).map_err(|e| Error::Scenario {
        message: format!("failed to read request log {}: {}", log.display(), e),
    })?;
    let mut out = Vec::new();
    let stream = serde_json::Deserializer::from_str(&raw).into_iter::<JsonValue>();
    for value in stream {
        let value = value.map_err(|e| Error::Scenario {
            message: format!("invalid JSON in request log {}: {}", log.display(), e),
        })?;
        out.push(value);
    }
    Ok(out)
}

/// The full request body of the first tool-bearing record in a consolidated
/// sink, or `None` when no record declares tools.
///
/// A record carries tools when its explicit `tools` array is non-empty (the
/// recorder extracts it up front). For records written by an older format the
/// body's own `tools` array is used as a fallback.
fn first_tool_bearing_body(records: &[JsonValue]) -> Option<JsonValue> {
    for record in records {
        if record.get("type").and_then(JsonValue::as_str) != Some("request") {
            continue;
        }
        let has_explicit_tools =
            record.get("tools").and_then(JsonValue::as_array).is_some_and(|t| !t.is_empty());
        let body = record.get("body");
        let has_body_tools =
            body.and_then(declared_tool_definitions).is_some_and(|t| !t.is_empty());
        if has_explicit_tools || has_body_tools {
            if let Some(body) = body {
                return Some(body.clone());
            }
        }
    }
    None
}

/// Extract the first tool-bearing request body from a consolidated recorder
/// sink and write it as `corpus/{agent}/{version}/request.json` — the
/// network-free replay input the corpus projection consumes.
///
/// This is the Rust replacement for `scripts/extract-agent-request.py`: the
/// recorder already records the extracted `tools` explicitly, so this never has
/// to re-scan a body to find the tools-bearing request.
///
/// Returns the number of declared tools in the extracted request.
pub fn extract_from_log(log: &Path, agent: &str, version: &str, corpus: &Path) -> Result<usize> {
    let records = read_records(log)?;
    let Some(body) = first_tool_bearing_body(&records) else {
        return Err(Error::Scenario {
            message: format!("no tool-bearing request found in {}", log.display()),
        });
    };
    // The point a recording becomes a committed artifact — refuse here rather
    // than discover the leak in review (or not at all).
    ensure_no_personal_content(
        &body,
        &format!(
            "the {agent} {version} corpus entry extracted from {}",
            log.display()
        ),
    )?;
    let tool_count = declared_tool_definitions(&body).map(|t| t.len()).unwrap_or(0);
    let out_dir = corpus.join(agent).join(version);
    std::fs::create_dir_all(&out_dir).map_err(|e| Error::Scenario {
        message: format!("failed to create corpus dir {}: {}", out_dir.display(), e),
    })?;
    let out_file = out_dir.join("request.json");
    let json = serde_json::to_string_pretty(&body).map_err(|e| Error::Scenario {
        message: format!("failed to serialise request body: {}", e),
    })?;
    std::fs::write(&out_file, json).map_err(|e| Error::Scenario {
        message: format!("failed to write {}: {}", out_file.display(), e),
    })?;
    Ok(tool_count)
}

/// Read, parse and personal-content-check one corpus `request.json`.
///
/// The manual capture recipe copies a `request.json` into the corpus by hand,
/// which bypasses [`extract_from_log`], so the canonicalization step has to
/// apply the same rule: a corpus entry carrying personal content never becomes
/// a committed `tools.json`.
fn read_corpus_request(request_file: &Path) -> Result<JsonValue> {
    let raw = std::fs::read_to_string(request_file).map_err(|e| Error::Scenario {
        message: format!("failed to read {}: {}", request_file.display(), e),
    })?;
    let body: JsonValue = serde_json::from_str(&raw).map_err(|e| Error::Scenario {
        message: format!("invalid JSON in {}: {}", request_file.display(), e),
    })?;
    ensure_no_personal_content(&body, &request_file.display().to_string())?;
    Ok(body)
}

/// Canonical tool definitions of a recorded `request.json`.
fn canonical_of_request(request_file: &Path) -> Result<Option<JsonValue>> {
    Ok(canonical_tool_definitions(&read_corpus_request(
        request_file,
    )?))
}

/// Replay every `{agent}/{version}/request.json` under `corpus` through the
/// canonical capture path, refreshing fixtures under `out`. No change-point
/// dedup — writes every version that declares tools.
///
/// This is the byte-identical corpus refresh behind
/// `just capture-agent-request-fixtures`. Optional `agent_filter` /
/// `version_filter` restrict the replay to a single fixture (used by
/// `just record-agent-archive <tool> <version>`).
pub fn project_corpus(
    corpus: &Path,
    out: &Path,
    agent_filter: Option<&str>,
    version_filter: Option<&str>,
) -> Result<ProjectionSummary> {
    let mut summary = ProjectionSummary::default();

    let mut agents = list_subdirs(corpus)?;
    agents.sort();
    for agent_dir in agents {
        let agent = dir_name(&agent_dir)?;
        if let Some(want) = agent_filter {
            if agent != want {
                continue;
            }
        }
        let mut versions = list_subdirs(&agent_dir)?;
        versions.sort();
        for version_dir in versions {
            let version = dir_name(&version_dir)?;
            if let Some(want) = version_filter {
                if version != want {
                    continue;
                }
            }
            let request_file = version_dir.join("request.json");
            if !request_file.exists() {
                continue;
            }
            let body = read_corpus_request(&request_file)?;
            if capture_agent_request(out, &agent, &version, &body)? {
                summary.written += 1;
            } else {
                summary.unchanged += 1;
            }
        }
    }
    Ok(summary)
}

/// Change-point projection for one agent: walk `order` (the authoritative
/// chronological version list) and keep a fixture only where the canonical tool
/// definitions differ from the previous KEPT version. Versions whose schema is
/// unchanged have their archive dir under `out` and their `request.json` under
/// `corpus` pruned, so the committed corpus holds only change points.
///
/// This is the Rust replacement for the `canon_tools()` change-point walk that
/// used to live in `scripts/capture-agent-archives.sh`; it reuses the single
/// Rust canonicalization function instead of a weaker key-sort in bash.
pub fn project_change_points(
    corpus: &Path,
    out: &Path,
    agent: &str,
    order: &[String],
) -> Result<ProjectionSummary> {
    let mut summary = ProjectionSummary::default();
    let mut last_kept: Option<JsonValue> = None;

    for version in order {
        let request_file = corpus.join(agent).join(version).join("request.json");
        if !request_file.exists() {
            continue;
        }
        let canonical = canonical_of_request(&request_file)?;
        let Some(canonical) = canonical else {
            // Declares no tools — nothing to archive; drop any transient dirs.
            prune_version(corpus, out, agent, version, &mut summary);
            continue;
        };

        if last_kept.as_ref() == Some(&canonical) {
            // Unchanged from the last kept schema — it resolves to the previous
            // change point at test time, so keep no archive for this version.
            prune_version(corpus, out, agent, version, &mut summary);
            continue;
        }

        let body = read_corpus_request(&request_file)?;
        if capture_agent_request(out, agent, version, &body)? {
            summary.written += 1;
        } else {
            summary.unchanged += 1;
        }
        last_kept = Some(canonical);
    }
    Ok(summary)
}

fn prune_version(
    corpus: &Path,
    out: &Path,
    agent: &str,
    version: &str,
    summary: &mut ProjectionSummary,
) {
    let archive_dir = out.join(agent).join(version);
    let corpus_dir = corpus.join(agent).join(version);
    let mut pruned = false;
    if archive_dir.exists() {
        let _ = std::fs::remove_dir_all(&archive_dir);
        pruned = true;
    }
    if corpus_dir.exists() {
        let _ = std::fs::remove_dir_all(&corpus_dir);
        pruned = true;
    }
    if pruned {
        summary.pruned += 1;
    }
}

fn list_subdirs(dir: &Path) -> Result<Vec<PathBuf>> {
    Ok(std::fs::read_dir(dir)
        .map_err(|e| Error::Scenario {
            message: format!("failed to read {}: {}", dir.display(), e),
        })?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect())
}

fn dir_name(dir: &Path) -> Result<String> {
    dir.file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_string())
        .ok_or_else(|| Error::Scenario {
            message: format!("invalid directory name: {}", dir.display()),
        })
}

/// Print the canonical serialisation of a `tools.json` / `request.json` for the
/// coverage gate. The committed corpus is already Rust-canonical, so this is a
/// convenience for out-of-band comparison, not a second canonicalization function.
pub fn canonicalize_file(path: &Path) -> Result<String> {
    let raw = std::fs::read_to_string(path).map_err(|e| Error::Scenario {
        message: format!("failed to read {}: {}", path.display(), e),
    })?;
    let value: JsonValue = serde_json::from_str(&raw).map_err(|e| Error::Scenario {
        message: format!("invalid JSON in {}: {}", path.display(), e),
    })?;
    // Accept either a request body (extract tools) or an already-canonical
    // tools array (wrap so the canonicalization function can re-key it).
    let canonical = canonical_tool_definitions(&value).or_else(|| {
        value
            .as_array()
            .and_then(|_| canonical_tool_definitions(&serde_json::json!({ "tools": value })))
    });
    let canonical = canonical.ok_or_else(|| Error::Scenario {
        message: format!("{} declares no tools", path.display()),
    })?;
    serde_json::to_string(&canonical).map_err(|e| Error::Scenario {
        message: format!("failed to serialise canonical tools: {}", e),
    })
}

/// The canonical fixture filename (`tools.json`), re-exported for the CLI.
pub const FIXTURE_FILE: &str = AGENT_REQUEST_FIXTURE_FILE;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn canned_body() -> JsonValue {
        json!({
            "model": "gpt-4o-mini",
            "stream": true,
            "messages": [{ "role": "user", "content": "hello" }],
            "tools": [
                {
                    "type": "function",
                    "name": "shell_command",
                    "description": "Runs a PowerShell command.",
                    "parameters": {
                        "type": "object",
                        "required": ["command"],
                        "properties": { "command": { "type": "string" } },
                        "additionalProperties": false
                    },
                    "cache_control": { "type": "ephemeral" }
                },
                { "type": "web_search", "external_web_access": true },
                {
                    "type": "function",
                    "name": "apply_patch",
                    "description": "Applies a patch.",
                    "parameters": { "type": "object", "properties": { "patch": { "type": "string" } } }
                }
            ]
        })
    }

    #[test]
    fn record_writes_body_and_tools() {
        let dir = tempfile::tempdir().unwrap();
        let sink = dir.path().join("requests.jsonl");
        let recorder = RequestRecorder::new(Some(sink.to_string_lossy().to_string()));
        let body = canned_body();
        let tools = declared_tool_definitions(&body).cloned().unwrap_or_default();
        let captured =
            CapturedRequest::new("codex", "9.9.9", WireProtocol::Chat, tools, body, "req-1");
        recorder.record(&captured).unwrap();

        let records = read_records(&sink).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0]["type"], "request");
        assert_eq!(records[0]["wire"], "chat");
        assert_eq!(records[0]["body"]["stream"], true);
        assert_eq!(records[0]["tools"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn concurrent_record_calls_never_interleave_jsonl() {
        // The transparent MITM path spawns one task per HTTP/2 stream, each
        // calling `record()` on a CLONE of the shared recorder. Cloning shares
        // the internal write-lock, so N concurrent appends must produce N whole,
        // well-formed JSONL records — never a corrupted interleaving.
        let dir = tempfile::tempdir().unwrap();
        let sink = dir.path().join("requests.jsonl");
        let recorder =
            RequestRecorder::new(Some(sink.to_string_lossy().to_string())).with_minimize(true);

        const WRITERS: usize = 8;
        const PER_WRITER: usize = 32;
        let mut handles = Vec::new();
        for w in 0..WRITERS {
            let recorder = recorder.clone();
            let body = canned_body();
            handles.push(std::thread::spawn(move || {
                let tools = declared_tool_definitions(&body).cloned().unwrap_or_default();
                for i in 0..PER_WRITER {
                    let captured = CapturedRequest::new(
                        "codex",
                        "9.9.9",
                        WireProtocol::Chat,
                        tools.clone(),
                        body.clone(),
                        format!("req-{w}-{i}"),
                    );
                    recorder.record(&captured).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        // Every record parses back cleanly (an interleave would corrupt JSON and
        // fail the streaming parse) and all N are present.
        let records = read_records(&sink).unwrap();
        assert_eq!(records.len(), WRITERS * PER_WRITER);
        for record in &records {
            assert_eq!(record["type"], "request");
            assert_eq!(record["tools"].as_array().unwrap().len(), 3);
        }
    }

    #[test]
    fn personal_content_scan_separates_real_accounts_from_placeholders() {
        // The real leak: an absolute path into a developer's home directory.
        let findings = personal_content_findings(&json!({
            "system": [{ "text": "Primary working directory: /home/zahary/ah/wip/agent-harbor" }]
        }));
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].rule, "absolute home path");
        assert_eq!(findings[0].excerpt, "/home/zahary");

        // The same shape on the other two layouts.
        for path in [
            "/Users/jdoe/src/agent-harbor",
            r"C:\Users\jdoe\src\agent-harbor",
        ] {
            let findings = personal_content_findings(&json!({ "cwd": path }));
            assert_eq!(findings.len(), 1, "{path} must be flagged");
            assert_eq!(findings[0].rule, "absolute home path");
        }

        // Documentation placeholders the corpus legitimately quotes from the
        // agents' OWN tool descriptions must NOT fire, or the rule is unusable.
        let findings = personal_content_findings(&json!({
            "tools": [{
                "description": "Reads a file, e.g. /home/user/project/file.txt or /Users/name/notes.md"
            }]
        }));
        assert!(findings.is_empty(), "placeholders flagged: {findings:?}");
    }

    #[test]
    fn personal_content_scan_catches_a_quoted_instruction_file() {
        // The quote marker fires even when the instruction file was reached by
        // a relative path, so the rule does not depend on the home-path match.
        let findings = personal_content_findings(&json!({
            "messages": [{
                "content": [{
                    "text": "Contents of ../CLAUDE.md (project instructions, checked into the codebase):\n\n# My setup"
                }]
            }]
        }));
        assert_eq!(findings.len(), 1, "{findings:?}");
        assert_eq!(findings[0].rule, "quoted instruction-file body");

        // A tool description that merely NAMES an instruction file is fine —
        // only a quoted body is a leak.
        let findings = personal_content_findings(&json!({
            "tools": [{ "description": "Honour the project's CLAUDE.md (if present)." }]
        }));
        assert!(findings.is_empty(), "mere mention flagged: {findings:?}");
    }

    #[test]
    fn extract_from_log_refuses_a_body_carrying_personal_content() {
        let dir = tempfile::tempdir().unwrap();
        let sink = dir.path().join("requests.jsonl");
        let recorder =
            RequestRecorder::new(Some(sink.to_string_lossy().to_string())).with_minimize(true);
        let mut body = canned_body();
        body["system"] = json!("Primary working directory: /home/zahary/ah/wip/agent-harbor");
        let tools = declared_tool_definitions(&body).cloned().unwrap_or_default();
        recorder
            .record(&CapturedRequest::new(
                "codex",
                "9.9.9",
                WireProtocol::Chat,
                tools,
                body,
                "req-1",
            ))
            .unwrap();

        let corpus = dir.path().join("corpus");
        let error = extract_from_log(&sink, "codex", "9.9.9", &corpus)
            .expect_err("a leaking capture must be refused, not written");
        let message = error.to_string();
        assert!(message.contains("/home/zahary"), "{message}");
        assert!(message.contains("OUTSIDE $HOME"), "{message}");
        // Refusal means NOTHING is written: a half-scrubbed fixture that still
        // canonicalizes cleanly is the outcome this guard exists to avoid.
        assert!(!corpus.join("codex").join("9.9.9").join("request.json").exists());
    }

    #[test]
    fn project_corpus_refuses_a_hand_copied_leaking_request() {
        // The manual recipe copies a request.json into the corpus by hand,
        // bypassing extract_from_log — canonicalization must apply the same rule.
        let dir = tempfile::tempdir().unwrap();
        let corpus = dir.path().join("corpus");
        let req_dir = corpus.join("codex").join("9.9.9-leak");
        std::fs::create_dir_all(&req_dir).unwrap();
        let mut body = canned_body();
        body["instructions"] =
            json!("Contents of /home/zahary/.claude/CLAUDE.md (project instructions):\n# secrets");
        std::fs::write(
            req_dir.join("request.json"),
            serde_json::to_string_pretty(&body).unwrap(),
        )
        .unwrap();
        let out = dir.path().join("agent-requests");

        let error = project_corpus(&corpus, &out, None, None)
            .expect_err("a leaking corpus entry must not canonicalize");
        let message = error.to_string();
        assert!(
            message.contains("quoted instruction-file body"),
            "{message}"
        );
        assert!(!out.join("codex").join("9.9.9-leak").exists());
    }

    #[test]
    fn extract_from_log_picks_first_tool_bearing_body() {
        let dir = tempfile::tempdir().unwrap();
        let sink = dir.path().join("requests.jsonl");
        let recorder =
            RequestRecorder::new(Some(sink.to_string_lossy().to_string())).with_minimize(true);
        // A tool-less record first, then a tool-bearing one.
        let empty = CapturedRequest::new(
            "codex",
            "9.9.9",
            WireProtocol::Chat,
            vec![],
            json!({"messages": []}),
            "req-0",
        );
        recorder.record(&empty).unwrap();
        let body = canned_body();
        let tools = declared_tool_definitions(&body).cloned().unwrap_or_default();
        recorder
            .record(&CapturedRequest::new(
                "codex",
                "9.9.9",
                WireProtocol::Chat,
                tools,
                body,
                "req-1",
            ))
            .unwrap();

        let corpus = dir.path().join("corpus");
        let n = extract_from_log(&sink, "codex", "9.9.9", &corpus).unwrap();
        assert_eq!(n, 3);
        let request = corpus.join("codex").join("9.9.9").join("request.json");
        assert!(request.exists());
    }

    #[test]
    fn project_corpus_is_idempotent_and_strips_cache_control() {
        let dir = tempfile::tempdir().unwrap();
        let corpus = dir.path().join("corpus");
        let req_dir = corpus.join("codex").join("9.9.9-test");
        std::fs::create_dir_all(&req_dir).unwrap();
        std::fs::write(
            req_dir.join("request.json"),
            serde_json::to_string_pretty(&canned_body()).unwrap(),
        )
        .unwrap();
        let out = dir.path().join("agent-requests");

        let s1 = project_corpus(&corpus, &out, None, None).unwrap();
        assert_eq!(s1.written, 1);
        let fixture = out.join("codex").join("9.9.9-test").join("tools.json");
        let bytes1 = std::fs::read(&fixture).unwrap();
        assert!(!String::from_utf8_lossy(&bytes1).contains("cache_control"));
        assert_eq!(
            serde_json::from_slice::<JsonValue>(&bytes1).unwrap().as_array().unwrap().len(),
            3
        );

        let s2 = project_corpus(&corpus, &out, None, None).unwrap();
        assert_eq!(s2.written, 0);
        assert_eq!(s2.unchanged, 1);
        assert_eq!(std::fs::read(&fixture).unwrap(), bytes1);
    }

    #[test]
    fn canonicalize_file_is_idempotent_on_its_own_output() {
        // Self-loop: canonicalizing the projected tools.json (a bare canonical
        // tools array) must reproduce the same canonical bytes — the property
        // the folded recorder crate's `recorder_is_idempotent_when_reprocessing_
        // its_own_output` test guarded.
        let dir = tempfile::tempdir().unwrap();
        let corpus = dir.path().join("corpus");
        let req_dir = corpus.join("codex").join("9.9.9-selfloop");
        std::fs::create_dir_all(&req_dir).unwrap();
        std::fs::write(
            req_dir.join("request.json"),
            serde_json::to_string_pretty(&canned_body()).unwrap(),
        )
        .unwrap();
        let out = dir.path().join("agent-requests");
        project_corpus(&corpus, &out, None, None).unwrap();
        let fixture = out.join("codex").join("9.9.9-selfloop").join("tools.json");

        let once = canonicalize_file(&fixture).unwrap();
        // Re-canonicalizing the canonical string must be stable.
        let tmp = dir.path().join("canon.json");
        std::fs::write(&tmp, &once).unwrap();
        let twice = canonicalize_file(&tmp).unwrap();
        assert_eq!(once, twice);
        assert!(!once.contains("cache_control"));
    }

    #[test]
    fn change_point_keeps_only_schema_changes_and_prunes_redundant() {
        let dir = tempfile::tempdir().unwrap();
        let corpus = dir.path().join("corpus");
        let out = dir.path().join("agent-requests");
        // v1 baseline, v2 identical schema (redundant), v3 new tool.
        let base = canned_body();
        let mut changed = canned_body();
        changed["tools"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type": "function", "name": "new_tool", "parameters": {}}));
        for (ver, body) in [("1.0.0", &base), ("1.1.0", &base), ("1.2.0", &changed)] {
            let d = corpus.join("codex").join(ver);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("request.json"),
                serde_json::to_string_pretty(body).unwrap(),
            )
            .unwrap();
        }
        let order = [
            "1.0.0".to_string(),
            "1.1.0".to_string(),
            "1.2.0".to_string(),
        ];
        let s = project_change_points(&corpus, &out, "codex", &order).unwrap();
        assert_eq!(s.written, 2, "baseline + change point kept");
        assert_eq!(s.pruned, 1, "redundant v2 pruned");
        assert!(out.join("codex").join("1.0.0").join("tools.json").exists());
        assert!(!out.join("codex").join("1.1.0").exists());
        assert!(out.join("codex").join("1.2.0").join("tools.json").exists());
        // Redundant corpus entry pruned too, so the committed corpus stays
        // change-points-only.
        assert!(!corpus.join("codex").join("1.1.0").exists());
    }
}
