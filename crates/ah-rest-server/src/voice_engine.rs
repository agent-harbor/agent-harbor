// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The hub's bridge to the call engine (VCP-M1b): `specs/Voice-Channel.md`
//! § Persistent Voice Call Contract, "The call engine of the product's
//! calls", and `specs/REST-Service/API.md` § Voice Input, TTS, and Calls.
//!
//! The engine is the voice prototypes' conductor, at `[voice.call]
//! engine_url` (`PoC/voice-mode/conductor/engine_server.py`, whose module
//! docs hold the frame protocol). The hub keeps one WebSocket to it per call:
//!
//! - **While a call rings,** the hub connects to `{engine_url}/calls/{ringId}`
//!   and sends `prepare` with the brief. The engine's `warming` sets the
//!   ring's `engineReady` (`ring_updated`).
//! - **When the ring ends** another way than an answer, the hub hangs up the
//!   engine's call and closes the socket.
//! - **When it is answered,** the connection is bound to the call the answer
//!   opened. The answering surface's media socket
//!   (`GET /api/v1/voice/calls/{callId}/media?surface=<id>`) sends the engine
//!   `answer` when it attaches, so nothing is captured and no reply is spoken
//!   before the surface can hear it. Audio is relayed both ways, and closing
//!   the media socket ends the call (`client_closed`).
//! - **The engine's events** become the call's event stream
//!   (`GET /api/v1/voice/calls/{callId}/events`), replayed to every new
//!   subscriber, until the engine says `done` after the verdicts.
//!
//! The surfaces never reach the engine. Without an `engine_url`, nothing
//! connects, every ring keeps `engineReady: false`, and an answered call has
//! no media and no events.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use futures::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio_tungstenite::tungstenite::Message;

use crate::voice_rings::{CallOrigin, Ring, RingEvent, RingOutcome, RingStore, TenantRingEvent};

/// How long connecting to the engine may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long an answered call waits for its surface's media socket.
pub const MEDIA_ATTACH_TIMEOUT: Duration = Duration::from_secs(15);
/// Frames queued toward the engine, and toward the surface.
const QUEUE: usize = 512;
/// Calls remembered after they ended, for a late events subscriber.
const ENDED_CALLS_KEPT: usize = 64;
/// The longest a call's event log grows (each frame is small; audio is not
/// logged).
const MAX_LOGGED: usize = 4_096;

/// One frame of a call's event stream: its SSE event name and its JSON.
#[derive(Debug, Clone, PartialEq)]
pub struct CallFrame {
    pub event: String,
    pub data: Value,
}

/// What reaches the answering surface's media socket.
#[derive(Debug, Clone)]
pub enum ToSurface {
    Audio(Vec<u8>),
    Text(String),
}

#[derive(Debug)]
enum Control {
    Bind(Arc<EngineCall>),
    Answer,
    Hangup(&'static str),
    Audio(Vec<u8>),
    Text(String),
}

/// A verdict's review state (API.md, `GET /voice/calls/{callId}/verdicts`;
/// `specs/WebUI-PRD.md` WCALL-AREQ5). `failed` is a verdict the engine could
/// not write: there is nothing to confirm. `delegated` is a decision the user
/// delegated, recorded as made: nothing to confirm either.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictState {
    ToConfirm,
    Confirmed,
    Discarded,
    Delegated,
    Failed,
}

/// The assistant's confidence that it understood the user, from the
/// verdict's own Confidence section: its level and the turns it cites
/// (`specs/Voice-Channel.md` § The Prepared Call, "How it ends").
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct VerdictConfidence {
    /// `high`, `medium` or `low`.
    pub level: String,
    /// The turns it cites, ascending, each once.
    pub turns: Vec<u64>,
}

impl VerdictConfidence {
    /// The engine's `confidence` (`{level, turns}`), or `None` when it names
    /// no level the spec knows.
    fn from_frame(value: Option<&Value>) -> Option<Self> {
        let value = value?;
        let level = value.get("level").and_then(Value::as_str)?;
        if !matches!(level, "high" | "medium" | "low") {
            return None;
        }
        let mut turns: Vec<u64> = value
            .get("turns")
            .and_then(Value::as_array)
            .map(|turns| turns.iter().filter_map(Value::as_u64).collect())
            .unwrap_or_default();
        turns.sort_unstable();
        turns.dedup();
        Some(Self {
            level: level.to_string(),
            turns,
        })
    }
}

/// One of a call's verdicts, as the hub keeps it: one for a call, one per
/// item of an inbox voice mode call. `n` is the item's number, or 1 for a
/// call's one verdict, which the engine numbers `null`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct CallVerdict {
    pub n: u64,
    pub state: VerdictState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The assistant's confidence, when the verdict names one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<VerdictConfidence>,
    /// Which writing of the verdict this is: 1 for the engine's first, one
    /// more for each rewrite before the user answers it. A confirm may name
    /// the revision the user was shown, and is refused once the engine has
    /// rewritten it since ([`EngineCall::answer_verdict`]).
    pub revision: u64,
    /// The engine's own number for it (`null` for a call's one verdict), which
    /// its `verdict_answer` must carry.
    #[serde(skip)]
    engine_n: Value,
    /// When the engine wrote it: when its inbox item entered
    /// (`call_verdict`, `crate::inbox`).
    #[serde(skip)]
    pub written_at: chrono::DateTime<chrono::Utc>,
}

