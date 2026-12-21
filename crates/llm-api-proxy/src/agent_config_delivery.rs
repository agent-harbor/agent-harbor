// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared Agent Configuration's **proxy delivery**
//! (`specs/Shared-Agent-Configuration/Proxy-Delivery.md`, milestone SAC-M16):
//! what the proxy does for a session whose launcher handed it a
//! [`ProxyDeliverySpec`].
//!
//! The proxy only ever edits **responses**, never a request (SAC-AREQ10). Two
//! edits are carried by this stage: the **read injection** (§ "The read
//! injection", SAC-AREQ9; its decision and response writers are
//! [`crate::read_injection`], and this stage holds its latch, ledger and
//! events: [`AgentConfigDelivery::plan_read_injection`]), and
//! **Antigravity CLI's experiment flag**
//! (§ "Antigravity CLI's experiment flag", SAC-AREQ8): agy loads its rules and
//! instruction files (`AGENTS.md`, `~/.gemini/AGENTS.md`,
//! `~/.gemini/config/rules/`, `.agents/rules/`) only when Google's answer to
//! its `POST /v1internal:listExperiments` turns [`ANTIGRAVITY_RULE_FLAG`] on.
//! When the spec asks for it, the answer the proxy relays to agy on its Cloud
//! Code hosts ([`CLOUD_CODE_HOSTS`]) has the flag on ([`edit_answer`]):
//!
//! - the flag present with `boolValue: false` (or with no value, protobuf
//!   JSON's encoding of `false`) is set to `true`;
//! - the flag absent is appended as `{"name": …, "boolValue": true}`;
//! - the flag already `true`: the answer is relayed byte for byte;
//! - no other flag or experiment id is changed, added or removed;
//! - an edited body is decoded from its content coding, re-serialized, and
//!   sent without content coding, with its length recomputed;
//! - a non-2xx answer, a body that is not JSON, or one without a `flags` array
//!   of `{"name", …}` objects is relayed unchanged.
//!
//! Every edit is recorded in the session's synthesized-turn ledger before it
//! is delivered (`kind: experiment-flag`: Google's answer and the edited
//! one); an edit the ledger cannot record is not delivered. Each
//! `listExperiments` answer is a session event naming its outcome, and a
//! session whose first `streamGenerateContent` request passes with no
//! recognised `listExperiments` exchange gets a warning event: the call was
//! renamed or its answer changed shape in an agy release, and the rules may
//! not load.
//!
//! The session events go to the session's task manager socket, as the
//! launcher's own lifecycle events do (`ah agent start`'s
//! `emit_session_log_to_task_manager_socket`): one `log` event each, with tool
//! execution id [`PROXY_DELIVERY_EVENT_ID`]. They are best effort, in order,
//! and every one is also logged.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ah_domain_types::agent_config_delivery::{
    ANTIGRAVITY_RULE_FLAG, LEDGER_KIND_EXPERIMENT_FLAG, LEDGER_KIND_READ_INJECTION,
    PROXY_DELIVERY_EVENT_ID, ProxyDeliverySpec, ReadTrigger,
};
use ah_domain_types::monitor_bootstrap::SYNTHESIZED_TURN_LEDGER_FILE;
use ah_rest_api_contract::types::SessionLogLevel;
use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::monitor_bootstrap::{
    LEDGER_ORIGIN, LEDGER_SCHEMA, RequestHeaders, SynthesizedTurnLedger,
};
use crate::read_injection::{EditRecord, ReadInjectionPlan, ReadLatch};

/// The hosts that serve Antigravity CLI's Cloud Code calls, `listExperiments`
/// among them (agy 1.5.18; `crate::mitm`'s backend support endpoints).
pub const CLOUD_CODE_HOSTS: &[&str] = &[
    "cloudcode-pa.googleapis.com",
    "daily-cloudcode-pa.googleapis.com",
    "businessaicode.googleapis.com",
];

