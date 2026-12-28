// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The daemon's side of desktop input (GA7, DMI-AREQ1).
//!
//! `specs/Computer-Use/Computer-Use.md` § "Daemon-mediated desktop input
//! (DMI-AREQ1)" makes the daemon the process that holds the Accessibility and
//! Screen Recording grant, so it is the process that performs desktop input.
//! This module is the security boundary around that grant. A request reaches
//! [`DesktopService::handle`] only after the connection loop has read the
//! caller's kernel facts, and it is answered with the operation's result or a
//! refusal with a stable code ([`ah_core::desktop_input`]).
//!
//! The rules, in the order [`DesktopService::handle`] applies them:
//!
//! 1. [`classify`]: the caller is attested, owned by this user, and either
//!    the user's own unsandboxed client (signed like the daemon where that can
//!    be checked) or a sandboxed caller, which is an agent.
//! 2. The kill switch: `stop-all` revokes every capability and refuses input
//!    until `resume`. Only the user's own client may send either.
//! 3. An agent presents a capability minted for its session, which allows the
//!    verb and the application, has not expired, and was not revoked. The
//!    user is asked to consent once per session, and the answer is remembered
//!    for that session only.
//! 4. The per-session rate limit (a token bucket).
//! 5. The visible indicator: the first input after thirty seconds idle.
//! 6. The backend performs the action. Each request is audited, with the
//!    typed text recorded as its length only.
//!
//! The platform backend (the native macOS code) lives in the daemon crate and
//! implements [`DesktopBackend`]. [`FakeBackend`] is the test seam: it records
//! which process performed each action and returns scripted grants. Nothing
//! here calls an OS input API.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ah_core::desktop_input::{
    CAPABILITY_VERBS, CODE_BACKEND_UNAVAILABLE, CODE_BAD_REQUEST, CODE_GRANT_MISSING,
    CODE_INTERNAL, CODE_KILL_SWITCH, CODE_NOT_AUTHORIZED, CODE_RATE_LIMITED, DesktopClass,
    DesktopOp, DesktopOutput, Grant, GrantSnapshot, GrantState, RequestOutcome, capability_admits,
    grant_missing_message,
};
use ah_ipc::{CodeSignatureAttestation, PeerProcess, SandboxAttestation};
use async_trait::async_trait;
use sha2::{Digest as _, Sha256};

/// How long input must be idle before the next one raises the indicator.
pub const IDLE_BEFORE_INDICATOR: Duration = Duration::from_secs(30);

/// The longest a capability may live (a day, as the session capability of
/// Account Limits AL2c does).
pub const MAX_CAPABILITY_TTL: Duration = Duration::from_secs(24 * 60 * 60);

// ---------------------------------------------------------------------------
// The caller
// ---------------------------------------------------------------------------

/// What the kernel and the connection loop say about a caller. Built from a
/// [`PeerProcess`] by [`PeerFacts::of_peer`]; a test builds one directly where
/// the kernel cannot be asked for the case (another user's uid).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerFacts {
    /// The connection loop served this connection with an attested peer.
    pub attested: bool,
    /// The peer's user id, when the kernel reports one.
    pub uid: Option<u32>,
    /// This daemon's own effective uid.
    pub own_uid: u32,
    pub sandbox: SandboxAttestation,
    pub signature: CodeSignatureAttestation,
    pub pid: Option<i32>,
}

impl PeerFacts {
    /// The facts of a connection, read from the kernel.
    pub fn of_peer(peer: &PeerProcess, attested: bool) -> Self {
        Self {
            attested,
            uid: peer.uid(),
            own_uid: PeerProcess::effective_uid(),
            sandbox: peer.sandbox_attestation(),
            signature: peer.code_signature_attestation(),
            pid: peer.pid(),
        }
    }
}

/// Who a request is from, once [`classify`] has admitted it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caller {
    /// This user's own attested client, outside every sandbox. The user is the
    /// operator, so no consent and no capability.
    User,
    /// A sandboxed process, which is an agent. It needs a capability and
    /// consent.
    Agent,
}

impl Caller {
    /// The name the audit log uses.
    pub fn label(self) -> &'static str {
        match self {
            Caller::User => "user",
            Caller::Agent => "agent",
        }
    }
}

/// Why a request was refused: the stable code, the grant it concerns (for
/// `grant-missing`), and a message for the person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DesktopRefusal {
    pub code: &'static str,
    pub grant: Option<Grant>,
    pub message: String,
}

impl DesktopRefusal {
    pub(crate) fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            grant: None,
            message: message.into(),
        }
    }
}

/// Admit or refuse a caller from its kernel facts. The rules are stated in the
/// module documentation; the table of cases is in the authorization tests.
pub fn classify(facts: &PeerFacts) -> Result<Caller, DesktopRefusal> {
    if !facts.attested {
        return Err(DesktopRefusal::new(
            CODE_NOT_AUTHORIZED,
            "the connection is not attested as an Agent Harbor client",
        ));
    }
    match facts.uid {
        None => {
            return Err(DesktopRefusal::new(
                CODE_NOT_AUTHORIZED,
                "the peer's user is not known",
            ));
        }
        Some(uid) if uid != facts.own_uid => {
            return Err(DesktopRefusal::new(
                CODE_NOT_AUTHORIZED,
                format!("the peer runs as another user (uid {uid})"),
            ));
        }
        Some(_) => {}
    }
    match &facts.sandbox {
        // A sandboxed process is an agent. Its signature does not matter: it
        // is not the daemon's own client, and a capability is what admits it.
        SandboxAttestation::Sandboxed(_) => Ok(Caller::Agent),
        SandboxAttestation::Unknown(reason) => Err(DesktopRefusal::new(
            CODE_NOT_AUTHORIZED,
            format!("the caller could not be attested as unsandboxed: {reason}"),
        )),
        SandboxAttestation::Unsandboxed => match &facts.signature {
            CodeSignatureAttestation::SameSigner | CodeSignatureAttestation::NotApplicable => {
                Ok(Caller::User)
            }
            CodeSignatureAttestation::Mismatch(reason) => Err(DesktopRefusal::new(
                CODE_NOT_AUTHORIZED,
                format!(
                    "the caller is not an Agent Harbor binary signed like the daemon: {reason}"
                ),
            )),
            CodeSignatureAttestation::Unknown(reason) => Err(DesktopRefusal::new(
                CODE_NOT_AUTHORIZED,
                format!("the caller's code signature could not be checked: {reason}"),
            )),
        },
    }
}