/// What the user does with a verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VerdictAction {
    Confirm,
    Discard,
}

/// Why a verdict's answer was refused.
#[derive(Debug, Clone, PartialEq)]
pub enum VerdictAnswerError {
    /// The call has no verdict with that number (yet).
    NotFound,
    /// The verdict is already decided the other way, or failed.
    Conflict(VerdictState),
    /// The confirm named a revision the engine has since rewritten: the
    /// verdict as it is now, for the user to confirm or not.
    Stale(Box<CallVerdict>),
}

/// An answered call, bound to its engine connection.
#[derive(Debug)]
pub struct EngineCall {
    pub tenant: String,
    pub ring_id: String,
    pub call_id: String,
    pub surface_id: String,
    /// The ring's title, which the relayed verdict names.
    pub title: String,
    /// Where the confirmed verdict goes back, when the caller named it.
    pub origin: Option<CallOrigin>,
    log: Mutex<Vec<CallFrame>>,
    events: broadcast::Sender<CallFrame>,
    verdicts: Mutex<Vec<CallVerdict>>,
    /// The inbox's change signal, once a reader of the inbox stream attached
    /// it ([`VoiceEngine::attach_change_signal`]): a verdict kept or answered
    /// changes the caller's `call_verdict` items.
    changed: Arc<OnceLock<Arc<tokio::sync::Notify>>>,
    control: Option<mpsc::Sender<Control>>,
    to_surface: Mutex<Option<mpsc::Sender<ToSurface>>>,
    media_attached: AtomicBool,
    answered: AtomicBool,
    done: AtomicBool,
}

impl EngineCall {
    fn new(
        answered: crate::voice_rings::AnsweredCall,
        control: Option<mpsc::Sender<Control>>,
        changed: Arc<OnceLock<Arc<tokio::sync::Notify>>>,
    ) -> Arc<Self> {
        let (events, _) = broadcast::channel(QUEUE);
        Arc::new(Self {
            tenant: answered.tenant,
            ring_id: answered.ring_id,
            call_id: answered.call_id,
            surface_id: answered.surface.id,
            title: answered.title,
            origin: answered.origin,
            log: Mutex::new(Vec::new()),
            events,
            verdicts: Mutex::new(Vec::new()),
            changed,
            control,
            to_surface: Mutex::new(None),
            media_attached: AtomicBool::new(false),
            answered: AtomicBool::new(false),
            done: AtomicBool::new(false),
        })
    }

    fn push(&self, frame: CallFrame) {
        let mut log = self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if log.len() < MAX_LOGGED {
            log.push(frame.clone());
        }
        // Sent under the log's lock: a subscriber's replay and its live
        // frames never overlap or leave a gap (`subscribe`).
        let _ = self.events.send(frame);
    }

    /// The end of the stream: no frame follows.
    fn finish(&self) {
        if !self.done.swap(true, Ordering::SeqCst) {
            self.push(CallFrame {
                event: "done".into(),
                data: json!({}),
            });
        }
        *self.to_surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub fn is_done(&self) -> bool {
        self.done.load(Ordering::SeqCst)
    }

    /// Whether the call has ended: its `ended` frame was sent. The engine may
    /// keep the call's socket open after that (the call is not yet done) for
    /// the verdict's answer, but the conversation is over.
    pub fn has_ended(&self) -> bool {
        self.is_done()
            || self
                .log
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .iter()
                .any(|frame| frame.event == "ended")
    }

    /// The frames so far and a receiver of the later ones, taken together.
    pub fn subscribe(&self) -> (Vec<CallFrame>, broadcast::Receiver<CallFrame>) {
        let log = self.log.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let receiver = self.events.subscribe();
        (log.clone(), receiver)
    }

    fn to_surface(&self, out: ToSurface) {
        if let Some(sender) = self
            .to_surface
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            // A surface that cannot keep up loses audio rather than
            // delaying the engine (real-time speech; the next frame is
            // newer).
            let _ = sender.try_send(out);
        }
    }

    /// Attaches the answering surface's media socket, once. The engine is
    /// told to answer now. Returns the receiver of what the surface plays,
    /// or `None` when a socket is already attached or the call has no
    /// engine or is over.
    pub async fn attach_media(&self) -> Option<mpsc::Receiver<ToSurface>> {
        let control = self.control.as_ref()?;
        if self.is_done() || self.media_attached.swap(true, Ordering::SeqCst) {
            return None;
        }
        let (sender, receiver) = mpsc::channel(QUEUE);
        *self.to_surface.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(sender);
        if !self.answered.swap(true, Ordering::SeqCst) {
            let _ = control.send(Control::Answer).await;
        }
        Some(receiver)
    }