/// The path of the call whose answer carries agy's experiment flags.
pub const LIST_EXPERIMENTS_PATH: &str = "/v1internal:listExperiments";

/// The path of agy's model request.
pub const STREAM_GENERATE_CONTENT_PATH: &str = "/v1internal:streamGenerateContent";

/// The most a `listExperiments` answer is decoded to. Google's answer held
/// 101 experiment ids and 784 flags on 2026-12-12; this is far above it.
const MAX_DECODED_ANSWER_BYTES: usize = 16 * 1024 * 1024;

/// How long one session event may take to reach the task manager socket.
const EVENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Why the flag is turned on, for the warning event: what may not load.
const MAY_NOT_LOAD: &str = "AGENTS.md and rules may not load";

/// The path of a request target: an absolute-form target's path, or the
/// origin-form target up to its query.
fn target_path(target: &str) -> &str {
    let path = match target.find("://") {
        Some(scheme_end) => {
            let rest = &target[scheme_end + 3..];
            rest.find('/').map_or("/", |slash| &rest[slash..])
        }
        None => target,
    };
    path.split('?').next().unwrap_or(path)
}

fn is_cloud_code_post(host: &str, method: &str) -> bool {
    method.eq_ignore_ascii_case("POST")
        && CLOUD_CODE_HOSTS.iter().any(|known| host.eq_ignore_ascii_case(known))
}

/// Whether a request is agy's `listExperiments` call on a Cloud Code host.
pub fn is_list_experiments(host: &str, method: &str, target: &str) -> bool {
    is_cloud_code_post(host, method) && target_path(target) == LIST_EXPERIMENTS_PATH
}

/// Whether a request is agy's model request on a Cloud Code host.
pub fn is_stream_generate_content(host: &str, method: &str, target: &str) -> bool {
    is_cloud_code_post(host, method) && target_path(target) == STREAM_GENERATE_CONTENT_PATH
}

// ---------------------------------------------------------------------------
// The edit
// ---------------------------------------------------------------------------

/// What one `listExperiments` answer showed about the flag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlagOutcome {
    /// The flag was `false`: the agent is sent `true`.
    TurnedOnWasFalse,
    /// The flag was absent: the agent is sent it appended, `true`.
    TurnedOnWasAbsent,
    /// Google's answer already turns it on: relayed byte for byte.
    AlreadyOn,
    /// Not an answer the edit knows: relayed unchanged, and why.
    NotRecognised(String),
}

impl FlagOutcome {
    /// Whether the exchange was recognised (edited, or already on).
    pub fn recognised(&self) -> bool {
        !matches!(self, Self::NotRecognised(_))
    }

    /// The outcome as the session event and the ledger word it
    /// (Proxy-Delivery.md § "Antigravity CLI's experiment flag", Report).
    pub fn describe(&self) -> String {
        match self {
            Self::TurnedOnWasFalse => "turned on (was false)".to_string(),
            Self::TurnedOnWasAbsent => "turned on (was absent)".to_string(),
            Self::AlreadyOn => "already on, not edited".to_string(),
            Self::NotRecognised(why) => {
                format!("answer not recognised, relayed unchanged: {MAY_NOT_LOAD} ({why})")
            }
        }
    }
}

/// The edit of one answer: its outcome, and the body the agent is sent in
/// place of Google's when it was edited.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EditedAnswer {
    /// What the answer showed.
    pub outcome: FlagOutcome,
    /// The edited body, uncoded; `None`: the answer is relayed as it came.
    pub body: Option<Vec<u8>>,
    /// Google's answer, decoded from its content coding, when it was JSON.
    pub original: Option<Value>,
}

impl EditedAnswer {
    fn unchanged(outcome: FlagOutcome) -> Self {
        Self {
            outcome,
            body: None,
            original: None,
        }
    }
}