// ---------------------------------------------------------------------------
// The backend
// ---------------------------------------------------------------------------

/// Why a backend could not perform an action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DesktopBackendError {
    /// A grant the action needs is not given to the daemon.
    MissingGrant(Grant),
    /// The backend is not usable here (no display, wrong platform).
    Unavailable(String),
    /// The action was attempted and failed.
    Failed(String),
}

/// The OS-facing half of desktop input. The daemon's native backend implements
/// it on macOS; [`FakeBackend`] implements it for tests. The service never
/// calls an OS API itself.
#[async_trait]
pub trait DesktopBackend: Send + Sync {
    /// The grants the daemon holds right now. Read on every call, never cached,
    /// so a grant revoked while the daemon runs is seen by the next request.
    fn grants(&self) -> GrantSnapshot;

    /// Raise the OS prompt for `grant` on the daemon's behalf (GA8). The OS
    /// attributes the grant to the daemon's identity, so this is the only place
    /// the prompt is raised. Implementations must not block on the user.
    fn request_grant(&self, grant: Grant) -> RequestOutcome;

    /// Perform one desktop verb and return its result: the line the CLI prints
    /// and, for the verbs that read, the data.
    async fn act(&self, op: &DesktopOp) -> Result<DesktopOutput, DesktopBackendError>;
}

/// Whether this daemon is the process a desktop request may be served by
/// (DMI-AREQ1 decision D6: the daemon launchd started). Consulted after the
/// caller is admitted and before the backend acts, and before a grant prompt.
/// `crate::launchd_start::LaunchdIdentity` is the macOS implementation; a
/// daemon without one (Linux, Windows, the test harness) serves as before.
pub trait LaunchIdentity: Send + Sync {
    /// `Ok` when this daemon may serve now; otherwise the refusal, the
    /// hand-over retry hint or the hand-over failure.
    fn ready(&self) -> Result<(), DesktopRefusal>;

    /// The standing refusal of a daemon that cannot hold the grants at all
    /// (`app-bundle-required`: it does not run the app bundle's daemon
    /// binary), for the grant status the health check reads. `None` when it
    /// can.
    fn app_bundle_required(&self) -> Option<DesktopRefusal> {
        None
    }
}

/// The grant a verb needs.
///
/// Capture reads pixels, which needs Screen Recording. Every other desktop verb
/// goes through the accessibility API or `CGEventPost`, which need
/// Accessibility.
fn grant_for(op: &DesktopOp) -> Grant {
    match op.class() {
        DesktopClass::Capture => Grant::ScreenRecording,
        DesktopClass::Observe | DesktopClass::Input | DesktopClass::KillSwitch => {
            Grant::Accessibility
        }
    }
}

/// The test seam: a backend with scripted grants that records what it
/// performed and by which process.
///
/// Justification (mock): the real input and capture APIs need a logged-in Mac,
/// a grant given to the daemon's identity and a display. None of those exists
/// on a hermetic CI runner, so the fake replaces the OS boundary and nothing
/// else. Everything above it (classification, consent, capability, rate limit,
/// audit, the wire) is the production code.
pub struct FakeBackend {
    accessibility: Mutex<GrantState>,
    screen_recording: Mutex<GrantState>,
    calls: Mutex<Vec<FakeCall>>,
    /// Every grant prompt request, with the process that asked for it.
    grant_requests: Mutex<Vec<FakeGrantRequest>>,
    /// The grants whose prompt, once raised, makes the grant given.
    granted_on_prompt: Mutex<HashSet<Grant>>,
    /// The grants already asked for; a second request is `os-suppressed`.
    asked: Mutex<HashSet<Grant>>,
    /// The data a verb answers with, keyed by the verb's name. A verb with no
    /// entry answers with its line and no data.
    outputs: Mutex<HashMap<&'static str, serde_json::Value>>,
}

/// One grant prompt request the fake received: the process that made it (the
/// daemon's own pid, which is the process the OS attributes the grant to).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeGrantRequest {
    pub caller_pid: u32,
    pub grant: Grant,
}

/// One action the fake performed: the process that performed it, and the verb.
#[derive(Clone, Debug, PartialEq)]
pub struct FakeCall {
    pub caller_pid: u32,
    pub op: DesktopOp,
}

impl FakeBackend {
    /// A backend whose grants are both given.
    pub fn granted() -> Arc<Self> {
        Self::with_grants(GrantState::Granted, GrantState::Granted)
    }

    /// A backend whose two grants are as given.
    pub fn with_grants(accessibility: GrantState, screen_recording: GrantState) -> Arc<Self> {
        Arc::new(Self {
            accessibility: Mutex::new(accessibility),
            screen_recording: Mutex::new(screen_recording),
            calls: Mutex::new(Vec::new()),
            grant_requests: Mutex::new(Vec::new()),
            granted_on_prompt: Mutex::new(HashSet::new()),
            asked: Mutex::new(HashSet::new()),
            outputs: Mutex::new(HashMap::new()),
        })
    }

    /// Make `grant` given once its prompt is raised, as the user answering the
    /// dialog would.
    pub fn grant_on_prompt(&self, grant: Grant) {
        lock(&self.granted_on_prompt).insert(grant);
    }