    /// Microphone audio from the surface, after the answer only.
    pub async fn audio_from_surface(&self, pcm: Vec<u8>) {
        if !self.answered.load(Ordering::SeqCst) || self.is_done() {
            return;
        }
        if let Some(control) = &self.control {
            let _ = control.send(Control::Audio(pcm)).await;
        }
    }

    /// A diagnostic text frame from the surface (`ping`, `player_stats`).
    pub async fn text_from_surface(&self, text: String) {
        let kind = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|value| value.get("type").and_then(Value::as_str).map(str::to_owned));
        if !matches!(kind.as_deref(), Some("ping" | "player_stats")) {
            return;
        }
        if let Some(control) = &self.control {
            let _ = control.send(Control::Text(text)).await;
        }
    }

    /// The user hangs up (`user_requested`), or the media socket closed
    /// (`client_closed`).
    pub async fn hang_up(&self, reason: &'static str) {
        if let Some(control) = &self.control {
            let _ = control.send(Control::Hangup(reason)).await;
        }
    }

    /// Wakes the inbox's readers: the caller's `call_verdict` items changed.
    fn inbox_changed(&self) {
        if let Some(signal) = self.changed.get() {
            signal.notify_waiters();
        }
    }

    /// The call's verdicts so far, in the order the engine wrote them.
    pub fn verdicts(&self) -> Vec<CallVerdict> {
        self.verdicts.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Keeps an engine `verdict` frame (`{n, state: written|failed, text?,
    /// error?, confidence?, delegated?}`; older scripts said `status`) as the
    /// call's verdict to review: `to_confirm`, or `delegated` when the engine
    /// says the user delegated the decision it records,
    /// replacing an earlier one with the same number that the user has not
    /// answered yet, and returns the stream frame that carries it. A verdict
    /// the user confirmed or discarded is kept as answered, and the frame
    /// that carries it is returned unchanged.
    fn keep_verdict(&self, value: &Value) -> CallFrame {
        let engine_n = value.get("n").cloned().unwrap_or(Value::Null);
        let n = engine_n.as_u64().unwrap_or(1);
        let written = value.get("state").or_else(|| value.get("status")).and_then(Value::as_str)
            == Some("written");
        let text = value.get("text").and_then(Value::as_str).map(str::to_owned);
        let written = written && text.is_some();
        let delegated = value.get("delegated").and_then(Value::as_bool) == Some(true);
        let mut verdict = CallVerdict {
            n,
            state: match (written, delegated) {
                (true, true) => VerdictState::Delegated,
                (true, false) => VerdictState::ToConfirm,
                (false, _) => VerdictState::Failed,
            },
            text,
            error: value.get("error").and_then(Value::as_str).map(str::to_owned),
            written_at: chrono::Utc::now(),
            // A verdict the engine could not write has no confidence.
            confidence: if written {
                VerdictConfidence::from_frame(value.get("confidence"))
            } else {
                None
            },
            engine_n,
            revision: 1,
        };
        let mut verdicts = self.verdicts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        match verdicts.iter_mut().find(|kept| kept.n == n) {
            // The user has answered this verdict: their answer stands. A later
            // engine frame for it (a rewrite, or one marking it delegated) would
            // otherwise turn a confirmed decision back into one to confirm, or
            // replace the text the user confirmed, and change what is relayed.
            // The rewrite is dropped, but never silently: what the engine
            // wrote is in the warning, until the read-back's "Back" revision
            // flow (`specs/Voice-Channel.md`) lets the user review it as a
            // change.
            Some(kept)
                if matches!(
                    kept.state,
                    VerdictState::Confirmed | VerdictState::Discarded
                ) =>
            {
                tracing::warn!(
                    call = %self.call_id,
                    n,
                    state = ?kept.state,
                    kept = ?kept.text,
                    rewritten = ?verdict.text,
                    "the engine rewrote an answered verdict; the user's answer stands and the rewrite is dropped"
                );
                return verdict_frame(kept);
            }
            // A rewrite of a verdict the user has not answered is its next
            // revision: a confirm of the one before it is refused.
            Some(kept) => {
                verdict.revision = kept.revision + 1;
                *kept = verdict.clone();
            }
            None => verdicts.push(verdict.clone()),
        }
        drop(verdicts);
        self.inbox_changed();
        verdict_frame(&verdict)
    }

    /// The user confirms (with the verdict's text, or an edited one) or
    /// discards verdict `n` (WCALL-AREQ5). A change reaches the call's event
    /// stream and the engine (`verdict_answer`, which keeps it in the call's
    /// record); the same answer again is a no-op, so confirming twice tells
    /// the engine once. Discard keeps the verdict's text. A confirm that
    /// names the `revision` the user was shown is refused while the verdict
    /// waits under a later one: the engine rewrote it after it was shown, and
    /// the user has not seen what they would confirm. Returns the verdict and
    /// whether this answer changed it (the caller relays a verdict only on the
    /// change to confirmed).
    pub async fn answer_verdict(
        &self,
        n: u64,
        action: VerdictAction,
        text: Option<String>,
        revision: Option<u64>,
    ) -> Result<(CallVerdict, bool), VerdictAnswerError> {
        let (verdict, changed) = {
            let mut verdicts =
                self.verdicts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let kept = verdicts
                .iter_mut()
                .find(|kept| kept.n == n)
                .ok_or(VerdictAnswerError::NotFound)?;
            // Checked under the lock `keep_verdict` rewrites under, so no
            // rewrite lands between the check and the confirm.
            let stale = revision.is_some_and(|shown| shown != kept.revision);
            if action == VerdictAction::Confirm && kept.state == VerdictState::ToConfirm && stale {
                return Err(VerdictAnswerError::Stale(Box::new(kept.clone())));
            }
            let changed = match (kept.state, action) {
                (VerdictState::ToConfirm, VerdictAction::Confirm) => {
                    kept.state = VerdictState::Confirmed;
                    if let Some(edited) = text.as_ref().filter(|edited| !edited.trim().is_empty()) {
                        kept.text = Some(edited.clone());
                    }
                    true
                }
                (VerdictState::ToConfirm, VerdictAction::Discard) => {
                    kept.state = VerdictState::Discarded;
                    true
                }
                (VerdictState::Confirmed, VerdictAction::Confirm)
                | (VerdictState::Discarded, VerdictAction::Discard) => false,
                (state, _) => return Err(VerdictAnswerError::Conflict(state)),
            };
            (kept.clone(), changed)
        };
        if changed {
            self.inbox_changed();
            self.push(verdict_frame(&verdict));
            let mut answer = json!({
                "type": "verdict_answer",
                "n": verdict.engine_n,
                "action": match action {
                    VerdictAction::Confirm => "confirm",
                    VerdictAction::Discard => "discard",
                },
            });
            if action == VerdictAction::Confirm {
                if let Some(edited) = text.filter(|edited| !edited.trim().is_empty()) {
                    answer["text"] = json!(edited);
                }
            }
            if let Some(control) = &self.control {
                let _ = control.send(Control::Text(answer.to_string())).await;
            }
        }
        Ok((verdict, changed))
    }
}

