// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **recorder-driven** native-TUI question pipe (Agent-Question-Automation
//! M12).
//!
//! `ah agent record` is the production native-TUI control point: it wraps the
//! `ah <agent>` command under a PTY it OWNS, observes the agent's terminal
//! output through vt100, and can inject keystrokes through the PTY writer. This
//! module hooks that observe+inject loop into the runner-agnostic pipe
//! primitives ([`ah_agents::native_tui_question`]) so a question the agent
//! renders directly on its terminal becomes a first-class parked
//! `agentQuestion` that AH answers — exactly like the ACP path, but for the
//! native TUI most users actually run agents in.
//!
//! The flow, driven from the recorder's event loop
//! (`crates/ah-tui/src/record.rs`):
//!
//! 1. **Observe** — every `PtyEvent::Data` chunk is fed into [`RecorderQuestionPipe::observe`],
//!    accumulating a rolling window of the agent's terminal output.
//! 2. **Detect readiness (on settle)** — once the terminal output settles (the
//!    recorder debounces on `PtyEvent::Data`), [`RecorderQuestionPipe::on_settled`]
//!    emulates the rolling bytes through vt100 — sized to the recorder's ACTUAL
//!    PTY geometry ([`RecorderQuestionPipe::resize`]), so detection is
//!    **screen-size-adaptive** — and runs the agent's recognizer
//!    ([`recognize_from_bytes`]). The recognizer's job is **readiness**: "a
//!    question is now rendered and awaiting input", so we inject at the right
//!    moment — and later **confirmation** that the selection landed.
//! 3. **Park** — a rendered question is surfaced as `SessionAwaitingInput` +
//!    `SessionEvent::AgentQuestion`, which the recorder forwards to the daemon so
//!    the AH session UI (interactive) and the analytics see the blocking
//!    question. The question **content** (prompt / options / kind) is taken from
//!    the **proxy's upfront tool-call signal** when available
//!    ([`RecorderQuestionPipe::set_proxy_question`]) — the proxy sees the exact
//!    `request_user_input` / `AskUserQuestion` tool call at t0, BEFORE the agent
//!    renders it (see `specs/AHR-Event-Fusion.md`) — and is therefore the
//!    authoritative source. When no proxy signal is present (e.g. a real agent
//!    not behind our proxy) the pipe FALLS BACK to the screen-recognized content
//!    ([`recognized_to_contract`]).
//! 4. **Answer** — in unattended `--auto-answer` mode the pipe resolves the
//!    answer locally (the recommended / focused option — the Manager's
//!    consent-boundary choice for the native path) and drives it; in interactive
//!    mode the human answer arrives through [`RecorderQuestionPipe::deliver_answer`]
//!    (surfaced by the M6/M7 cards keyed off the emitted `AgentQuestion`).
//! 5. **Inject + confirm** — the answering keystrokes ([`drive`] →
//!    [`keystrokes_to_bytes`]) are written into the recorder's PTY writer, and on
//!    the next settle the re-read screen is checked with
//!    [`QuestionDriver::confirm_landed`].
//! 6. **Resume** — on confirmation the pipe emits `SessionResumed{deliverer}`
//!    (a Manager release counts as one `manager_resume` prevented halt) and
//!    un-parks so the SAME real agent continues.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_agents::native_tui_question::{
    ScreenSize, answer_to_question_spec, recognize_from_bytes, recognized_to_contract,
    screen_from_bytes, target_focus_index,
};
use ah_rest_api_contract::types::{
    SessionAgentQuestionKind, SessionAgentQuestionOption, SessionDeliverer, SessionEvent,
};
use ah_scenario_format::QuestionSpec;
use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::tui::{
    QuestionDriver, RecognizedKind, RecognizedQuestion, drive, keystrokes_to_bytes,
};
use tracing::{debug, warn};

/// Shared PTY writer handle the recorder hands to the pipe for keystroke
/// injection. This is the exact same `Arc<Mutex<Option<Box<dyn Write + Send>>>>`
/// the recorder holds in `RecordingSession::pty_writer` (via `take_writer`), so
/// the pipe injects through the identical INPUT path production uses.
pub type SharedPtyWriter = Arc<Mutex<Option<Box<dyn Write + Send>>>>;

