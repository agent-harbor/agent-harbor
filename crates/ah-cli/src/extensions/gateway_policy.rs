// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Connector Tool Gateway's copy of its session's effective capability
//! policy, and its call log (`specs/Department-SaaS-Connectors.md` § "What
//! each effect does to a connector call", "How the gateway learns the
//! effects" and "Where a read run inside the session is recorded";
//! `specs/Interactive-Login-Requests.md` APR-AREQ11).
//!
//! # The copy
//!
//! The server's own resolution decides every call it holds; the gateway's
//! copy decides only the reads that run inside the session: a `read_only`
//! tool is forwarded to the session's connector server only when the copy
//! gives its `(capability, read_only)` operation the effect `unattended`.
//! The copy is keyed by tool capability and tier
//! (`specs/Department-SaaS-Connectors.md` § "Capability sets", "Each
//! operation's capability"): the capability of a call is its tool's tool
//! capability, which the server's effective policy lists one row per tier.
//! For a write-gated tool the copy only refuses early: when it makes the
//! tool capability of the rule's own capability, in the `write_gated` tier,
//! `denied`, the gateway
//! refuses the call without sending it to the server, which would refuse it
//! too.
//! [`PolicyCache`] keeps that copy:
//!
//! - it is read from `GET /api/v1/sessions/{id}/capability-policy` (through
//!   [`PolicySource`], the gateway's client of the server) the first time a
//!   decision needs it, which [`super::gateway::GatewayArgs::run`] makes at
//!   start;
//! - it is read again before the next decision once a server answer carried a
//!   newer revision ([`PolicyCache::note_revision`]: `policy_revision` in the
//!   answer of `POST /api/v1/proposals`, and in the `errors` of its `403`
//!   `capability-denied`, APR-AREQ11), and once it is
//!   [`POLICY_MAX_AGE`] old, so no decision uses a copy read more than 30
//!   seconds earlier;
//! - **it fails closed.** A read that fails discards the copy the gateway had
//!   (it is either too old or known to be outdated). Without a copy no
//!   read-tier call is forwarded: nothing runs as `unattended` on an effect
//!   the gateway does not hold. The next decision tries the read again.
//!
//! A gateway launched **without a session id** has no copy and reads none. It
//! keeps the behaviour from before the policy layer: its read-tier calls are
//! forwarded, and recorded with no session and no policy revision (whether
//! it should be refused instead is an open question of the section).
//!
//! The clock is injectable ([`GatewayClock`]) so the 30-second rule is tested
//! without waiting.
//!
//! # The call log
//!
//! Every forwarded read is recorded once, when its outcome is known
//! ([`CallLog`]): one JSON Lines record with exactly the fields the section
//! lists, and the same record at the `ah_audit` tracing target. It holds no
//! argument, result or credential.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use ah_rest_api_contract::{Effect, EffectSource, SessionEffectivePolicy};
use serde::Serialize;
use serde_json::Value;

/// The longest a copy decides before it is read again
/// (`specs/Department-SaaS-Connectors.md` § "How the gateway learns the
/// effects": "at most 30 seconds after its last read").
pub const POLICY_MAX_AGE: Duration = Duration::from_secs(30);

/// The tier token of a read-tier operation in the effective policy.
pub const READ_ONLY_TIER: &str = "read_only";

/// The tier token of a write-gated operation in the effective policy.
pub const WRITE_GATED_TIER: &str = "write_gated";

/// The call log's file name in the session's state directory.
pub const CALL_LOG_FILE: &str = "connector-calls.jsonl";

/// Where the gateway reads its session's effective policy: the client it
/// also holds proposals through.
pub trait PolicySource {
    /// `GET /api/v1/sessions/{session_id}/capability-policy`.
    fn effective_policy(
        &self,
        session_id: &str,
    ) -> impl std::future::Future<Output = Result<SessionEffectivePolicy, String>> + Send;
}