/// Turn [`ANTIGRAVITY_RULE_FLAG`] on in a `listExperiments` answer: `status`,
/// its `Content-Encoding` and its body as it came (module documentation).
/// A pure function: it changes nothing but the one flag, and decides from the
/// answer alone.
pub fn edit_answer(status: u16, content_encoding: Option<&str>, body: &[u8]) -> EditedAnswer {
    if !(200..300).contains(&status) {
        return EditedAnswer::unchanged(FlagOutcome::NotRecognised(format!(
            "the answer is HTTP {status}"
        )));
    }
    let Some(decoded) = crate::content_coding::decode_content_coding(
        content_encoding,
        body,
        MAX_DECODED_ANSWER_BYTES,
    ) else {
        return EditedAnswer::unchanged(FlagOutcome::NotRecognised(format!(
            "its content coding {content_encoding:?} does not decode"
        )));
    };
    let Ok(original) = serde_json::from_slice::<Value>(&decoded) else {
        return EditedAnswer::unchanged(FlagOutcome::NotRecognised(
            "the body is not JSON".to_string(),
        ));
    };
    let mut answer = original.clone();
    let outcome = match turn_flag_on(&mut answer) {
        Ok(outcome) => outcome,
        Err(why) => return EditedAnswer::unchanged(FlagOutcome::NotRecognised(why)),
    };
    let body = match outcome {
        FlagOutcome::TurnedOnWasFalse | FlagOutcome::TurnedOnWasAbsent => {
            match serde_json::to_vec(&answer) {
                Ok(body) => Some(body),
                Err(error) => {
                    return EditedAnswer::unchanged(FlagOutcome::NotRecognised(format!(
                        "the edited answer does not serialize: {error}"
                    )));
                }
            }
        }
        FlagOutcome::AlreadyOn | FlagOutcome::NotRecognised(_) => None,
    };
    EditedAnswer {
        outcome,
        body,
        original: Some(original),
    }
}

/// The value fields a protobuf `Flag` message may carry besides
/// `boolValue` (proto3 JSON, lowerCamelCase). An entry for the rule flag
/// with any of them is not a boolean flag.
const OTHER_VALUE_FIELDS: &[&str] = &[
    "intValue",
    "floatValue",
    "doubleValue",
    "stringValue",
    "int32ListValue",
    "stringListValue",
];

/// Turn the flag on in `answer`, in place: the outcome, or why the answer is
/// not of the known shape (an object with a `flags` array of objects that
/// each name a flag, the rule flag at most once and boolean).
fn turn_flag_on(answer: &mut Value) -> Result<FlagOutcome, String> {
    let flags = answer
        .as_object_mut()
        .ok_or_else(|| "the answer is not a JSON object".to_string())?
        .get_mut("flags")
        .ok_or_else(|| "the answer has no flags array".to_string())?
        .as_array_mut()
        .ok_or_else(|| "the answer's flags are not an array".to_string())?;
    let mut found = None;
    for (index, flag) in flags.iter().enumerate() {
        let name = flag
            .as_object()
            .and_then(|flag| flag.get("name"))
            .and_then(Value::as_str)
            .ok_or_else(|| format!("flag {index} is not an object with a name"))?;
        if name == ANTIGRAVITY_RULE_FLAG {
            if found.is_some() {
                return Err(format!(
                    "the answer names {ANTIGRAVITY_RULE_FLAG} more than once"
                ));
            }
            found = Some(index);
        }
    }
    let Some(index) = found else {
        flags.push(json!({ "name": ANTIGRAVITY_RULE_FLAG, "boolValue": true }));
        return Ok(FlagOutcome::TurnedOnWasAbsent);
    };
    let flag = flags[index].as_object_mut().expect("checked above to be an object");
    if let Some(other) = OTHER_VALUE_FIELDS.iter().find(|field| flag.contains_key(**field)) {
        return Err(format!(
            "{ANTIGRAVITY_RULE_FLAG} carries {other}, not a boolean"
        ));
    }
    match flag.get("boolValue") {
        Some(Value::Bool(true)) => Ok(FlagOutcome::AlreadyOn),
        // protobuf JSON leaves a `false` out: a flag with no value is off.
        Some(Value::Bool(false)) | None => {
            flag.insert("boolValue".to_string(), Value::Bool(true));
            Ok(FlagOutcome::TurnedOnWasFalse)
        }
        Some(other) => Err(format!(
            "{ANTIGRAVITY_RULE_FLAG}'s boolValue is {other}, not a boolean"
        )),
    }
}