/// Maximum bytes of terminal output the pipe retains for screen emulation.
///
/// A settled question screen is at most a couple of KiB; keeping a bounded
/// rolling window is enough to emulate the current screen while bounding memory
/// on a long-running recording.
const ROLLING_WINDOW_BYTES: usize = 32 * 1024;

/// How long the pipe waits for the agent's redraw to confirm an injected answer
/// landed before it makes the current park retryable (the real agent repaints
/// asynchronously after receiving the keystrokes).
const CONFIRM_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// The authoritative question content the LLM API proxy extracted from the
/// tool call BEFORE the agent rendered it (the "earliest signal" in
/// `specs/AHR-Event-Fusion.md`).
///
/// The proxy sees the exact `request_user_input` / `AskUserQuestion` / … tool
/// use (prompt, options, kind, `tool_use_id`) at t0 — so this, not the
/// screen-scraper, is the source of truth for what the agent is asking. The
/// recognizer is left to do only readiness + confirmation against the terminal.
#[derive(Debug, Clone)]
pub struct ProxyQuestion {
    /// The tool-use id correlating this content with the rendered question.
    pub tool_use_id: String,
    /// The contract question kind the proxy extracted.
    pub kind: SessionAgentQuestionKind,
    /// The exact prompt text the proxy extracted from the tool call.
    pub prompt: String,
    /// The exact option list the proxy extracted (empty for free-form /
    /// confirmation).
    pub options: Vec<SessionAgentQuestionOption>,
}

impl ProxyQuestion {
    /// Build from the recorder's decoded `QuestionAsked` notification (the proxy
    /// upfront signal). `options_json` is the JSON array of
    /// `{ id?, label, description? }` objects the proxy extracted from the tool
    /// call.
    pub fn from_question_event(data: &ah_core::expected_events_client::QuestionEventData) -> Self {
        use ah_core::expected_events_client::question_kinds;
        let kind = match data.kind {
            question_kinds::MULTI_CHOICE => SessionAgentQuestionKind::MultiChoice,
            question_kinds::CONFIRMATION => SessionAgentQuestionKind::Confirmation,
            question_kinds::FREE_FORM => SessionAgentQuestionKind::FreeForm,
            _ => SessionAgentQuestionKind::SingleChoice,
        };
        let options = serde_json::from_slice::<Vec<serde_json::Value>>(&data.options_json)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|opt| {
                let label = opt.get("label").and_then(|v| v.as_str())?.to_string();
                Some(SessionAgentQuestionOption {
                    id: opt.get("id").and_then(|v| v.as_str()).map(|s| s.to_string()),
                    label,
                    description: opt
                        .get("description")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                    preview: None,
                    recommended: None,
                })
            })
            .collect();
        Self {
            tool_use_id: data.tool_use_id_str().unwrap_or_default().to_string(),
            kind,
            prompt: data.prompt_str().unwrap_or_default().to_string(),
            options,
        }
    }
}

/// State of the recorder-driven question pipe.
enum PipeState {
    /// No question is parked; each settle runs detection.
    Idle,
    /// A question was recognized and parked; awaiting an answer (interactive
    /// mode waits for [`RecorderQuestionPipe::deliver_answer`]).
    Parked {
        request: String,
        recognized: RecognizedQuestion,
    },
    /// An answer was injected; awaiting the re-read screen to confirm it landed.
    Confirming {
        recognized: RecognizedQuestion,
        spec: Box<QuestionSpec>,
        deliverer: SessionDeliverer,
        deadline: Instant,
    },
}