    /// The grant prompt requests made so far, in order.
    pub fn grant_requests(&self) -> Vec<FakeGrantRequest> {
        lock(&self.grant_requests).clone()
    }

    /// Script the data the verb named `verb` (its `DesktopOp::verb()` name)
    /// answers with, as the native backend's read would return it.
    pub fn set_output(&self, verb: &'static str, data: serde_json::Value) {
        lock(&self.outputs).insert(verb, data);
    }

    /// Change one grant, as a user revoking it while the daemon runs would.
    pub fn set_grant(&self, grant: Grant, state: GrantState) {
        match grant {
            Grant::Accessibility => *lock(&self.accessibility) = state,
            Grant::ScreenRecording => *lock(&self.screen_recording) = state,
        }
    }

    /// The actions performed so far, in order.
    pub fn calls(&self) -> Vec<FakeCall> {
        lock(&self.calls).clone()
    }

    fn state_of(&self, grant: Grant) -> GrantState {
        match grant {
            Grant::Accessibility => *lock(&self.accessibility),
            Grant::ScreenRecording => *lock(&self.screen_recording),
        }
    }
}

#[async_trait]
impl DesktopBackend for FakeBackend {
    fn grants(&self) -> GrantSnapshot {
        GrantSnapshot {
            accessibility: *lock(&self.accessibility),
            screen_recording: *lock(&self.screen_recording),
            holder: "fake-agent-harbor".to_string(),
            automating: false,
            app_bundle_required: None,
        }
    }

    fn request_grant(&self, grant: Grant) -> RequestOutcome {
        lock(&self.grant_requests).push(FakeGrantRequest {
            caller_pid: std::process::id(),
            grant,
        });
        if self.state_of(grant) == GrantState::Granted {
            return RequestOutcome::AlreadyGranted;
        }
        // A second request while the grant is still missing: the OS does not
        // show the dialog again.
        if !lock(&self.asked).insert(grant) {
            return RequestOutcome::OsSuppressed;
        }
        if lock(&self.granted_on_prompt).contains(&grant) {
            self.set_grant(grant, GrantState::Granted);
        }
        RequestOutcome::PromptRaised
    }

    async fn act(&self, op: &DesktopOp) -> Result<DesktopOutput, DesktopBackendError> {
        let grant = grant_for(op);
        let state = self.state_of(grant);
        if state != GrantState::Granted {
            return Err(DesktopBackendError::MissingGrant(grant));
        }
        lock(&self.calls).push(FakeCall {
            caller_pid: std::process::id(),
            op: op.clone(),
        });
        let message = fake_message(op);
        Ok(match lock(&self.outputs).get(op.verb()) {
            Some(data) => DesktopOutput::with_data(message, data.clone()),
            None => DesktopOutput::message(message),
        })
    }
}

/// The result line the fake and the native backend share, so the CLI prints
/// the same line on every backend. It names the verb and never the content it
/// read or typed.
pub fn fake_message(op: &DesktopOp) -> String {
    match op {
        DesktopOp::Click { x, y, button, .. } => format!("clicked {button} at ({x}, {y})"),
        DesktopOp::Type { text, .. } => {
            format!("typed {} character(s)", text.chars().count())
        }
        DesktopOp::Key { combo, .. } => format!("pressed {combo}"),
        DesktopOp::Scroll { x, y, delta_y, .. } => {
            format!("scrolled {delta_y} at ({x}, {y})")
        }
        DesktopOp::Drag { from, to, .. } => {
            format!(
                "dragged from ({}, {}) to ({}, {})",
                from.0, from.1, to.0, to.1
            )
        }
        DesktopOp::Action { action, .. } => format!("performed {action}"),
        DesktopOp::Focus { .. } => "focused the element".to_string(),
        DesktopOp::Tree { verb, .. } => {
            format!("read the accessibility tree for `{}`", verb.name())
        }
        DesktopOp::Windows { .. } => "listed windows".to_string(),
        DesktopOp::FocusWindow { window_id, .. } => format!("raised window {window_id}"),
        DesktopOp::ListApps => "listed running applications".to_string(),
        DesktopOp::Screenshot { .. } => "captured the screen".to_string(),
        DesktopOp::Record { duration_secs, .. } => {
            format!("recorded the screen for {duration_secs} s")
        }
        DesktopOp::Ocr { .. } => "read the screen with OCR".to_string(),
        DesktopOp::StopAll => "desktop automation stopped".to_string(),
        DesktopOp::Resume => "desktop automation resumed".to_string(),
    }
}

// ---------------------------------------------------------------------------
// Time, audit, consent, indicator
// ---------------------------------------------------------------------------

/// Wall time, as the service reads it. A test replaces it with [`ManualClock`]
/// to test the rate limit's refill and a capability's expiry without sleeping.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
}

/// The real clock.
#[derive(Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// A clock that moves only when a test says so.
pub struct ManualClock {
    now: Mutex<Instant>,
}

impl Default for ManualClock {
    fn default() -> Self {
        Self {
            now: Mutex::new(Instant::now()),
        }
    }
}

impl ManualClock {
    /// Move the clock forward by `by`.
    pub fn advance(&self, by: Duration) {
        *lock(&self.now) += by;
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }
}

/// One audit record. It names the session, the caller's class, the verb and
/// its application, the outcome and the refusal code. The typed text is never
/// here, only its length.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditEvent {
    pub session_id: String,
    /// `user`, `agent`, `unattested` or `refused` (a caller that could not be
    /// classified).
    pub caller: &'static str,
    pub verb: &'static str,
    pub app: Option<String>,
    /// `performed` or `refused`.
    pub outcome: &'static str,
    pub code: Option<&'static str>,
    pub text_len: Option<usize>,
    pub peer_pid: Option<i32>,
}

/// Where audit records go.
pub trait AuditSink: Send + Sync {
    fn record(&self, event: &AuditEvent);
}