/// Test seams: a call with no engine connection, whose verdicts a unit test
/// sets directly, and the engine's verdict frame fed to it as the connection
/// would.
#[cfg(test)]
impl EngineCall {
    pub(crate) fn for_test(call_id: &str, verdicts: Vec<CallVerdict>) -> Arc<Self> {
        let call = Self::new(
            crate::voice_rings::AnsweredCall {
                tenant: "t1".into(),
                ring_id: call_id.into(),
                call_id: call_id.into(),
                surface: crate::voice_rings::Surface {
                    id: "laptop".into(),
                    label: "Laptop".into(),
                },
                title: "Inbox by voice".into(),
                origin: None,
            },
            None,
            Arc::new(OnceLock::new()),
        );
        *call.verdicts.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = verdicts;
        call
    }

    /// Sets verdict `n`'s state, as the user's answer would.
    pub(crate) fn set_verdict_state_for_test(&self, n: u64, state: VerdictState) {
        let mut verdicts = self.verdicts.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(kept) = verdicts.iter_mut().find(|kept| kept.n == n) {
            kept.state = state;
        }
    }

    /// Feeds an engine `verdict` frame, as the connection does.
    pub(crate) fn keep_verdict_for_test(&self, value: &Value) -> CallFrame {
        self.keep_verdict(value)
    }
}

#[cfg(test)]
impl CallVerdict {
    pub(crate) fn for_test(n: u64, state: VerdictState, text: &str) -> Self {
        Self {
            n,
            state,
            text: Some(text.to_string()),
            error: None,
            confidence: None,
            engine_n: json!(n),
            written_at: chrono::Utc::now(),
            revision: 1,
        }
    }
}

/// A verdict as the call's event stream carries it (`verdict`: its number,
/// state and text).
fn verdict_frame(verdict: &CallVerdict) -> CallFrame {
    CallFrame {
        event: "verdict".into(),
        data: serde_json::to_value(verdict).unwrap_or(Value::Null),
    }
}

/// The rings and the engine bridge over them, as the server state holds
/// them.
#[derive(Debug)]
pub struct VoiceCalls {
    pub rings: Arc<RingStore>,
    pub engine: Arc<VoiceEngine>,
    /// The user's surfaces and their capabilities (VCP-M1i).
    pub surfaces: Arc<crate::voice_surfaces::SurfaceRegistry>,
    /// The inbox voice mode's calls and their items' briefs (VCP-M1f).
    pub inbox_modes: Arc<crate::voice_inbox_mode::InboxModes>,
}