/// The gateway's clock: a monotonic one for the copy's age, and the wall
/// clock for a call-log record's time.
pub trait GatewayClock: Send + Sync {
    /// Now, for measuring the copy's age.
    fn now(&self) -> Instant;
    /// Now, as recorded in the call log.
    fn wall(&self) -> chrono::DateTime<chrono::Utc>;
}

/// The system clock.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl GatewayClock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn wall(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now()
    }
}

/// One operation's effect in the copy, with the key that decided it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CopiedEffect {
    /// The effect in the `session` context.
    pub effect: Effect,
    /// The key that decided it, as a person reads it in the policy
    /// (`ledger.read`, `tier:read_only (preset standard)`).
    pub key: String,
}

/// The gateway's copy of its session's effective policy: the effect of each
/// connector operation `(capability, tier)` and the revision it was read at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyCopy {
    revision: u64,
    effects: BTreeMap<(String, String), CopiedEffect>,
}

/// The key that decided an effect, named the way the policy names it.
fn deciding_key(source: &EffectSource) -> String {
    match source {
        EffectSource::Entry { key } => key.clone(),
        EffectSource::Preset { preset, key } => format!("{key} (preset {})", preset.as_str()),
        EffectSource::Default => "no entry (the final rule: approval)".to_string(),
        EffectSource::Refines { capability, from } => {
            format!(
                "{} (of the refined capability {capability})",
                deciding_key(from)
            )
        }
        EffectSource::SessionDeny { by } => format!("a deny of this session ({by})"),
        EffectSource::Cap { layer, key } => format!("{key} ({layer} cap)"),
    }
}

impl PolicyCopy {
    /// The copy of `policy`: its connector operations (those with a tier).
    pub fn from_effective(policy: &SessionEffectivePolicy) -> Self {
        let effects = policy
            .operations
            .iter()
            .filter_map(|op| {
                let tier = op.tier.clone()?;
                Some((
                    (op.capability.clone(), tier),
                    CopiedEffect {
                        effect: op.effect,
                        key: deciding_key(&op.source),
                    },
                ))
            })
            .collect();
        Self {
            revision: policy.revision,
            effects,
        }
    }

    /// The policy revision this copy was read at.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The effect of `capability` in `tier`, if the copy names one.
    pub fn effect(&self, capability: &str, tier: &str) -> Option<&CopiedEffect> {
        self.effects.get(&(capability.to_string(), tier.to_string()))
    }
}

#[derive(Default)]
struct CacheState {
    /// The copy and when it was read.
    copy: Option<(Arc<PolicyCopy>, Instant)>,
    /// The newest revision a server answer carried since the copy was read.
    newer: Option<u64>,
}

/// The gateway's copy of its session's effective policy and when to read it
/// again (module docs).
pub struct PolicyCache {
    session: Option<String>,
    clock: Arc<dyn GatewayClock>,
    state: Mutex<CacheState>,
    /// Serializes reads, so concurrent decisions read the policy once.
    reading: tokio::sync::Mutex<()>,
}