// ---------------------------------------------------------------------------
// The session's stage
// ---------------------------------------------------------------------------

/// One session's proxy delivery: the spec, its ledger and its event channel.
#[derive(Debug)]
pub struct AgentConfigDelivery {
    spec: ProxyDeliverySpec,
    ledger: SynthesizedTurnLedger,
    /// A `listExperiments` exchange was recognised (edited or already on).
    recognised: AtomicBool,
    /// The session's first `streamGenerateContent` request has passed.
    generated: AtomicBool,
    events: EventChannel,
    /// The read injections in flight, per conversation and file
    /// ([`crate::read_injection::ReadLatch`]).
    read_latch: Arc<ReadLatch>,
    /// The keys of the read-injection events sent once (a conversation that
    /// does not declare the read tool, an injected read answered with an
    /// error), so a condition the history keeps repeating is reported once.
    reported: Mutex<HashSet<String>>,
}

/// How a read-injection session event bears on its value
/// (Proxy-Delivery.md § "Ledger, report and events": "It is `info` for an
/// injection and for a skip that leaves the value to a later trigger, and
/// `warn` when the value may not reach the agent in that conversation: a
/// missing read tool, a refused read, a ledger failure or a provider
/// refusal").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReadEventLevel {
    /// An injection, or a skip that leaves the value to a later trigger:
    /// `info`.
    Info,
    /// The value may not reach the agent in that conversation: `warn`.
    MayNotReach,
}

impl ReadEventLevel {
    /// The session log level the event is sent at.
    fn session_level(self) -> SessionLogLevel {
        match self {
            Self::Info => SessionLogLevel::Info,
            Self::MayNotReach => SessionLogLevel::Warn,
        }
    }
}

impl AgentConfigDelivery {
    /// The stage for `spec`, its ledger at the spec's path or, when it names
    /// none, in the capture directory `out_dir`. Refuses a spec that does not
    /// validate, and fails when the ledger cannot be opened: an edit that
    /// cannot be recorded is not made.
    pub fn new(mut spec: ProxyDeliverySpec, out_dir: &Path) -> Result<Self> {
        spec.validate()
            .map_err(anyhow::Error::msg)
            .context("invalid proxy delivery spec")?;
        let ledger_path = spec
            .ledger
            .get_or_insert_with(|| out_dir.join(SYNTHESIZED_TURN_LEDGER_FILE))
            .clone();
        let ledger = SynthesizedTurnLedger::open(&ledger_path)?;
        let events = EventChannel::new(spec.event_socket.clone(), spec.session_id.clone());
        let stage = Self {
            spec,
            ledger,
            recognised: AtomicBool::new(false),
            generated: AtomicBool::new(false),
            events,
            read_latch: Arc::new(ReadLatch::default()),
            reported: Mutex::new(HashSet::new()),
        };
        // A value whose trigger this proxy does not know (one a later
        // launcher added) is never injected: said once, at the start.
        if let Some(injection) = &stage.spec.read_injection {
            for value in injection.values.iter().filter(|v| v.trigger == ReadTrigger::Unknown) {
                stage.read_event(
                    ReadEventLevel::MayNotReach,
                    format!(
                        "{}: {} has {}: this proxy never injects its read",
                        value.key,
                        value.path.display(),
                        value.trigger.describe()
                    ),
                );
            }
        }
        Ok(stage)
    }

    /// The spec.
    pub fn spec(&self) -> &ProxyDeliverySpec {
        &self.spec
    }