impl VoiceCalls {
    pub fn new(config: &crate::config::VoiceCallServerConfig) -> Arc<Self> {
        let rings = RingStore::new(config.ring_timeout());
        let engine = VoiceEngine::new(
            config.engine_url.clone(),
            config.engine_token.clone(),
            Arc::clone(&rings),
        );
        Arc::new(Self {
            rings,
            engine,
            surfaces: Arc::new(crate::voice_surfaces::SurfaceRegistry::default()),
            inbox_modes: Arc::new(crate::voice_inbox_mode::InboxModes::default()),
        })
    }
}

/// The brief and questions the engine prepares a call with.
#[derive(Debug, Clone, Default)]
pub struct EngineBrief {
    pub brief: Option<String>,
    /// The talker's summary of the brief; the engine uses the brief when absent.
    pub summary: Option<String>,
    /// The brief's identifiers: the call's STT prompt.
    pub identifiers: Vec<String>,
    pub questions: Vec<String>,
}

/// The bridge (module docs).
#[derive(Debug)]
pub struct VoiceEngine {
    url: Option<Arc<str>>,
    token: Option<Arc<str>>,
    rings: Arc<RingStore>,
    /// Ring id → the control of its engine connection, while it rings.
    pending: Mutex<HashMap<String, mpsc::Sender<Control>>>,
    calls: Mutex<HashMap<String, Arc<EngineCall>>>,
    ended_calls: Mutex<VecDeque<String>>,
    watching: OnceLock<()>,
    /// The inbox's change signal, shared with every call
    /// ([`Self::attach_change_signal`]).
    changed: Arc<OnceLock<Arc<tokio::sync::Notify>>>,
}

impl VoiceEngine {
    pub fn new(url: Option<Arc<str>>, token: Option<Arc<str>>, rings: Arc<RingStore>) -> Arc<Self> {
        Arc::new(Self {
            url,
            token,
            rings,
            pending: Mutex::new(HashMap::new()),
            calls: Mutex::new(HashMap::new()),
            ended_calls: Mutex::new(VecDeque::new()),
            watching: OnceLock::new(),
            changed: Arc::new(OnceLock::new()),
        })
    }

    pub fn configured(&self) -> bool {
        self.url.is_some()
    }

    /// Hands the engine the inbox's change signal, once: a verdict kept or
    /// answered then wakes the inbox's readers. Later calls are no-ops.
    pub fn attach_change_signal(&self, signal: Arc<tokio::sync::Notify>) {
        let _ = self.changed.set(signal);
    }