impl PolicyCache {
    /// A cache for session `session` (none, or a blank id: no copy ever).
    pub fn new(session: Option<String>, clock: Arc<dyn GatewayClock>) -> Self {
        Self {
            session: session.filter(|id| !id.trim().is_empty()),
            clock,
            state: Mutex::new(CacheState::default()),
            reading: tokio::sync::Mutex::new(()),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, CacheState> {
        // A poisoned lock only means a panic elsewhere; the state is valid.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The clock the cache measures with.
    pub fn clock(&self) -> &Arc<dyn GatewayClock> {
        &self.clock
    }

    /// A server answer carried the policy revision `revision`: when it is
    /// newer than the copy's, the copy is read again before the next
    /// decision.
    pub fn note_revision(&self, revision: u64) {
        let mut state = self.state();
        let newer = state.copy.as_ref().is_none_or(|(copy, _)| revision > copy.revision);
        if newer {
            state.newer = Some(state.newer.map_or(revision, |seen| seen.max(revision)));
        }
    }

    /// The copy, when it may still decide: read less than
    /// [`POLICY_MAX_AGE`] ago, and no server answer since carried a newer
    /// revision.
    fn usable(&self) -> Option<Arc<PolicyCopy>> {
        let state = self.state();
        let (copy, read_at) = state.copy.as_ref()?;
        let fresh = self.clock.now().saturating_duration_since(*read_at) < POLICY_MAX_AGE;
        let current = state.newer.is_none_or(|newer| newer <= copy.revision);
        (fresh && current).then(|| Arc::clone(copy))
    }

    /// The last copy read, whatever its age: what `tools/list` hides by. A
    /// decision never uses it without [`Self::fresh`].
    pub fn last(&self) -> Option<Arc<PolicyCopy>> {
        self.state().copy.as_ref().map(|(copy, _)| Arc::clone(copy))
    }

    /// A copy that may decide now, reading the policy from `source` when the
    /// one held may not. `Err` says why there is none: no session, or the
    /// read failed (the copy held is then discarded, so the gateway fails
    /// closed until a read succeeds).
    pub async fn fresh(&self, source: &impl PolicySource) -> Result<Arc<PolicyCopy>, String> {
        let Some(session) = self.session.as_deref() else {
            return Err(
                "this gateway runs without an Agent Harbor session (--session), so it \
                 holds no copy of a session's capability policy"
                    .to_string(),
            );
        };
        if let Some(copy) = self.usable() {
            return Ok(copy);
        }
        let _reading = self.reading.lock().await;
        // Another decision may have read it while this one waited.
        if let Some(copy) = self.usable() {
            return Ok(copy);
        }
        // The copy's age counts from when the read was sent, not answered: the
        // server's state it reflects may be that old.
        let sent_at = self.clock.now();
        match source.effective_policy(session).await {
            Ok(policy) => {
                let copy = Arc::new(PolicyCopy::from_effective(&policy));
                let mut state = self.state();
                state.copy = Some((Arc::clone(&copy), sent_at));
                // A revision a server answer carried while this read was in
                // flight, and that the read does not reach, still outdates the
                // copy: keep it, so the next decision reads again.
                state.newer = state.newer.filter(|newer| *newer > copy.revision);
                Ok(copy)
            }
            Err(why) => {
                // Fail closed: the copy held is too old or known to be
                // outdated, and nothing is forwarded as `unattended` without
                // one.
                let mut state = self.state();
                state.copy = None;
                state.newer = None;
                drop(state);
                tracing::warn!(
                    session = %session,
                    error = %why,
                    "the session's capability policy could not be read; no read-tier connector \
                     call is forwarded until it can"
                );
                Err(format!(
                    "the session's capability policy could not be read ({why})"
                ))
            }
        }
    }
}

/// How a forwarded call ended (`specs/Department-SaaS-Connectors.md` §
/// "Where a read run inside the session is recorded").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CallOutcome {
    /// The connector answered with a tool result that is not an error.
    Ok,
    /// The connector answered with a tool result flagged `isError`, or with
    /// a JSON-RPC error: it received the call and refused or failed it.
    ToolError,
    /// No answer reached the gateway: the connector's server exited, or the
    /// line could not be sent or read.
    TransportError,
}

/// One call-log record, exactly the section's fields: no argument, result or
/// credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CallRecord {
    /// The session; `null` for a gateway launched without a session id
    /// (which forwards its read-tier calls as before the policy layer).
    pub session: Option<String>,
    /// The connector Extension.
    pub extension: String,
    /// The tool.
    pub tool: String,
    /// Its tool capability: the capability its entry names, with the
    /// connector's and the tool's segments.
    pub capability: String,
    /// The tier (`read_only`).
    pub tier: String,
    /// The context (`session`).
    pub context: String,
    /// The effect that let it run (`unattended`).
    pub effect: String,
    /// The policy revision of the copy that decided; `null` when no copy
    /// decided (a gateway without a session id holds none).
    pub policy_revision: Option<u64>,
    /// When the outcome was known (RFC 3339, UTC).
    pub time: String,
    /// How the call ended.
    pub outcome: CallOutcome,
}

/// A forwarded call waiting for its answer: its record without the time and
/// the outcome.
struct PendingCall {
    /// The request's id, matched with an answer's by JSON value.
    id: Value,
    record: CallRecord,
}

/// The gateway's call log: where each forwarded read is recorded once its
/// outcome is known.
pub struct CallLog {
    path: Option<PathBuf>,
    clock: Arc<dyn GatewayClock>,
    pending: Mutex<Vec<PendingCall>>,
    /// Serializes appends, so two records never interleave in the file.
    write: Mutex<()>,
}

impl CallLog {
    /// A log appending to `path` (none: the `ah_audit` target only).
    pub fn new(path: Option<PathBuf>, clock: Arc<dyn GatewayClock>) -> Self {
        Self {
            path,
            clock,
            pending: Mutex::new(Vec::new()),
            write: Mutex::new(()),
        }
    }