/// The recorder-driven native-TUI question pipe.
///
/// Construct with [`RecorderQuestionPipe::new`], feed PTY output through
/// [`RecorderQuestionPipe::observe`], and call [`RecorderQuestionPipe::on_settled`]
/// once the terminal output has settled. The returned [`SessionEvent`]s are
/// forwarded to the daemon by the recorder.
pub struct RecorderQuestionPipe {
    /// The agent identity that selects the native-TUI recognizer.
    agent: QuestionAgent,
    /// The PTY input path used to inject answering keystrokes.
    pty_writer: SharedPtyWriter,
    /// Whether the Manager answers unattended (`--auto-answer`). When `false`
    /// the pipe parks and waits for a human answer via [`Self::deliver_answer`].
    auto_answer: bool,
    /// Rolling window of the most-recent terminal output bytes.
    buffer: Vec<u8>,
    /// Current pipe state.
    state: PipeState,
    /// Monotonic counter used to mint a correlation `request` id per park.
    request_seq: u64,
    /// Last recorder clock stamp; disambiguates same-millisecond lifecycle events.
    last_settle_timestamp: u64,
    /// The session id this pipe belongs to (used to namespace request ids).
    session_id: String,
    /// The emulated terminal geometry — the recorder's ACTUAL PTY size, updated
    /// on `PtyEvent::Resize` via [`Self::resize`]. Threaded into the vt100
    /// emulation so recognition is screen-size-adaptive (no fixed 80x24).
    size: ScreenSize,
    /// The authoritative question content the proxy extracted upfront, if it has
    /// arrived. Consumed on the next park; when absent the pipe falls back to
    /// screen-recognized content.
    pending_proxy: Option<ProxyQuestion>,
}

impl RecorderQuestionPipe {
    /// Construct a pipe for `agent`, injecting through `pty_writer`.
    ///
    /// `auto_answer` selects the unattended Manager path (the recommended option
    /// is chosen and driven automatically); when `false` the pipe parks and
    /// waits for a human answer delivered through [`Self::deliver_answer`].
    pub fn new(
        agent: QuestionAgent,
        pty_writer: SharedPtyWriter,
        auto_answer: bool,
        session_id: impl Into<String>,
        size: ScreenSize,
    ) -> Self {
        Self {
            agent,
            pty_writer,
            auto_answer,
            buffer: Vec::with_capacity(ROLLING_WINDOW_BYTES),
            state: PipeState::Idle,
            request_seq: 0,
            last_settle_timestamp: 0,
            session_id: session_id.into(),
            size,
            pending_proxy: None,
        }
    }

    /// The agent identity this pipe recognizes questions for.
    pub fn agent(&self) -> QuestionAgent {
        self.agent
    }