    /// The tenant's verdicts that wait to be confirmed, each with its call's
    /// id and title, the oldest first: the `call_verdict` inbox items
    /// (`specs/Inbox-Prioritization.md` § Inbox Items). The hub keeps them
    /// with its answered calls, in memory.
    pub fn verdicts_to_confirm(&self, tenant: &str) -> Vec<(String, String, CallVerdict)> {
        let calls: Vec<Arc<EngineCall>> = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|call| call.tenant == tenant)
            .cloned()
            .collect();
        let mut waiting: Vec<(String, String, CallVerdict)> = calls
            .iter()
            .flat_map(|call| {
                call.verdicts()
                    .into_iter()
                    .filter(|verdict| verdict.state == VerdictState::ToConfirm)
                    .map(|verdict| (call.call_id.clone(), call.title.clone(), verdict))
            })
            .collect();
        waiting.sort_by(|a, b| a.2.written_at.cmp(&b.2.written_at).then(a.0.cmp(&b.0)));
        waiting
    }

    /// The answered call `call_id` of `tenant`.
    pub fn call(&self, tenant: &str, call_id: &str) -> Option<Arc<EngineCall>> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(call_id)
            .filter(|call| call.tenant == tenant)
            .cloned()
    }

    /// A ring started: with an engine configured, connect and prepare it.
    pub fn prepare(self: &Arc<Self>, tenant: &str, ring: &Ring, brief: EngineBrief) {
        let Some(url) = self.url.clone() else {
            return;
        };
        self.watch();
        let (control, receiver) = mpsc::channel(QUEUE);
        self.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(ring.ring_id.clone(), control);
        let prepare = json!({
            "type": "prepare",
            "kind": match ring.kind {
                crate::voice_rings::RingKind::UrgentCall => "urgent",
                crate::voice_rings::RingKind::CallRequest => "call_request",
            },
            "title": ring.title,
            "situation": ring.situation,
            "why_now": ring.why_now,
            "questions": brief.questions,
            "summary": brief.summary,
            "identifiers": brief.identifiers,
            // No audio is kept for a product call until the operator decides
            // (call-surfaces question 3, § 4).
            "record": { "keep_audio": false },
            // The engine needs a brief; a ring published without one is
            // briefed with what it rang with.
            "brief": brief.brief.unwrap_or_else(|| format!("# Call brief: {}\n\n{}\n", ring.title, ring.situation)),
        });
        let engine = Arc::downgrade(self);
        let tenant = tenant.to_string();
        let ring_id = ring.ring_id.clone();
        let token = self.token.clone();
        tokio::spawn(async move {
            run_connection(engine, url, token, tenant, ring_id, prepare, receiver).await;
        });
    }

    /// Follows the ring ends: binds an answered ring's connection to its
    /// call, hangs up any other. Started with the first prepared ring.
    fn watch(self: &Arc<Self>) {
        if self.watching.set(()).is_err() {
            return;
        }
        let engine = Arc::downgrade(self);
        let mut changes = self.rings.changes();
        tokio::spawn(async move {
            loop {
                let change = match changes.recv().await {
                    Ok(change) => change,
                    Err(broadcast::error::RecvError::Lagged(missed)) => {
                        tracing::warn!(missed, "the call engine bridge missed ring changes");
                        continue;
                    }
                    Err(broadcast::error::RecvError::Closed) => return,
                };
                let Some(engine) = engine.upgrade() else {
                    return;
                };
                engine.on_ring_change(change).await;
            }
        });
    }

    /// A ring that ended another way than an answer: its engine call is
    /// hung up. An answered one was bound already ([`Self::bind_answered`]).
    async fn on_ring_change(&self, change: TenantRingEvent) {
        let RingEvent::RingEnded {
            ring_id, outcome, ..
        } = change.event
        else {
            return;
        };
        if outcome == RingOutcome::Answered {
            return;
        }
        let control = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&ring_id);
        if let Some(control) = control {
            let _ = control.send(Control::Hangup("declined")).await;
        }
    }

    /// The answer to `ring_id` won: its engine connection is bound to the
    /// call the answer opened, before the answer's response is sent, so the
    /// call's routes find it at once.
    pub async fn bind_answered(&self, tenant: &str, ring_id: &str) {
        let control = self
            .pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(ring_id);
        let Some(control) = control else { return };
        let Some(answered) = self.rings.answered(tenant, ring_id) else {
            let _ = control.send(Control::Hangup("declined")).await;
            return;
        };
        let call = EngineCall::new(answered, Some(control.clone()), Arc::clone(&self.changed));
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(call.call_id.clone(), Arc::clone(&call));
        if control.send(Control::Bind(Arc::clone(&call))).await.is_err() {
            // The engine's connection ended while the call rang: the call
            // ends at once, and says why.
            call.push(CallFrame {
                event: "ended".into(),
                data: json!({ "reason": "engine_unavailable" }),
            });
            call.finish();
            self.forget_ended(&call.call_id);
            return;
        }
        Self::hang_up_without_media(&call);
    }

    /// An inbox voice mode call (`POST /api/v1/voice/inbox-mode`,
    /// `crate::voice_inbox_mode`): it never rings, since turning the mode on
    /// is the answer (`specs/WebUI-PRD.md` WCALL-AREQ6). The engine is
    /// connected at `{engine_url}/calls/{callId}` and sent `prepare`, and
    /// the call is bound to `answered`'s surface at once; as for an
    /// answered ring, the engine is told `answer` only when that surface's
    /// media socket attaches. `None` without an engine configured.
    pub fn start_inbox(
        self: &Arc<Self>,
        answered: crate::voice_rings::AnsweredCall,
        prepare: Value,
    ) -> Option<Arc<EngineCall>> {
        let url = self.url.clone()?;
        let (control, receiver) = mpsc::channel(QUEUE);
        let call = EngineCall::new(answered, Some(control.clone()), Arc::clone(&self.changed));
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(call.call_id.clone(), Arc::clone(&call));
        // Queued before the connection reads its controls, so the engine's
        // first events already reach the call; an engine that cannot be
        // reached ends it as `engine_unavailable` (`fail_pending`).
        if control.try_send(Control::Bind(Arc::clone(&call))).is_err() {
            return None;
        }
        let engine = Arc::downgrade(self);
        let tenant = call.tenant.clone();
        let call_id = call.call_id.clone();
        let token = self.token.clone();
        tokio::spawn(async move {
            run_connection(engine, url, token, tenant, call_id, prepare, receiver).await;
        });
        Self::hang_up_without_media(&call);
        Some(call)
    }

    /// A surface that answers and never attaches its media leaves the
    /// engine's call unanswered; it is hung up after
    /// [`MEDIA_ATTACH_TIMEOUT`].
    fn hang_up_without_media(call: &Arc<EngineCall>) {
        let weak = Arc::downgrade(call);
        tokio::spawn(async move {
            tokio::time::sleep(MEDIA_ATTACH_TIMEOUT).await;
            let Some(call) = weak.upgrade() else { return };
            if !call.media_attached.load(Ordering::SeqCst) && !call.is_done() {
                // Its `ended` (client_closed) follows from the engine.
                tracing::info!(call_id = %call.call_id, "the answering surface never connected its audio");
                call.hang_up("client_closed").await;
            }
        });
    }

    fn forget_ended(&self, call_id: &str) {
        let mut ended = self.ended_calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        ended.push_back(call_id.to_string());
        while ended.len() > ENDED_CALLS_KEPT {
            if let Some(old) = ended.pop_front() {
                self.calls
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&old);
            }
        }
    }
}