    /// Where the ledger is.
    pub fn ledger_path(&self) -> &Path {
        self.ledger.path()
    }

    /// Whether the spec asks for the read injection.
    pub fn injects_reads(&self) -> bool {
        self.spec.read_injection.is_some()
    }

    /// The read injection planned for the response to one inference request
    /// (`method`, `target`, its `headers` and JSON body `payload`), or `None`
    /// when its response is relayed as the provider sends it
    /// ([`crate::read_injection::plan`]). The request is only read.
    pub fn plan_read_injection<H: RequestHeaders + ?Sized>(
        self: &Arc<Self>,
        method: &str,
        target: &str,
        headers: &H,
        payload: &Value,
    ) -> Option<ReadInjectionPlan> {
        crate::read_injection::plan(self, method, target, headers, payload)
    }

    /// The latch of the read injections in flight.
    pub(crate) fn read_latch(&self) -> &Arc<ReadLatch> {
        &self.read_latch
    }

    /// A read-injection session event: a `log` event with tool execution id
    /// [`PROXY_DELIVERY_EVENT_ID`] at `level`'s session log level
    /// (Proxy-Delivery.md § "Ledger, report and events": each injection,
    /// refusal, skip and failure).
    pub(crate) fn read_event(&self, level: ReadEventLevel, message: String) {
        self.event(level.session_level(), message);
    }

    /// [`Self::read_event`], once per `key` for the session.
    pub(crate) fn read_event_once(
        &self,
        key: String,
        level: ReadEventLevel,
        message: impl FnOnce() -> String,
    ) {
        let first = self.reported.lock().unwrap_or_else(|poison| poison.into_inner()).insert(key);
        if first {
            self.read_event(level, message());
        }
    }

    /// Record one read injection in the ledger before its bytes are
    /// released (`kind: read-injection`, the bootstrap's
    /// `agent-harbor.synthesized-turn.v1` format): the delivered bytes and
    /// their SHA-256, the provider's original response, the withheld text
    /// and calls, and each injected call's id, tool and path. `Err` (why)
    /// when it cannot be written, and then nothing is injected. The bytes
    /// are the agent-facing ones before secret rehydration, so the ledger
    /// never holds a secret the proxy restored for the agent.
    pub(crate) fn record_read_injection(
        &self,
        conversation: &str,
        record: &EditRecord<'_>,
    ) -> Result<(), String> {
        let entry = json!({
            "schema": LEDGER_SCHEMA,
            "ts": chrono::Utc::now().to_rfc3339(),
            "kind": LEDGER_KIND_READ_INJECTION,
            "origin": LEDGER_ORIGIN,
            "session_id": self.spec.session_id,
            "conversation": conversation,
            "wire": record.wire.as_str(),
            "streaming": record.streaming,
            "calls": record.calls.iter().map(|call| call.ledger_entry()).collect::<Vec<_>>(),
            "withheld": {
                "text": record.withheld_text,
                "calls": record.withheld_calls,
            },
            "provider_original": String::from_utf8_lossy(record.provider_original),
            "delivered_sha256": hex::encode(Sha256::digest(record.delivered)),
            "delivered": String::from_utf8_lossy(record.delivered),
        });
        self.ledger.append(&entry).map_err(|error| format!("{error:#}"))
    }

    /// Whether this session's `listExperiments` answers are this stage's to
    /// edit: the spec asks for the flag and the request is the call.
    pub fn edits(&self, host: &str, method: &str, target: &str) -> bool {
        self.spec.experiment_flag.is_some() && is_list_experiments(host, method, target)
    }