/// The production sink: the `ah_audit` log target that the daemon already
/// writes its security events to.
#[derive(Default)]
pub struct TracingAudit;

impl AuditSink for TracingAudit {
    fn record(&self, event: &AuditEvent) {
        tracing::info!(
            target: "ah_audit",
            event = "desktop_input",
            session_id = %event.session_id,
            caller = event.caller,
            verb = event.verb,
            app = ?event.app,
            outcome = event.outcome,
            code = ?event.code,
            text_len = ?event.text_len,
            peer_pid = ?event.peer_pid,
            "desktop input request"
        );
    }
}

/// A sink that keeps every record, for a test to read.
#[derive(Default)]
pub struct RecordingAudit {
    events: Mutex<Vec<AuditEvent>>,
}

impl RecordingAudit {
    pub fn events(&self) -> Vec<AuditEvent> {
        lock(&self.events).clone()
    }
}

impl AuditSink for RecordingAudit {
    fn record(&self, event: &AuditEvent) {
        lock(&self.events).push(event.clone());
    }
}

/// What the user is asked before an agent's first input in a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsentRequest {
    pub session_id: String,
    /// The agent's label, from the capability's mint.
    pub agent: String,
    /// The applications the capability names (empty: any).
    pub apps: Vec<String>,
}

/// The native confirmation: Agent Harbor's own dialog, which an agent cannot
/// script. Returns whether the user approved.
pub trait ConsentPrompt: Send + Sync {
    fn ask(&self, request: &ConsentRequest) -> bool;
}

/// The production default until a native dialog exists: refuse. A user's own
/// client does not need consent, so only an agent's first input is affected.
#[derive(Default)]
pub struct DenyConsent;

impl ConsentPrompt for DenyConsent {
    fn ask(&self, request: &ConsentRequest) -> bool {
        tracing::warn!(
            target: "ah_audit",
            event = "desktop_consent_unavailable",
            session_id = %request.session_id,
            agent = %request.agent,
            "no native consent prompt is available; refusing an agent's desktop input"
        );
        false
    }
}

/// A prompt that answers a fixed way and records each question.
pub struct ScriptedConsent {
    answer: bool,
    requests: Mutex<Vec<ConsentRequest>>,
}

impl ScriptedConsent {
    /// Answer every question with `answer`.
    pub fn new(answer: bool) -> Self {
        Self {
            answer,
            requests: Mutex::new(Vec::new()),
        }
    }

    /// The questions asked, in order.
    pub fn requests(&self) -> Vec<ConsentRequest> {
        lock(&self.requests).clone()
    }
}

impl ConsentPrompt for ScriptedConsent {
    fn ask(&self, request: &ConsentRequest) -> bool {
        lock(&self.requests).push(request.clone());
        self.answer
    }
}

/// The visible indicator's events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IndicatorEvent {
    /// Input resumed after at least thirty seconds idle, in a session.
    InputAfterIdle { session_id: String, verb: String },
}

/// Where indicator events go (the tray, a notification).
pub trait IndicatorSink: Send + Sync {
    fn notify(&self, event: IndicatorEvent);
}

/// The production indicator: a log line at the `ah_audit` target until the
/// tray exists (GA7 gap).
#[derive(Default)]
pub struct TracingIndicator;

impl IndicatorSink for TracingIndicator {
    fn notify(&self, event: IndicatorEvent) {
        let IndicatorEvent::InputAfterIdle { session_id, verb } = event;
        tracing::info!(
            target: "ah_audit",
            event = "desktop_automation_active",
            session_id = %session_id,
            verb = %verb,
            "desktop automation is active"
        );
    }
}

/// An indicator that keeps its events, for a test to read.
#[derive(Default)]
pub struct RecordingIndicator {
    events: Mutex<Vec<IndicatorEvent>>,
}

impl RecordingIndicator {
    pub fn events(&self) -> Vec<IndicatorEvent> {
        lock(&self.events).clone()
    }
}

impl IndicatorSink for RecordingIndicator {
    fn notify(&self, event: IndicatorEvent) {
        lock(&self.events).push(event);
    }
}

// ---------------------------------------------------------------------------
// Rate limit
// ---------------------------------------------------------------------------

/// The per-session input budget: `burst` events at once, refilled at
/// `per_second`. The default is DMI-AREQ1's 20 events per second, burst 50.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RateLimit {
    pub per_second: f64,
    pub burst: f64,
}