    /// The file the log appends to.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn pending(&self) -> std::sync::MutexGuard<'_, Vec<PendingCall>> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The call with the request id `id` was forwarded under `record` (its
    /// time and outcome are filled in when it ends).
    pub fn forwarded(&self, id: Value, record: CallRecord) {
        self.pending().push(PendingCall { id, record });
    }

    /// Whether a forwarded call still waits for its answer.
    pub fn has_pending(&self) -> bool {
        !self.pending().is_empty()
    }

    /// The connector answered the request with the id `id` with `message`:
    /// record the forwarded call it ends, if one waits. Ids are compared as
    /// JSON values (`Value`'s equality: an object's members in any order, `1`
    /// and `"1"` two ids, a fractional number like `1.5` exactly), not by
    /// their text, which `serde_json`'s `preserve_order` (enabled in this
    /// build) leaves in the order each side wrote it
    /// (<https://www.jsonrpc.org/specification#response_object>).
    pub fn answered(&self, id: &Value, message: &Value) {
        let found = {
            let mut pending = self.pending();
            pending.iter().position(|call| call.id == *id).map(|at| pending.remove(at))
        };
        if let Some(call) = found {
            self.record(call.record, outcome_of(message));
        }
    }

    /// The proxy ended (or failed to send): every call still waiting ends
    /// with a transport error.
    pub fn finish(&self) {
        let calls: Vec<PendingCall> = std::mem::take(&mut *self.pending());
        for call in calls {
            self.record(call.record, CallOutcome::TransportError);
        }
    }