/// The engine's event, as the call's event stream names it; `None` for what
/// the stream does not carry. `brain` and `finding` are the thinking
/// assistant's activity (`assistant`); audio diagnostics go to the surface.
fn stream_frame(mut value: Value) -> Option<CallFrame> {
    let kind = value.get("type").and_then(Value::as_str)?.to_owned();
    if let Some(object) = value.as_object_mut() {
        object.remove("type");
    }
    let event = match kind.as_str() {
        "state" | "transcript" | "timing" | "decision" | "open" | "item" | "item_done"
        | "ended" | "verdict" => kind,
        "brain" => "assistant".to_string(),
        "finding" => {
            if let Some(object) = value.as_object_mut() {
                object.insert("state".into(), json!("reported"));
            }
            "assistant".to_string()
        }
        _ => return None,
    };
    Some(CallFrame { event, data: value })
}

async fn run_connection(
    engine: Weak<VoiceEngine>,
    url: Arc<str>,
    token: Option<Arc<str>>,
    tenant: String,
    ring_id: String,
    prepare: Value,
    mut control: mpsc::Receiver<Control>,
) {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;

    let address = format!("{}/calls/{}", url.trim_end_matches('/'), ring_id);
    let mut request = match address.as_str().into_client_request() {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(%address, %error, "the call engine's address is not a WebSocket URL");
            fail_pending(engine, &mut control).await;
            return;
        }
    };
    if let Some(token) = &token {
        match format!("Bearer {token}").parse() {
            Ok(value) => {
                request.headers_mut().insert(
                    tokio_tungstenite::tungstenite::http::header::AUTHORIZATION,
                    value,
                );
            }
            Err(_) => {
                tracing::warn!("the call engine's token is not a valid header value");
                fail_pending(engine, &mut control).await;
                return;
            }
        }
    }
    let connected =
        tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(request)).await;
    let mut socket = match connected {
        Ok(Ok((socket, _))) => socket,
        Ok(Err(error)) => {
            tracing::warn!(%address, %error, "the call engine could not be reached");
            fail_pending(engine, &mut control).await;
            return;
        }
        Err(_) => {
            tracing::warn!(%address, "the call engine did not answer in time");
            fail_pending(engine, &mut control).await;
            return;
        }
    };
    if socket.send(Message::Text(prepare.to_string())).await.is_err() {
        fail_pending(engine, &mut control).await;
        return;
    }
    let mut bound: Option<Arc<EngineCall>> = None;
    let mut ended_seen = false;
    // The opening's state as the engine last reported it, and, once the
    // engine is told to answer, when it was and whether the opening was
    // ready then: the first audio after it is the call's `first_audio`.
    let mut opening_ready = false;
    let mut answered: Option<(std::time::Instant, bool)> = None;
    let mut first_audio_measured = false;
    loop {
        tokio::select! {
            frame = socket.next() => {
                match frame {
                    Some(Ok(Message::Text(text))) => {
                        let Ok(value) = serde_json::from_str::<Value>(&text) else { continue };
                        match value.get("type").and_then(Value::as_str) {
                            Some("warming") if bound.is_none() => {
                                let ready = value.get("state").and_then(Value::as_str) == Some("ready");
                                opening_ready = ready && value.get("opening").and_then(Value::as_str) == Some("ready");
                                if let Some(engine) = engine.upgrade() {
                                    engine.rings.set_readiness(&tenant, &ring_id, ready, opening_ready);
                                }
                            }
                            Some("pong") => {
                                if let Some(call) = &bound {
                                    call.to_surface(ToSurface::Text(text));
                                }
                            }
                            Some("done") => break,
                            Some("verdict") => {
                                if let Some(call) = &bound {
                                    let frame = call.keep_verdict(&value);
                                    call.push(frame);
                                }
                            }
                            Some("error") => {
                                tracing::warn!(ring_id, message = ?value.get("message"), "the call engine reported an error");
                            }
                            _ => {
                                if let (Some(call), Some(frame)) = (&bound, stream_frame(value)) {
                                    ended_seen |= frame.event == "ended";
                                    call.push(frame);
                                }
                            }
                        }
                    }
                    Some(Ok(Message::Binary(pcm))) => {
                        if let Some(call) = &bound {
                            call.to_surface(ToSurface::Audio(pcm));
                            if let (Some((at, prepared)), false) = (answered, first_audio_measured) {
                                first_audio_measured = true;
                                call.push(CallFrame {
                                    event: "timing".into(),
                                    data: json!({
                                        "turn": 0,
                                        "what": "first_audio",
                                        "secs": (at.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
                                        "prepared": prepared,
                                    }),
                                });
                            }
                        }
                    }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                }
            }
            command = control.recv() => {
                let sent = match command {
                    Some(Control::Bind(call)) => { bound = Some(call); Ok(()) }
                    Some(Control::Answer) => {
                        answered = Some((std::time::Instant::now(), opening_ready));
                        socket.send(Message::Text(json!({ "type": "answer" }).to_string())).await
                    }
                    Some(Control::Hangup(reason)) => socket.send(Message::Text(json!({ "type": "hangup", "reason": reason }).to_string())).await,
                    Some(Control::Audio(pcm)) => socket.send(Message::Binary(pcm)).await,
                    Some(Control::Text(text)) => socket.send(Message::Text(text)).await,
                    // Nobody holds this call any more (a ring the hub forgot).
                    None => { let _ = socket.close(None).await; break; }
                };
                if sent.is_err() { break; }
            }
        }
    }
    if bound.is_none() {
        // The engine went away while the call rang: it cannot be taken here
        // now. An answer that still comes ends at once (`bind_answered`).
        if let Some(engine) = engine.upgrade() {
            engine.rings.set_readiness(&tenant, &ring_id, false, false);
        }
    }
    if let Some(call) = bound {
        if !ended_seen {
            call.push(CallFrame {
                event: "ended".into(),
                data: json!({ "reason": "transport_lost" }),
            });
        }
        call.finish();
        if let Some(engine) = engine.upgrade() {
            engine.forget_ended(&call.call_id);
        }
    }
}