    /// Update the emulated terminal geometry to the recorder's current PTY size.
    ///
    /// Called by the recorder on `PtyEvent::Resize` so the vt100 emulation stays
    /// matched to whatever geometry the agent is painting into. Subsequent
    /// detection/confirmation runs at the new size.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        self.size = ScreenSize::new(cols, rows);
    }

    /// Supply the authoritative question content the LLM API proxy extracted
    /// from the tool call BEFORE the agent rendered it (the earliest signal).
    ///
    /// Stored until the next park; the pipe then emits the proxy's exact prompt /
    /// options / kind rather than the screen-scraped content. The recognizer is
    /// still used for readiness (when to inject) and confirmation (the selection
    /// landed).
    pub fn set_proxy_question(&mut self, question: ProxyQuestion) {
        debug!(
            tool_use_id = %question.tool_use_id,
            prompt = %question.prompt,
            "received authoritative question content from proxy upfront signal"
        );
        self.pending_proxy = Some(question);
    }

    /// Whether a question is currently parked (recognized, awaiting an answer or
    /// its confirmation).
    pub fn is_parked(&self) -> bool {
        !matches!(self.state, PipeState::Idle)
    }

    /// Whether the agent's **current** screen shows a question the recognizer
    /// knows — read now, from the rolling window, without parking it or
    /// changing any state.
    ///
    /// TUI injection (Agent Notification Channel M6) asks this immediately
    /// before it types: keystrokes typed while a question or an approval is on
    /// screen would answer it. Parking runs only on a debounced settle, so a
    /// question that has just been painted may not be parked yet; this closes
    /// that window.
    pub fn question_on_screen(&self) -> bool {
        self.is_parked() || recognize_from_bytes(self.agent, &self.buffer, self.size).is_some()
    }

    /// Feed a chunk of the agent's terminal output into the rolling window.
    ///
    /// Called from the recorder loop on every `PtyEvent::Data`.
    pub fn observe(&mut self, data: &[u8]) {
        self.buffer.extend_from_slice(data);
        if self.buffer.len() > ROLLING_WINDOW_BYTES {
            let overflow = self.buffer.len() - ROLLING_WINDOW_BYTES;
            self.buffer.drain(..overflow);
        }
    }

    /// Settle a recorder frame with monotonically increasing Unix milliseconds.
    /// The recorder uses this on both debounce and safety-tick paths so a fast
    /// answer cannot tie its question after REST/SSE reorder the event copies.
    pub fn on_settled(&mut self) -> Vec<SessionEvent> {
        let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
        self.last_settle_timestamp = now.max(self.last_settle_timestamp.saturating_add(1));
        self.on_settled_at(self.last_settle_timestamp)
    }

    /// Drive the pipe once the terminal output has settled.
    ///
    /// Returns the [`SessionEvent`]s the recorder should forward to the daemon
    /// (the park's `SessionAwaitingInput` + `AgentQuestion`, and — on a confirmed
    /// answer — `SessionResumed`). Injection into the PTY happens as a side
    /// effect through the shared writer.
    fn on_settled_at(&mut self, now: u64) -> Vec<SessionEvent> {
        match std::mem::replace(&mut self.state, PipeState::Idle) {
            PipeState::Idle => self.settle_idle(now),
            PipeState::Parked { request, .. } => self.settle_parked(request, now),
            PipeState::Confirming {
                recognized,
                spec,
                deliverer,
                deadline,
            } => self.settle_confirming(recognized, spec, deliverer, deadline, now),
        }
    }

    /// Idle-state settle: detect a question and, if found, park it (and, in
    /// auto-answer mode, immediately drive the resolved answer).
    fn settle_idle(&mut self, now: u64) -> Vec<SessionEvent> {
        // Readiness: the recognizer signals that a question is now rendered on
        // the terminal and awaiting input (screen-size-adaptive). It is NOT the
        // source of the question content when the proxy has supplied it.
        let Some(recognized) = recognize_from_bytes(self.agent, &self.buffer, self.size) else {
            return Vec::new();
        };
        self.request_seq += 1;
        let request = format!("{}:native-question:{}", self.session_id, self.request_seq);

        // Content: the proxy's upfront tool-call signal is authoritative when
        // present; otherwise fall back to the screen-recognized content.
        let (kind, options, prompt) = match self.pending_proxy.take() {
            Some(proxy) => {
                debug!(
                    request = %request,
                    tool_use_id = %proxy.tool_use_id,
                    "using authoritative proxy question content for park"
                );
                (proxy.kind, proxy.options, proxy.prompt)
            }
            None => {
                let (kind, options) = recognized_to_contract(&recognized);
                (kind, options, recognized.prompt.clone())
            }
        };

        debug!(
            request = %request,
            prompt = %prompt,
            auto_answer = self.auto_answer,
            "native-TUI question rendered on settled screen; parking"
        );

        // Park: surface the blocking question so the session UI + analytics see
        // it. `SessionAwaitingInput` opens the wait, `AgentQuestion` carries the
        // first-class question payload — the same pair the ACP park emits.
        let events = vec![
            SessionEvent::session_awaiting_input(request.clone(), now),
            SessionEvent::agent_question(request.clone(), kind, prompt, &options, now),
        ];

        if self.auto_answer {
            // Unattended Manager path: resolve the consent-boundary answer and
            // drive it immediately.
            if let Some(answer) = auto_answer_for(&recognized) {
                match self.inject_answer(&recognized, &answer) {
                    Ok(spec) => {
                        self.state = PipeState::Confirming {
                            recognized,
                            spec: Box::new(spec),
                            deliverer: SessionDeliverer::Manager,
                            deadline: Instant::now() + CONFIRM_TIMEOUT,
                        };
                        return events;
                    }
                    Err(e) => {
                        warn!(error = %e, "failed to inject auto-answer keystrokes; leaving parked");
                    }
                }
            } else {
                debug!("auto-answer has no resolvable option for question; leaving parked");
            }
        }

        // Interactive (or un-resolvable auto-answer): stay parked for a human.
        self.state = PipeState::Parked {
            request,
            recognized,
        };
        events
    }

    /// Parked-state settle (interactive path): the question is surfaced and the
    /// pipe is waiting for an answer. A local human viewing the recorder's
    /// session UI answers the agent's TUI directly with their own keyboard
    /// (input → PTY), so on a settle where the question has advanced off screen
    /// the pipe records an unattributed continuation. When the question is still on
    /// screen the park is refreshed from the current focus and visible options; an out-of-band answer can still
    /// arrive through [`Self::deliver_answer`].
    fn settle_parked(&mut self, request: String, now: u64) -> Vec<SessionEvent> {
        let Some(recognized) = recognize_from_bytes(self.agent, &self.buffer, self.size) else {
            // Disappearance alone does not prove a human answered: the agent
            // may cancel the question or redraw ordinary output over it. Retire
            // the park with unknown attribution: a direct terminal answer and
            // a withdrawn question are indistinguishable at this boundary.
            debug!("parked native-TUI question advanced off screen without a delivered answer");
            self.buffer.clear();
            self.state = PipeState::Idle;
            return vec![SessionEvent::session_resumed(
                SessionDeliverer::Unknown,
                now,
            )];
        };
        self.state = PipeState::Parked {
            request,
            recognized,
        };
        Vec::new()
    }

    /// Confirming-state settle: check whether the injected answer landed on the
    /// re-read screen; emit `SessionResumed` and un-park on confirmation.
    fn settle_confirming(
        &mut self,
        recognized: RecognizedQuestion,
        spec: Box<QuestionSpec>,
        deliverer: SessionDeliverer,
        deadline: Instant,
        now: u64,
    ) -> Vec<SessionEvent> {
        if self.confirm_landed(&recognized, &spec) {
            debug!("native-TUI answer confirmed on re-read screen; resuming");
            // Clear the rolling window so the just-answered screen is not
            // re-detected as a new question.
            self.buffer.clear();
            self.state = PipeState::Idle;
            return vec![SessionEvent::session_resumed(deliverer, now)];
        }
        if Instant::now() >= deadline {
            warn!(
                prompt = %recognized.prompt,
                "native-TUI answer not confirmed before deadline; allowing retry"
            );
            self.state = PipeState::Parked {
                request: format!("{}:native-question:{}", self.session_id, self.request_seq),
                recognized: recognize_from_bytes(self.agent, &self.buffer, self.size)
                    .unwrap_or(recognized),
            };
            return Vec::new();
        }
        // Not yet confirmed and still within the deadline: keep waiting.
        self.state = PipeState::Confirming {
            recognized,
            spec,
            deliverer,
            deadline,
        };
        Vec::new()
    }

    /// Deliver a human answer to the currently-parked question (interactive
    /// path). Injects the answering keystrokes and transitions to confirmation.
    ///
    /// Returns `true` when a question was parked and the keystrokes were
    /// injected; `false` when nothing was parked.
    pub fn deliver_answer(&mut self, answer: &str) -> bool {
        let state = std::mem::replace(&mut self.state, PipeState::Idle);
        let PipeState::Parked { recognized, .. } = state else {
            self.state = state;
            return false;
        };
        match self.inject_answer(&recognized, answer) {
            Ok(spec) => {
                self.state = PipeState::Confirming {
                    recognized,
                    spec: Box::new(spec),
                    deliverer: SessionDeliverer::Human,
                    deadline: Instant::now() + CONFIRM_TIMEOUT,
                };
                true
            }
            Err(e) => {
                warn!(error = %e, "failed to inject human answer keystrokes");
                // Re-park so the answer can be retried.
                self.state = PipeState::Parked {
                    request: format!("{}:native-question:{}", self.session_id, self.request_seq),
                    recognized,
                };
                false
            }
        }
    }

    /// Compute and inject the answering keystrokes for `answer` against
    /// `recognized`. Returns the shaped [`QuestionSpec`] (used later to confirm
    /// the selection landed).
    fn inject_answer(
        &self,
        recognized: &RecognizedQuestion,
        answer: &str,
    ) -> std::io::Result<QuestionSpec> {
        let spec = answer_to_question_spec(recognized, answer);
        if let Some(labels) = &spec.expected_answer.option_labels {
            if labels.is_empty()
                || labels.iter().any(|label| target_focus_index(recognized, label).is_none())
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "the requested option is no longer visible; retry from the terminal",
                ));
            }
        }
        let bytes = keystrokes_to_bytes(&drive(recognized, &spec));
        self.write_pty(&bytes)?;
        Ok(spec)
    }

    /// Write raw bytes into the recorder's PTY writer (the injection seam).
    fn write_pty(&self, bytes: &[u8]) -> std::io::Result<()> {
        let mut guard = self
            .pty_writer
            .lock()
            .map_err(|_| std::io::Error::other("PTY writer mutex poisoned"))?;
        match guard.as_mut() {
            Some(writer) => {
                writer.write_all(bytes)?;
                writer.flush()?;
                Ok(())
            }
            None => Err(std::io::Error::other(
                "no PTY writer available for injection",
            )),
        }
    }

    /// Re-read the settled screen and confirm the delivered answer took effect:
    /// for a choice list, [`QuestionDriver::confirm_landed`] verifies the cursor
    /// landed on the target option; a question no longer on screen (the agent
    /// accepted the answer and advanced) is likewise treated as confirmed.
    fn confirm_landed(&self, recognized: &RecognizedQuestion, spec: &QuestionSpec) -> bool {
        let parser = screen_from_bytes(&self.buffer, self.size);
        let driver = QuestionDriver::new(self.agent);
        // The question advanced off-screen -> the answer was accepted.
        if driver.detect(parser.screen()).is_none() {
            return true;
        }
        // Still on screen: for a choice answer, confirm the cursor landed on the
        // intended option; other kinds are treated as not-yet-confirmed.
        match target_focus_index(recognized, spec_answer_label(spec).as_deref().unwrap_or("")) {
            Some(idx) => driver.confirm_landed(parser.screen(), idx),
            None => false,
        }
    }
}