impl Default for RateLimit {
    fn default() -> Self {
        Self {
            per_second: 20.0,
            burst: 50.0,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Bucket {
    tokens: f64,
    last: Instant,
}

impl Bucket {
    fn full(limit: RateLimit, now: Instant) -> Self {
        Self {
            tokens: limit.burst,
            last: now,
        }
    }

    /// Refill for the time passed, then take one event if one is left.
    fn take(&mut self, limit: RateLimit, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * limit.per_second).min(limit.burst);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Capabilities
// ---------------------------------------------------------------------------

/// A capability minted for a sandboxed caller: which session, which verbs and
/// applications, and when it ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CapabilitySpec {
    pub session_id: String,
    pub agent: String,
    /// `read`, `input`, or both.
    pub verbs: Vec<String>,
    /// Applications it may target; empty allows any.
    pub apps: Vec<String>,
    pub ttl: Duration,
}

#[derive(Clone, Debug)]
struct Capability {
    session_id: String,
    agent: String,
    verbs: Vec<String>,
    apps: Vec<String>,
    expires_at: Instant,
}

impl Capability {
    /// Whether this capability admits `op`: its class is one the verbs name
    /// (`capability_admits`), and its application scope, if any, names the
    /// application the operation targets.
    fn allows(&self, op: &DesktopOp) -> bool {
        let class_ok = capability_admits(&self.verbs, op.class());
        let app_ok = self.apps.is_empty()
            || op.app().is_some_and(|app| self.apps.iter().any(|allowed| allowed == app));
        class_ok && app_ok
    }
}

/// The digest a capability is stored under. The token itself is never kept.
fn digest(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

/// A fresh 256-bit capability token from the operating system.
fn new_token() -> String {
    use rand_core::{OsRng, RngCore as _};
    let mut bytes = [0u8; 32];
    OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

// ---------------------------------------------------------------------------
// The service
// ---------------------------------------------------------------------------

/// The collaborators of a [`DesktopService`]. Production uses
/// [`DesktopServiceOptions::production`]; a test replaces any of them.
pub struct DesktopServiceOptions {
    pub clock: Arc<dyn Clock>,
    pub audit: Arc<dyn AuditSink>,
    pub consent: Arc<dyn ConsentPrompt>,
    pub indicator: Arc<dyn IndicatorSink>,
    pub rate: RateLimit,
}

impl DesktopServiceOptions {
    /// The production collaborators: the system clock, the `ah_audit` log, a
    /// consent prompt that refuses until the native dialog exists, the log
    /// indicator and the DMI-AREQ1 rate limit.
    pub fn production() -> Self {
        Self {
            clock: Arc::new(SystemClock),
            audit: Arc::new(TracingAudit),
            consent: Arc::new(DenyConsent),
            indicator: Arc::new(TracingIndicator),
            rate: RateLimit::default(),
        }
    }
}

#[derive(Default)]
struct State {
    killed: bool,
    /// Keyed by the token's digest.
    capabilities: HashMap<String, Capability>,
    /// Sessions the user has approved for an agent's input.
    consented: HashSet<String>,
    buckets: HashMap<String, Bucket>,
    last_input: HashMap<String, Instant>,
}

/// The daemon's desktop input service: the backend, the state of the kill
/// switch, capabilities, consent and rate limits, and the audit trail.
pub struct DesktopService {
    backend: Arc<dyn DesktopBackend>,
    clock: Arc<dyn Clock>,
    audit: Arc<dyn AuditSink>,
    consent: Arc<dyn ConsentPrompt>,
    indicator: Arc<dyn IndicatorSink>,
    rate: RateLimit,
    state: Mutex<State>,
    launch: Option<Arc<dyn LaunchIdentity>>,
}

impl DesktopService {
    /// A service over `backend` with the collaborators in `options`.
    pub fn new(backend: Arc<dyn DesktopBackend>, options: DesktopServiceOptions) -> Self {
        Self {
            backend,
            clock: options.clock,
            audit: options.audit,
            consent: options.consent,
            indicator: options.indicator,
            rate: options.rate,
            state: Mutex::new(State::default()),
            launch: None,
        }
    }

    /// The service with `launch` deciding whether this daemon may serve a
    /// desktop request or a grant prompt now (DMI-AREQ1 decision D6).
    #[must_use]
    pub fn with_launch_identity(mut self, launch: Option<Arc<dyn LaunchIdentity>>) -> Self {
        self.launch = launch;
        self
    }

    /// Whether this daemon may serve a desktop request or raise a grant prompt
    /// now: always, unless its launch identity says it is handing over.
    ///
    /// # Errors
    /// The hand-over retry hint, or the hand-over failure.
    pub fn launch_ready(&self) -> Result<(), DesktopRefusal> {
        match &self.launch {
            Some(launch) => launch.ready(),
            None => Ok(()),
        }
    }

    /// The grant status, with whether a desktop session is automating now.
    pub fn grants(&self) -> GrantSnapshot {
        let mut snapshot = self.backend.grants();
        let state = lock(&self.state);
        snapshot.automating = !state.killed && !state.consented.is_empty();
        if let Some(refusal) = self.launch.as_ref().and_then(|launch| launch.app_bundle_required())
        {
            snapshot.app_bundle_required = Some(refusal.message);
        }
        snapshot
    }

    /// Raise the OS prompt for `grant` through the backend (GA8). The caller is
    /// checked by the connection loop, which answers only the user's client.
    pub fn request_grant(&self, grant: Grant) -> RequestOutcome {
        self.backend.request_grant(grant)
    }

    /// Whether the kill switch is on.
    pub fn is_killed(&self) -> bool {
        lock(&self.state).killed
    }

    /// The number of live capabilities.
    pub fn active_capabilities(&self) -> usize {
        let now = self.clock.now();
        let mut state = lock(&self.state);
        state.capabilities.retain(|_, capability| capability.expires_at > now);
        state.capabilities.len()
    }

    /// Mint a capability for a sandboxed caller. The connection loop calls it
    /// only for the user's own client.
    ///
    /// # Errors
    ///
    /// Refuses an empty session, an unknown verb, no verb, a lifetime outside
    /// `1 s ..= 24 h`, and any mint while the kill switch is on.
    pub fn mint_capability(&self, spec: CapabilitySpec) -> Result<String, String> {
        if spec.session_id.trim().is_empty() {
            return Err("a capability names a session".to_string());
        }
        if spec.verbs.is_empty() {
            return Err("a capability allows at least one verb".to_string());
        }
        if let Some(unknown) =
            spec.verbs.iter().find(|verb| !CAPABILITY_VERBS.contains(&verb.as_str()))
        {
            return Err(format!("unknown capability verb `{unknown}`"));
        }
        if spec.ttl.is_zero() || spec.ttl > MAX_CAPABILITY_TTL {
            return Err("a capability lives from 1 second to 24 hours".to_string());
        }
        let now = self.clock.now();
        let mut state = lock(&self.state);
        if state.killed {
            return Err("the desktop kill switch is on; run `ah desktop resume`".to_string());
        }
        let token = new_token();
        state.capabilities.insert(
            digest(&token),
            Capability {
                session_id: spec.session_id.clone(),
                agent: spec.agent.clone(),
                verbs: spec.verbs,
                apps: spec.apps,
                expires_at: now + spec.ttl,
            },
        );
        tracing::info!(
            target: "ah_audit",
            event = "desktop_capability_minted",
            session_id = %spec.session_id,
            agent = %spec.agent,
            "minted a desktop capability"
        );
        Ok(token)
    }

    /// Serve one desktop request from a caller with `facts`, for `session_id`,
    /// presenting `capability` (empty for the user's own client). On success
    /// the result; on refusal the code, the grant and the message.
    pub async fn handle(
        &self,
        facts: &PeerFacts,
        session_id: &str,
        capability: &str,
        op: DesktopOp,
    ) -> Result<DesktopOutput, DesktopRefusal> {
        let caller = match classify(facts) {
            Ok(caller) => caller,
            Err(refusal) => {
                let label = if facts.attested {
                    "refused"
                } else {
                    "unattested"
                };
                self.audit(session_id, label, &op, Err(&refusal), facts.pid);
                return Err(refusal);
            }
        };

        // The kill switch is the user's and only the user's: an agent cannot
        // switch the desktop off for the user, nor back on.
        if matches!(op, DesktopOp::StopAll | DesktopOp::Resume) {
            if caller != Caller::User {
                let refusal = DesktopRefusal::new(
                    CODE_NOT_AUTHORIZED,
                    "only the user may stop or resume desktop automation",
                );
                self.audit(session_id, caller.label(), &op, Err(&refusal), facts.pid);
                return Err(refusal);
            }
            let message = self.set_killed(matches!(op, DesktopOp::StopAll));
            self.audit(session_id, caller.label(), &op, Ok(None), facts.pid);
            return Ok(DesktopOutput::message(message));
        }

        if lock(&self.state).killed {
            let refusal = kill_switch_refusal();
            self.audit(session_id, caller.label(), &op, Err(&refusal), facts.pid);
            return Err(refusal);
        }

        if let Err(refusal) = self.admit_agent(caller, session_id, capability, &op).await {
            self.audit(session_id, caller.label(), &op, Err(&refusal), facts.pid);
            return Err(refusal);
        }

        // DMI-AREQ1 decision D6: a daemon launchd did not start hands over
        // before it serves; only an admitted caller can set that off.
        if let Err(refusal) = self.launch_ready() {
            self.audit(session_id, caller.label(), &op, Err(&refusal), facts.pid);
            return Err(refusal);
        }

        // The last check before the backend, under one lock: the kill switch,
        // the capability and the consent are all re-read here, because the
        // consent question may have waited on the user while the user stopped
        // desktop automation.
        if let Err(refusal) = self.commit(caller, session_id, capability, &op) {
            self.audit(session_id, caller.label(), &op, Err(&refusal), facts.pid);
            return Err(refusal);
        }

        match self.backend.act(&op).await {
            Ok(output) => {
                self.audit(
                    session_id,
                    caller.label(),
                    &op,
                    Ok(op.text_len()),
                    facts.pid,
                );
                Ok(output)
            }
            Err(error) => {
                let refusal = match error {
                    DesktopBackendError::MissingGrant(grant) => DesktopRefusal {
                        code: CODE_GRANT_MISSING,
                        grant: Some(grant),
                        message: grant_missing_message(grant),
                    },
                    DesktopBackendError::Unavailable(message) => {
                        DesktopRefusal::new(CODE_BACKEND_UNAVAILABLE, message)
                    }
                    DesktopBackendError::Failed(message) => {
                        DesktopRefusal::new(CODE_INTERNAL, message)
                    }
                };
                self.audit(session_id, caller.label(), &op, Err(&refusal), facts.pid);
                Err(refusal)
            }
        }
    }

    /// The kill switch's state change. `stop` revokes every capability and
    /// forgets every consent, so the next agent input asks again.
    fn set_killed(&self, stop: bool) -> String {
        let mut state = lock(&self.state);
        state.killed = stop;
        if stop {
            state.capabilities.clear();
            state.consented.clear();
            "desktop automation stopped; every capability is revoked".to_string()
        } else {
            "desktop automation resumed".to_string()
        }
    }

    /// The capability and consent checks for an agent. A user passes through.
    /// The question to the user is asked outside the lock, and its answer is
    /// accepted only if the capability still stands afterwards.
    async fn admit_agent(
        &self,
        caller: Caller,
        session_id: &str,
        capability: &str,
        op: &DesktopOp,
    ) -> Result<(), DesktopRefusal> {
        if caller == Caller::User {
            return Ok(());
        }
        if capability.is_empty() {
            return Err(DesktopRefusal::new(
                CODE_NOT_AUTHORIZED,
                "a sandboxed caller needs a desktop capability minted for its session",
            ));
        }
        let (agent, apps, consented) = {
            let state = lock(&self.state);
            let entry = check_capability(&state, self.clock.now(), session_id, capability, op)?;
            (
                entry.agent.clone(),
                entry.apps.clone(),
                state.consented.contains(session_id),
            )
        };
        if consented {
            return Ok(());
        }
        let request = ConsentRequest {
            session_id: session_id.to_string(),
            agent,
            apps,
        };
        if !self.consent.ask(&request) {
            return Err(DesktopRefusal::new(
                CODE_NOT_AUTHORIZED,
                "the user declined desktop input for this session",
            ));
        }
        // The answer may have come after a `stop-all` (which clears every
        // capability and consent) or after the capability's expiry. Accept it
        // only if both still hold.
        let mut state = lock(&self.state);
        if state.killed {
            return Err(kill_switch_refusal());
        }
        check_capability(&state, self.clock.now(), session_id, capability, op)?;
        state.consented.insert(session_id.to_string());
        Ok(())
    }

    /// The last check before the backend, then the rate limit and the
    /// indicator. It runs under one lock so that a `stop-all` between the
    /// earlier checks and the backend call is seen here. Every verb except the
    /// kill switch spends the budget; the indicator is raised by input only.
    fn commit(
        &self,
        caller: Caller,
        session_id: &str,
        capability: &str,
        op: &DesktopOp,
    ) -> Result<(), DesktopRefusal> {
        let now = self.clock.now();
        let mut state = lock(&self.state);
        if state.killed {
            return Err(kill_switch_refusal());
        }
        if caller == Caller::Agent {
            check_capability(&state, now, session_id, capability, op)?;
            if !state.consented.contains(session_id) {
                return Err(DesktopRefusal::new(
                    CODE_NOT_AUTHORIZED,
                    "the user has not consented to desktop input for this session",
                ));
            }
        }
        if op.class() == DesktopClass::KillSwitch {
            return Ok(());
        }
        // Every desktop verb spends the session's budget, so an agent cannot
        // pass its input limit by reading the screen instead.
        let bucket = state
            .buckets
            .entry(session_id.to_string())
            .or_insert_with(|| Bucket::full(self.rate, now));
        if !bucket.take(self.rate, now) {
            return Err(DesktopRefusal::new(
                CODE_RATE_LIMITED,
                "too many desktop requests for this session; wait a moment and retry",
            ));
        }
        // The visible indicator is for input only: a pointer that moves or text
        // that is typed. Reads and captures do not raise it.
        if op.class() != DesktopClass::Input {
            return Ok(());
        }
        let idle = match state.last_input.get(session_id) {
            Some(last) => now.saturating_duration_since(*last) >= IDLE_BEFORE_INDICATOR,
            None => true,
        };
        state.last_input.insert(session_id.to_string(), now);
        drop(state);
        if idle {
            self.indicator.notify(IndicatorEvent::InputAfterIdle {
                session_id: session_id.to_string(),
                verb: op.verb().to_string(),
            });
        }
        Ok(())
    }

    /// One audit record. `outcome` is `Ok` with the typed text's length, if
    /// any, or `Err` with the refusal.
    fn audit(
        &self,
        session_id: &str,
        caller: &'static str,
        op: &DesktopOp,
        outcome: Result<Option<usize>, &DesktopRefusal>,
        peer_pid: Option<i32>,
    ) {
        let (outcome, code, text_len) = match outcome {
            Ok(text_len) => ("performed", None, text_len),
            Err(refusal) => ("refused", Some(refusal.code), op.text_len()),
        };
        self.audit.record(&AuditEvent {
            session_id: session_id.to_string(),
            caller,
            verb: op.verb(),
            app: op.app().map(str::to_string),
            outcome,
            code,
            text_len,
            peer_pid,
        });
    }
}

/// The refusal for input while `stop-all` is in effect.
fn kill_switch_refusal() -> DesktopRefusal {
    DesktopRefusal::new(
        CODE_KILL_SWITCH,
        "desktop automation is stopped; run `ah desktop resume` to re-enable it",
    )
}

/// The live capability `capability` names for `session_id` and `op`: it
/// exists, belongs to the session, has not expired, and allows the verb and
/// the application. Every refusal is `not-authorized`; the caller decides
/// whether the kill switch is the reason first.
fn check_capability<'a>(
    state: &'a State,
    now: Instant,
    session_id: &str,
    capability: &str,
    op: &DesktopOp,
) -> Result<&'a Capability, DesktopRefusal> {
    let Some(entry) = state.capabilities.get(&digest(capability)) else {
        return Err(DesktopRefusal::new(
            CODE_NOT_AUTHORIZED,
            "the desktop capability is unknown or was revoked",
        ));
    };
    if entry.session_id != session_id {
        return Err(DesktopRefusal::new(
            CODE_NOT_AUTHORIZED,
            "the desktop capability belongs to another session",
        ));
    }
    if entry.expires_at <= now {
        return Err(DesktopRefusal::new(
            CODE_NOT_AUTHORIZED,
            "the desktop capability has expired",
        ));
    }
    if !entry.allows(op) {
        return Err(DesktopRefusal::new(
            CODE_NOT_AUTHORIZED,
            format!("the desktop capability does not allow `{}`", op.verb()),
        ));
    }
    Ok(entry)
}

/// Lock a mutex, recovering from poisoning: the state is plain data, and a
/// panicked holder must not turn every later request into a panic.
fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The refusal a request gets when the daemon has no desktop backend at all.
pub fn backend_unavailable() -> DesktopRefusal {
    DesktopRefusal::new(
        CODE_BACKEND_UNAVAILABLE,
        "this daemon has no desktop input backend",
    )
}

/// The refusal a request gets when it cannot be decoded.
pub fn bad_request(message: impl Into<String>) -> DesktopRefusal {
    DesktopRefusal::new(CODE_BAD_REQUEST, message)
}

#[cfg(test)]
mod tests {
    //! Unit tests for the ordering of the agent path. The integration tests in
    //! `tests/desktop_rpc_authorization.rs` cover the same rules over the real
    //! socket; these need the consent question to run inside the request, which
    //! only an in-process prompt can do.

    use super::*;
    use ah_core::desktop_input::{CAPABILITY_INPUT, CODE_NOT_AUTHORIZED};
    use std::sync::Weak;

    /// A consent prompt that stops desktop automation while the question is
    /// open, as the user's own `ah desktop stop-all` would, and then approves.
    /// The race it models is real: the prompt waits on the user while other
    /// requests keep arriving.
    struct StopWhileAsked {
        service: Mutex<Option<Weak<DesktopService>>>,
    }

    impl ConsentPrompt for StopWhileAsked {
        fn ask(&self, _request: &ConsentRequest) -> bool {
            if let Some(service) = lock(&self.service).as_ref().and_then(Weak::upgrade) {
                service.set_killed(true);
            }
            true
        }
    }

    fn sandboxed_agent() -> PeerFacts {
        PeerFacts {
            attested: true,
            uid: Some(PeerProcess::effective_uid()),
            own_uid: PeerProcess::effective_uid(),
            sandbox: SandboxAttestation::Sandboxed("test sandbox".to_string()),
            signature: CodeSignatureAttestation::NotApplicable,
            pid: None,
        }
    }

    /// A caller the kernel cannot attest is not admitted, not even as an
    /// agent: Unknown is not Sandboxed. On macOS a peer that has ended is
    /// Unknown, and its pid may already be another process's. The control:
    /// the same facts with Sandboxed are an agent.
    #[test]
    fn a_caller_that_cannot_be_attested_is_not_admitted_as_an_agent() {
        let mut facts = sandboxed_agent();
        assert_eq!(
            classify(&facts),
            Ok(Caller::Agent),
            "a sandboxed caller is an agent"
        );
        facts.sandbox = SandboxAttestation::Unknown("the kernel cannot say".to_string());
        assert!(
            matches!(
                classify(&facts),
                Err(refusal) if refusal.message.starts_with("the caller could not be attested")
            ),
            "a caller that cannot be attested must be refused as such"
        );
    }

    fn click() -> DesktopOp {
        DesktopOp::Click {
            x: 1.0,
            y: 2.0,
            button: "left".to_string(),
            app: None,
        }
    }

    /// A `stop-all` that lands while the user is being asked must stop the
    /// input that the answer would have admitted: the answer is accepted only
    /// if the kill switch is still off and the capability still stands.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_stop_all_during_the_consent_question_stops_the_input() {
        let prompt = Arc::new(StopWhileAsked {
            service: Mutex::new(None),
        });
        let backend = FakeBackend::granted();
        let service = Arc::new(DesktopService::new(
            backend.clone(),
            DesktopServiceOptions {
                clock: Arc::new(SystemClock),
                audit: Arc::new(RecordingAudit::default()),
                consent: prompt.clone(),
                indicator: Arc::new(TracingIndicator),
                rate: RateLimit::default(),
            },
        ));
        *lock(&prompt.service) = Some(Arc::downgrade(&service));
        let token = service
            .mint_capability(CapabilitySpec {
                session_id: "s1".to_string(),
                agent: "agent".to_string(),
                verbs: vec![CAPABILITY_INPUT.to_string()],
                apps: Vec::new(),
                ttl: Duration::from_secs(60),
            })
            .expect("a capability is minted");

        let refusal = service
            .handle(&sandboxed_agent(), "s1", &token, click())
            .await
            .expect_err("the stop-all during the question must refuse the input");

        assert_eq!(refusal.code, CODE_KILL_SWITCH);
        assert!(
            backend.calls().is_empty(),
            "no input may be performed after the kill switch"
        );
    }

    fn user_facts() -> PeerFacts {
        PeerFacts {
            attested: true,
            uid: Some(PeerProcess::effective_uid()),
            own_uid: PeerProcess::effective_uid(),
            sandbox: SandboxAttestation::Unsandboxed,
            signature: CodeSignatureAttestation::NotApplicable,
            pid: None,
        }
    }

    fn focus_window() -> DesktopOp {
        DesktopOp::FocusWindow {
            window_id: "w-42".to_string(),
            app: None,
        }
    }

    /// The user's own client may ask the daemon to raise a window (M11); the
    /// daemon performs it under its grant and records the call.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_user_focus_window_is_performed_by_the_daemon() {
        let backend = FakeBackend::granted();
        let service = DesktopService::new(
            backend.clone(),
            DesktopServiceOptions {
                clock: Arc::new(SystemClock),
                audit: Arc::new(RecordingAudit::default()),
                consent: Arc::new(DenyConsent),
                indicator: Arc::new(TracingIndicator),
                rate: RateLimit::default(),
            },
        );
        service
            .handle(&user_facts(), "", "", focus_window())
            .await
            .expect("the user's focus is performed");
        let calls = backend.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert_eq!(calls[0].op, focus_window());
    }

    /// An agent with only an observe capability cannot raise a window: focus
    /// is input, and the backend is never reached.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_agent_without_input_cannot_raise_a_window() {
        let backend = FakeBackend::granted();
        let service = DesktopService::new(
            backend.clone(),
            DesktopServiceOptions {
                clock: Arc::new(SystemClock),
                audit: Arc::new(RecordingAudit::default()),
                consent: Arc::new(DenyConsent),
                indicator: Arc::new(TracingIndicator),
                rate: RateLimit::default(),
            },
        );
        let token = service
            .mint_capability(CapabilitySpec {
                session_id: "s-observe".to_string(),
                agent: "agent".to_string(),
                verbs: vec![ah_core::desktop_input::CAPABILITY_OBSERVE.to_string()],
                apps: Vec::new(),
                ttl: Duration::from_secs(60),
            })
            .expect("a capability is minted");
        let refusal = service
            .handle(&sandboxed_agent(), "s-observe", &token, focus_window())
            .await
            .expect_err("an observe capability does not admit focus");
        assert_eq!(refusal.code, CODE_NOT_AUTHORIZED);
        assert!(backend.calls().is_empty(), "no window may be raised");
    }

    /// Without the Accessibility grant the focus is refused with the grant
    /// named, so the handler can say `no-permission` and the remedy.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_focus_without_the_accessibility_grant_names_the_grant() {
        let backend = FakeBackend::granted();
        backend.set_grant(Grant::Accessibility, GrantState::Denied);
        let service = DesktopService::new(
            backend.clone(),
            DesktopServiceOptions {
                clock: Arc::new(SystemClock),
                audit: Arc::new(RecordingAudit::default()),
                consent: Arc::new(DenyConsent),
                indicator: Arc::new(TracingIndicator),
                rate: RateLimit::default(),
            },
        );
        let refusal = service
            .handle(&user_facts(), "", "", focus_window())
            .await
            .expect_err("no grant, no raise");
        assert_eq!(refusal.code, CODE_GRANT_MISSING);
        assert_eq!(refusal.grant, Some(Grant::Accessibility));
        assert!(backend.calls().is_empty());
    }
}