    fn record(&self, mut record: CallRecord, outcome: CallOutcome) {
        record.time = self.clock.wall().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        record.outcome = outcome;
        tracing::info!(
            target: "ah_audit",
            event = "connector_read_forwarded",
            session = record.session.as_deref().unwrap_or("-"),
            extension = %record.extension,
            tool = %record.tool,
            capability = %record.capability,
            tier = %record.tier,
            context = %record.context,
            effect = %record.effect,
            policy_revision = ?record.policy_revision,
            time = %record.time,
            outcome = ?record.outcome,
            "a read-tier connector call ran inside the session"
        );
        let Some(path) = &self.path else {
            return;
        };
        let line = match serde_json::to_string(&record) {
            Ok(line) => line,
            Err(error) => {
                tracing::warn!(error = %error, "a call-log record could not be encoded");
                return;
            }
        };
        let _write = self.write.lock().unwrap_or_else(PoisonError::into_inner);
        if let Err(error) = append_line(path, &line) {
            // The record still went to the `ah_audit` target above.
            tracing::warn!(
                path = %path.display(),
                error = %error,
                "the connector call log could not be appended to"
            );
        }
    }
}

/// The outcome a connector's answer `message` reports.
fn outcome_of(message: &Value) -> CallOutcome {
    if message.get("error").is_some() {
        return CallOutcome::ToolError;
    }
    match message.get("result") {
        Some(result) if result.get("isError").and_then(Value::as_bool) == Some(true) => {
            CallOutcome::ToolError
        }
        Some(_) => CallOutcome::Ok,
        None => CallOutcome::TransportError,
    }
}

fn append_line(path: &Path, line: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

/// The session's state directory for the gateway's call log when the launch
/// names none: `<Agent Harbor state root>/connector-gateway/<session>`, the
/// session id made safe as one path component.
pub fn default_state_dir(state_root: &Path, session: &str) -> PathBuf {
    let safe: String = session
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    state_root.join("connector-gateway").join(safe)
}

#[cfg(test)]
mod tests {
    //! Unit tests of the copy and the call log. The policy source here is a
    //! fake ([`RacingSource`]): the claim under test is how the cache orders a
    //! revision a server answer carries against a read already in flight,
    //! which needs that answer to arrive at a chosen point inside the read.
    //! The gateway's tests (`gateway.rs`) and the end-to-end test against a
    //! real server (`tests/connector_gateway_cli.rs`) cover the rest.
    use super::*;

    /// A policy source answering revision `answers`, after a server answer
    /// carrying revision `noted` reached the cache while the read was in
    /// flight.
    struct RacingSource {
        cache: Arc<PolicyCache>,
        answers: u64,
        noted: u64,
        reads: Mutex<u32>,
    }

    impl PolicySource for RacingSource {
        async fn effective_policy(
            &self,
            session_id: &str,
        ) -> Result<SessionEffectivePolicy, String> {
            *self.reads.lock().unwrap() += 1;
            self.cache.note_revision(self.noted);
            Ok(SessionEffectivePolicy {
                session_id: session_id.to_string(),
                workspace: None,
                inherited: false,
                revision: self.answers,
                preset: ah_rest_api_contract::Preset::Standard,
                operations: Vec::new(),
                warnings: Vec::new(),
            })
        }
    }

    /// A newer revision noted while a read is in flight, which that read does
    /// not reach, outdates the copy it returns: the next decision reads
    /// again. One the read reaches does not.
    #[tokio::test]
    async fn a_newer_revision_noted_during_a_read_outlives_it() {
        let cache = Arc::new(PolicyCache::new(
            Some("session-1".to_string()),
            Arc::new(SystemClock),
        ));
        let source = RacingSource {
            cache: Arc::clone(&cache),
            answers: 4,
            noted: 5,
            reads: Mutex::new(0),
        };
        assert_eq!(cache.fresh(&source).await.unwrap().revision(), 4);
        assert!(cache.usable().is_none(), "revision 5 outdates the copy");
        cache.fresh(&source).await.unwrap();
        assert_eq!(*source.reads.lock().unwrap(), 2);

        let other = Arc::new(PolicyCache::new(
            Some("session-1".to_string()),
            Arc::new(SystemClock),
        ));
        let caught_up = RacingSource {
            cache: Arc::clone(&other),
            answers: 5,
            noted: 5,
            reads: Mutex::new(0),
        };
        other.fresh(&caught_up).await.unwrap();
        assert!(other.usable().is_some(), "the read reached revision 5");
    }

    #[test]
    fn a_session_id_is_one_safe_path_component() {
        let root = Path::new("/state");
        assert_eq!(
            default_state_dir(root, "../../etc/x"),
            Path::new("/state/connector-gateway/______etc_x")
        );
        assert_eq!(
            default_state_dir(root, "session-7_a"),
            Path::new("/state/connector-gateway/session-7_a")
        );
    }

    #[test]
    fn an_answer_names_its_outcome() {
        assert_eq!(
            outcome_of(&serde_json::json!({ "result": { "content": [] } })),
            CallOutcome::Ok
        );
        assert_eq!(
            outcome_of(&serde_json::json!({ "result": { "isError": true } })),
            CallOutcome::ToolError
        );
        assert_eq!(
            outcome_of(&serde_json::json!({ "error": { "code": -32602 } })),
            CallOutcome::ToolError
        );
        assert_eq!(
            outcome_of(&serde_json::json!({ "id": 1 })),
            CallOutcome::TransportError
        );
    }
}