    /// Observe one request the agent sent, before it is forwarded (it is
    /// never changed): the session's first `streamGenerateContent` request
    /// with no recognised `listExperiments` exchange before it gets the
    /// warning event.
    pub fn observe_request(&self, host: &str, method: &str, target: &str) {
        let Some(edit) = &self.spec.experiment_flag else {
            return;
        };
        if !is_stream_generate_content(host, method, target)
            || self.generated.swap(true, Ordering::SeqCst)
            || self.recognised.load(Ordering::SeqCst)
        {
            return;
        }
        self.event(
            SessionLogLevel::Warn,
            format!(
                "{ANTIGRAVITY_RULE_FLAG}: the first streamGenerateContent request passed with no \
                 recognised listExperiments exchange, so the flag was not turned on and \
                 {MAY_NOT_LOAD} ({})",
                edit.values.join(", ")
            ),
        );
    }

    /// The body the agent is sent for a `listExperiments` answer of `host`
    /// (`status`, `content_encoding`, Google's `body` as it came): `Some` an
    /// edited, uncoded body, or `None` to relay the answer unchanged. Records
    /// the edit before returning it and sends the call's session event.
    pub fn relay_answer(
        &self,
        host: &str,
        status: u16,
        content_encoding: Option<&str>,
        body: &[u8],
    ) -> Option<Vec<u8>> {
        let edited = edit_answer(status, content_encoding, body);
        self.deliver(host, status, content_encoding, edited)
    }

    /// A `listExperiments` answer the proxy could not read whole (`why`):
    /// relayed unchanged, its event sent.
    pub fn relay_unread_answer(&self, host: &str, why: &str) {
        self.deliver(
            host,
            0,
            None,
            EditedAnswer::unchanged(FlagOutcome::NotRecognised(why.to_string())),
        );
    }

    fn deliver(
        &self,
        host: &str,
        status: u16,
        content_encoding: Option<&str>,
        edited: EditedAnswer,
    ) -> Option<Vec<u8>> {
        let EditedAnswer {
            outcome,
            body,
            original,
        } = edited;
        if outcome.recognised() {
            self.recognised.store(true, Ordering::SeqCst);
        }
        let Some(body) = body else {
            self.event(
                if outcome.recognised() {
                    SessionLogLevel::Info
                } else {
                    SessionLogLevel::Warn
                },
                listexperiments_event(host, &outcome),
            );
            return None;
        };
        let record = json!({
            "schema": LEDGER_SCHEMA,
            "ts": chrono::Utc::now().to_rfc3339(),
            "kind": LEDGER_KIND_EXPERIMENT_FLAG,
            "origin": LEDGER_ORIGIN,
            "session_id": self.spec.session_id,
            "host": host,
            "path": LIST_EXPERIMENTS_PATH,
            "flag": ANTIGRAVITY_RULE_FLAG,
            "outcome": outcome.describe(),
            "values": self.spec.experiment_flag.as_ref().map(|edit| &edit.values),
            "provider_original": {
                "status": status,
                "content_encoding": content_encoding,
                "body": original,
            },
            "delivered_sha256": hex::encode(Sha256::digest(&body)),
            "delivered": String::from_utf8_lossy(&body),
        });
        if let Err(error) = self.ledger.append(&record) {
            // An edit the ledger cannot record is never delivered.
            self.event(
                SessionLogLevel::Warn,
                format!(
                    "{ANTIGRAVITY_RULE_FLAG} in listExperiments ({host}): not edited, relayed \
                     unchanged, because the edit could not be recorded: {error:#}; \
                     {MAY_NOT_LOAD}"
                ),
            );
            return None;
        }
        self.event(SessionLogLevel::Info, listexperiments_event(host, &outcome));
        Some(body)
    }

    fn event(&self, level: SessionLogLevel, message: String) {
        match level {
            SessionLogLevel::Warn | SessionLogLevel::Error => tracing::warn!(
                component = "llm-api-proxy",
                operation = "agent_config_delivery",
                session_id = %self.spec.session_id,
                "{message}"
            ),
            _ => tracing::info!(
                component = "llm-api-proxy",
                operation = "agent_config_delivery",
                session_id = %self.spec.session_id,
                "{message}"
            ),
        }
        self.events.send(level, message);
    }
}