/// The unattended Manager answer for a recognized question: the recommended /
/// focused option for a choice, and an approval for a confirmation. Free-form
/// questions have no defaulted answer (returns `None` — the pipe stays parked
/// for a human).
fn auto_answer_for(recognized: &RecognizedQuestion) -> Option<String> {
    match &recognized.kind {
        RecognizedKind::Choice { options, .. } => {
            if options.is_empty() {
                return None;
            }
            // Prefer the focused option (the cursor's current row), else the
            // first option — the consent-boundary "recommended" choice.
            let chosen = options.iter().find(|o| o.focused).or_else(|| options.first())?;
            Some(chosen.label.clone())
        }
        RecognizedKind::Confirmation => Some("yes".to_string()),
        RecognizedKind::FreeForm => None,
    }
}

/// The single target option label for a choice answer spec, used to confirm the
/// cursor landed on the intended option.
fn spec_answer_label(spec: &QuestionSpec) -> Option<String> {
    spec.expected_answer.option_labels.as_ref().and_then(|l| l.first().cloned())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Codex single-choice screen with the cursor on option 2 (Session
    /// cookies). Auto-answer selects the focused option and drives it.
    const CODEX_FRAME: &[u8] =
        b"Which auth method?\r\n\r\n  1. JWT (Recommended)\r\n\xe2\x80\xba 2. Session cookies\r\n\r\nPress arrows to move\r\n";

    /// A post-answer screen where the agent redrew a fresh screen (clear +
    /// home) after accepting the selection — the question has advanced off
    /// screen, which is how the driver confirms the answer landed.
    const CODEX_ANSWERED: &[u8] =
        b"\x1b[2J\x1b[HThanks - implementing the selected authentication.\r\n";

    fn shared_writer() -> (SharedPtyWriter, Arc<Mutex<Vec<u8>>>) {
        let sink = Arc::new(Mutex::new(Vec::new()));
        struct SinkWriter(Arc<Mutex<Vec<u8>>>);
        impl Write for SinkWriter {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let writer: Box<dyn Write + Send> = Box::new(SinkWriter(Arc::clone(&sink)));
        (Arc::new(Mutex::new(Some(writer))), sink)
    }

    #[test]
    fn auto_answer_parks_injects_and_resumes() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            true,
            "sess-auto".to_string(),
            ScreenSize::default(),
        );

        // Observe the question screen and settle: parks + injects the answer.
        pipe.observe(CODEX_FRAME);
        let events = pipe.on_settled_at(1000);
        // Park emits SessionAwaitingInput + AgentQuestion.
        assert_eq!(events.len(), 2, "park must emit awaiting-input + question");
        assert!(matches!(events[0], SessionEvent::SessionAwaitingInput(_)));
        match &events[1] {
            SessionEvent::AgentQuestion(q) => {
                assert_eq!(q.prompt, b"Which auth method?");
            }
            other => panic!("expected AgentQuestion, got {other:?}"),
        }
        assert!(pipe.is_parked(), "pipe parks awaiting confirmation");

        // The focused option is "Session cookies" (row 2). Cursor already there,
        // so the driver just confirms with Enter (`\r`) — no arrow movement.
        let injected = sink.lock().unwrap().clone();
        assert_eq!(
            injected, b"\r",
            "cursor already on focused option; Enter only"
        );

        // The agent accepts the selection and advances the screen.
        pipe.observe(CODEX_ANSWERED);
        let events = pipe.on_settled_at(2000);
        assert_eq!(events.len(), 1, "confirmation resumes the session");
        match &events[0] {
            SessionEvent::SessionResumed(r) => {
                assert_eq!(r.deliverer, SessionDeliverer::Manager);
            }
            other => panic!("expected SessionResumed(Manager), got {other:?}"),
        }
        assert!(!pipe.is_parked(), "pipe un-parks after confirmation");
    }

    #[test]
    fn human_path_parks_then_delivers_a_different_option() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            false, // interactive: wait for a human answer
            "sess-human".to_string(),
            ScreenSize::default(),
        );

        pipe.observe(CODEX_FRAME);
        let events = pipe.on_settled_at(10);
        assert_eq!(events.len(), 2, "park emits awaiting-input + question");
        assert!(pipe.is_parked());
        // No keystrokes injected yet — waiting on the human.
        assert!(
            sink.lock().unwrap().is_empty(),
            "no injection before answer"
        );

        // A human picks option 1 (JWT). The cursor is on option 2, so the driver
        // moves up one (`\x1b[A`) then confirms (`\r`).
        assert!(pipe.deliver_answer("JWT (Recommended)"));
        let injected = sink.lock().unwrap().clone();
        assert_eq!(injected, b"\x1b[A\r", "move up to option 1, then Enter");

        pipe.observe(CODEX_ANSWERED);
        let events = pipe.on_settled_at(20);
        match events.as_slice() {
            [SessionEvent::SessionResumed(r)] => {
                assert_eq!(r.deliverer, SessionDeliverer::Human);
            }
            other => panic!("expected a single SessionResumed(Human), got {other:?}"),
        }
    }

    #[test]
    fn wrapped_tool_output_never_parks_or_injects_an_answer() {
        let output = include_str!(
            "../../ah-scenario-format/tests/golden-screens/codex_negative_wrapped_checks.screen"
        )
        .replace('\n', "\r\n");
        for auto_answer in [false, true] {
            let (writer, sink) = shared_writer();
            let mut pipe = RecorderQuestionPipe::new(
                QuestionAgent::Codex,
                writer,
                auto_answer,
                "sess-output",
                ScreenSize::default(),
            );
            pipe.observe(output.as_bytes());
            assert!(pipe.on_settled_at(10).is_empty());
            assert!(!pipe.is_parked());
            assert!(sink.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn recorder_question_events_are_stamped_in_milliseconds() {
        let (writer, _) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            false,
            "timestamp-test",
            ScreenSize::default(),
        );
        pipe.observe(CODEX_FRAME);
        let before = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap();
        let events = pipe.on_settled();
        let after = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap();
        assert_eq!(events.len(), 2);
        let SessionEvent::AgentQuestion(question) = &events[1] else {
            panic!("question");
        };
        assert!((before..=after).contains(&question.timestamp));
        pipe.observe(CODEX_ANSWERED);
        let resumed = pipe.on_settled();
        let [SessionEvent::SessionResumed(event)] = resumed.as_slice() else {
            panic!("resume");
        };
        assert!(event.timestamp > question.timestamp);
        assert_eq!(event.deliverer, SessionDeliverer::Unknown);
    }

    #[test]
    fn parked_codex_question_survives_numbered_transcript() {
        for transcript in ["1. Tests fail\r\n2. Lint fails\r\n", "7): Check failed\r\n"] {
            let (writer, sink) = shared_writer();
            let mut pipe = RecorderQuestionPipe::new(
                QuestionAgent::Codex,
                writer,
                false,
                "sess-resize",
                ScreenSize::default(),
            );
            pipe.observe(CODEX_FRAME);
            assert_eq!(pipe.on_settled_at(10).len(), 2);
            pipe.observe(b"\x1b[2J\x1b[H");
            pipe.observe(transcript.as_bytes());
            pipe.observe(CODEX_FRAME);
            assert!(pipe.on_settled_at(20).is_empty(), "{transcript}");
            assert!(pipe.is_parked());
            assert!(sink.lock().unwrap().is_empty());
        }
    }

    #[test]
    fn disappearing_question_does_not_credit_a_human_answer() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            false,
            "sess-withdrawn",
            ScreenSize::default(),
        );
        pipe.observe(CODEX_FRAME);
        assert_eq!(pipe.on_settled_at(10).len(), 2);
        pipe.observe(CODEX_ANSWERED);
        let events = pipe.on_settled_at(20);
        assert!(!pipe.is_parked());
        assert!(sink.lock().unwrap().is_empty());
        assert!(
            matches!(events.as_slice(), [SessionEvent::SessionResumed(r)]
            if r.deliverer == SessionDeliverer::Unknown)
        );
    }

    #[test]
    fn no_question_no_events() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            true,
            "sess".to_string(),
            ScreenSize::default(),
        );
        pipe.observe(b"just some normal agent output, nothing to answer\r\n");
        assert!(pipe.on_settled_at(1).is_empty());
        assert!(!pipe.is_parked());
    }

    /// The pipe detects readiness at a NON-80x24 geometry once the recorder has
    /// resized it, and it parks + drives correctly. A tall PTY paints the
    /// question well below row 24; the sized emulation still sees it.
    #[test]
    fn resized_pipe_parks_and_confirms_on_tall_screen() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            true,
            "sess-tall".to_string(),
            ScreenSize::default(),
        );
        pipe.resize(120, 50);

        // Push the question near the bottom of a 50-row terminal.
        let mut frame = Vec::new();
        for _ in 0..40 {
            frame.extend_from_slice(b"\r\n");
        }
        frame.extend_from_slice(CODEX_FRAME);

        pipe.observe(&frame);
        let events = pipe.on_settled_at(1000);
        assert_eq!(
            events.len(),
            2,
            "park emits awaiting-input + question at 120x50"
        );
        match &events[1] {
            SessionEvent::AgentQuestion(q) => assert_eq!(q.prompt, b"Which auth method?"),
            other => panic!("expected AgentQuestion, got {other:?}"),
        }
        assert_eq!(
            sink.lock().unwrap().clone(),
            b"\r",
            "Enter confirms focused option"
        );

        pipe.observe(CODEX_ANSWERED);
        let events = pipe.on_settled_at(2000);
        match events.as_slice() {
            [SessionEvent::SessionResumed(r)] => assert_eq!(r.deliverer, SessionDeliverer::Manager),
            other => panic!("expected SessionResumed(Manager), got {other:?}"),
        }
    }

    /// When the proxy supplies authoritative content, the parked `AgentQuestion`
    /// carries the PROXY's prompt/options — not the screen-scraped text — while
    /// the recognizer still provides readiness (park) and drives the answer.
    #[test]
    fn proxy_content_is_authoritative_for_park() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            true,
            "sess-proxy".to_string(),
            ScreenSize::default(),
        );
        pipe.set_proxy_question(ProxyQuestion {
            tool_use_id: "auth_method".to_string(),
            kind: SessionAgentQuestionKind::SingleChoice,
            prompt: "Proxy: pick the authentication strategy".to_string(),
            options: vec![
                SessionAgentQuestionOption {
                    id: Some("jwt".to_string()),
                    label: "JWT (Recommended)".to_string(),
                    description: Some("Stateless".to_string()),
                    preview: None,
                    recommended: Some(true),
                },
                SessionAgentQuestionOption {
                    id: Some("cookies".to_string()),
                    label: "Session cookies".to_string(),
                    description: None,
                    preview: None,
                    recommended: Some(false),
                },
            ],
        });

        pipe.observe(CODEX_FRAME);
        let events = pipe.on_settled_at(1000);
        assert_eq!(events.len(), 2, "park emits awaiting-input + question");
        match &events[1] {
            SessionEvent::AgentQuestion(q) => {
                // The PROXY prompt/options win over the screen-scraped ones.
                assert_eq!(q.prompt, b"Proxy: pick the authentication strategy");
                let options_json = String::from_utf8(q.options_json.clone()).unwrap();
                assert!(
                    options_json.contains("JWT (Recommended)"),
                    "proxy options carried through: {options_json}"
                );
                assert!(
                    options_json.contains("Stateless"),
                    "proxy option description carried through: {options_json}"
                );
            }
            other => panic!("expected AgentQuestion, got {other:?}"),
        }
    }
}