/// The engine could not be reached for a ring: if it is answered anyway, its
/// call ends at once, and says why.
async fn fail_pending(engine: Weak<VoiceEngine>, control: &mut mpsc::Receiver<Control>) {
    drop(engine);
    while let Some(command) = control.recv().await {
        if let Control::Bind(call) = command {
            call.push(CallFrame {
                event: "ended".into(),
                data: json!({ "reason": "engine_unavailable" }),
            });
            call.finish();
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The engine's written verdict `n`, with `text`.
    fn written(n: u64, text: &str) -> Value {
        json!({ "type": "verdict", "n": n, "state": "written", "text": text })
    }

    /// An engine frame for a verdict the user answered changes nothing, and is
    /// not dropped silently: a warning names the call, the verdict and the
    /// text the engine wrote.
    #[tracing_test::traced_test]
    #[test]
    fn an_engine_rewrite_of_an_answered_verdict_is_warned_about() {
        let call = EngineCall::for_test(
            "c1",
            vec![CallVerdict::for_test(
                1,
                VerdictState::Confirmed,
                "Decision 1",
            )],
        );
        let frame = call.keep_verdict_for_test(&written(1, "Rewritten 1"));
        assert_eq!(frame.data["text"], "Decision 1");
        assert_eq!(frame.data["state"], "confirmed");
        assert_eq!(call.verdicts()[0].text.as_deref(), Some("Decision 1"));
        logs_assert(|lines: &[&str]| {
            lines
                .iter()
                .any(|line| {
                    line.contains("WARN")
                        && line.contains("c1")
                        && line.contains("Rewritten 1")
                        && line.contains("rewrote an answered verdict")
                })
                .then_some(())
                .ok_or_else(|| format!("no warning about the rewrite in {lines:?}"))
        });
    }

    /// Each engine rewrite of a verdict the user has not answered is a new
    /// revision of it, which a confirm must name (`answer_verdict`).
    #[test]
    fn a_rewrite_of_a_verdict_to_confirm_is_a_new_revision() {
        let call = EngineCall::for_test("c1", Vec::new());
        let first = call.keep_verdict_for_test(&written(1, "Decision 1"));
        assert_eq!(first.data["revision"], 1, "{}", first.data);
        let second = call.keep_verdict_for_test(&written(1, "Revised 1"));
        assert_eq!(second.data["revision"], 2, "{}", second.data);
        assert_eq!(second.data["text"], "Revised 1");
        // Another verdict has its own revisions.
        let other = call.keep_verdict_for_test(&written(2, "Decision 2"));
        assert_eq!(other.data["revision"], 1, "{}", other.data);
    }

    #[test]
    fn engine_events_are_named_as_the_call_stream_names_them() {
        let frame =
            stream_frame(json!({ "type": "brain", "turn": 2, "state": "asked", "question": "q" }))
                .expect("carried");
        assert_eq!(frame.event, "assistant");
        assert_eq!(
            frame.data,
            json!({ "turn": 2, "state": "asked", "question": "q" })
        );
        let frame =
            stream_frame(json!({ "type": "finding", "turn": 2, "text": "t" })).expect("carried");
        assert_eq!(frame.event, "assistant");
        assert_eq!(frame.data["state"], "reported");
        let frame =
            stream_frame(json!({ "type": "ended", "reason": "user_requested" })).expect("carried");
        assert_eq!(frame.event, "ended");
        assert!(stream_frame(json!({ "type": "hello" })).is_none());
        assert!(stream_frame(json!({ "no": "type" })).is_none());
    }
}