/// The session event of one `listExperiments` answer.
pub fn listexperiments_event(host: &str, outcome: &FlagOutcome) -> String {
    format!(
        "{ANTIGRAVITY_RULE_FLAG} in listExperiments ({host}): {}",
        outcome.describe()
    )
}

// ---------------------------------------------------------------------------
// Session events
// ---------------------------------------------------------------------------

type QueuedEvent = (SessionLogLevel, String);

/// The session's events, sent in order by one task over the task manager
/// socket. Without a socket they are only logged.
#[derive(Debug)]
struct EventChannel {
    socket: Option<PathBuf>,
    session_id: String,
    queue: OnceLock<Option<tokio::sync::mpsc::UnboundedSender<QueuedEvent>>>,
}

impl EventChannel {
    fn new(socket: Option<PathBuf>, session_id: String) -> Self {
        Self {
            socket,
            session_id,
            queue: OnceLock::new(),
        }
    }

    fn send(&self, level: SessionLogLevel, message: String) {
        let queue = self.queue.get_or_init(|| {
            let socket = self.socket.clone()?;
            // The sender task needs the runtime the proxy serves on; outside
            // one (a unit test of the edit) the event is only logged.
            let runtime = tokio::runtime::Handle::try_current().ok()?;
            let (sender, mut receiver) = tokio::sync::mpsc::unbounded_channel::<QueuedEvent>();
            let session_id = self.session_id.clone();
            runtime.spawn(async move {
                while let Some((level, message)) = receiver.recv().await {
                    if let Err(error) = send_session_log(&socket, &session_id, level, message).await
                    {
                        tracing::warn!(
                            component = "llm-api-proxy",
                            operation = "agent_config_delivery",
                            socket = %socket.display(),
                            %session_id,
                            "could not send a proxy-delivery session event: {error:#}"
                        );
                    }
                }
            });
            Some(sender)
        });
        if let Some(queue) = queue {
            let _ = queue.send((level, message));
        }
    }
}

/// Send one `log` session event with tool execution id
/// [`PROXY_DELIVERY_EVENT_ID`] over the task manager socket at `socket`: an
/// event producer's registration for `session_id`, then the event, each write
/// bounded by [`EVENT_WRITE_TIMEOUT`].
pub async fn send_session_log(
    socket: &Path,
    session_id: &str,
    level: SessionLogLevel,
    message: String,
) -> Result<()> {
    use ah_core::task_manager_wire::{
        RUNNER_PROTOCOL_VERSION_CURRENT, RegisterRunnerPayload, TaskManagerMessage,
    };
    use ah_rest_api_contract::types::SessionEvent;

    let mut stream = tokio::time::timeout(EVENT_WRITE_TIMEOUT, ah_ipc::connect(socket))
        .await
        .context("connecting to the task manager socket timed out")?
        .with_context(|| format!("connecting to the task manager socket {}", socket.display()))?;
    let register = TaskManagerMessage::RegisterRunner(RegisterRunnerPayload {
        session_id: session_id.as_bytes().to_vec(),
        runner_protocol_version: RUNNER_PROTOCOL_VERSION_CURRENT,
        last_event_seq: 0,
    });
    tokio::time::timeout(EVENT_WRITE_TIMEOUT, register.write_to(&mut stream))
        .await
        .context("registering on the task manager socket timed out")?
        .context("registering on the task manager socket")?;
    let event = TaskManagerMessage::SessionEvent(SessionEvent::log(
        level,
        message,
        Some(PROXY_DELIVERY_EVENT_ID.to_string()),
        chrono::Utc::now().timestamp_millis() as u64,
    ));
    tokio::time::timeout(EVENT_WRITE_TIMEOUT, event.write_to(&mut stream))
        .await
        .context("sending the session event timed out")?
        .context("sending the session event")?;
    Ok(())
}

#[cfg(test)]
#[path = "agent_config_delivery_tests.rs"]
mod tests;
