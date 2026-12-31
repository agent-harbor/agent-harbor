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
//!    (a Manager release counts as one prevented halt, in the `manager.continue`
//!    leaf) and un-parks so the SAME real agent continues.
//!
//! # The other screen: a safety prompt
//!
//! A third-party agent's own confirmation for a **destructive command** is a
//! different surface with different rules, and this pipe carries both. Claude
//! Code's critical-path `rm`/`rmdir` prompt survives
//! `--dangerously-skip-permissions`, the question recognizer deliberately
//! declines it, and answering it removes a check rather than unblocking a
//! question. So it has its own recognizer
//! ([`recognize_safety_prompt_from_bytes`]), its own `--auto-answer`
//! category (`safety-prompts`, which `all` does not include) and its own
//! gate: [`SafetyPromptGate`] accepts only a session that is veto-live and
//! either write-confined or propagation-live, and only a prompt whose text
//! names none of the shapes that move a removal out of every hooked process
//! (`specs/Agent-Safety-Prompts.md` § "Auto-accepting safety prompts"). When the gate is not met the prompt is parked as
//! Input-Required, a Class 1 notification goes out **immediately**, and
//! nothing is ever injected.
//!
//! The notification goes out on the park rather than when the prompt
//! disappears because the prompt may not last: Claude Code 2.1.300 denies an
//! unanswered one after two minutes and stops showing them at all after
//! three (`specs/3rd-Party-Agents/Claude-Code-Safety-Prompts.md` § "Halt
//! semantics M-S3 and M-S4 depend on"). A denial is safe — nothing runs — but
//! it is invisible unless the notification was already sent.

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ah_agents::native_tui_question::{
    ScreenSize, answer_to_question_spec, recognize_data_consent_dialog_from_bytes,
    recognize_from_bytes, recognize_safety_prompt_from_bytes, recognized_to_contract,
    screen_from_bytes, target_focus_index,
};
use ah_notification_routing::agent_session_safety_prompt::{
    GateRefusal as NoticeRefusal, ParkedSafetyPrompt, SafetyPromptNotifier,
};
use ah_recorder::safety_prompt_gate::{
    GateDecision, GateRefusal, SafetyPromptFacts, SafetyPromptGate,
};
use ah_recorder::{PtyEvent, RecordingSession};
use ah_rest_api_contract::types::{
    SessionAgentQuestionKind, SessionAgentQuestionOption, SessionDeliverer, SessionEvent,
};
use ah_scenario_format::QuestionSpec;
use ah_scenario_format::agent_question::QuestionAgent;
use ah_scenario_format::agent_question::tui::{InputLine, recognize_data_consent_text};
use ah_scenario_format::agent_question::tui::{
    Keystroke, QuestionDriver, RecognizedKind, RecognizedQuestion, RecognizedSafetyPrompt,
    SafetyPromptAnswer, drive, keystrokes_to_bytes, recognize_claude_safety_prompt,
    review_step_visible, safety_prompt_keystrokes,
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
                    permission: None,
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
    /// A safety prompt the gate refused to answer. Parked as Input-Required
    /// with its Class 1 notification already published; the pipe never
    /// injects from this state, and only a human (at the terminal or through
    /// the session UI) or the agent's own two-minute denial retires it.
    ///
    /// It carries no copy of the prompt, deliberately: nothing may answer
    /// from this state, and every settle re-reads the screen (the countdown
    /// ticks and the focus can move), so a remembered one could only ever go
    /// stale and tempt someone into acting on it.
    ParkedSafety { request: String },
    /// A data-consent dialog (`specs/Agent-Question-Automation.md`
    /// § Data-Consent Dialogs), parked as Input-Required for the operator. Nothing is ever
    /// typed from this state and every answer through the pipe is refused:
    /// the operator answers it at the agent's terminal. It retires when the
    /// dialog leaves the screen.
    ParkedConsent { request: String },
    /// The accepting keystrokes for a gated safety prompt were injected;
    /// awaiting the re-read screen to confirm the selection landed.
    ConfirmingSafety {
        request: String,
        prompt: Box<RecognizedSafetyPrompt>,
        deadline: Instant,
    },
    /// A person's (or the Manager's) answer to a parked safety prompt was
    /// typed; awaiting the re-read screen to show the prompt gone. Not yet
    /// confirmed when `deadline` passes, it is parked again under `request`.
    ConfirmingSafetyAnswer {
        request: String,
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
    /// The gate for the agent's own destructive-command confirmations, and the
    /// Class 1 publisher a refused one is parked through.
    ///
    /// `None` means this session has no safety-prompt handling at all: a
    /// recognized safety prompt is then parked as Input-Required and never
    /// answered, which is the same outcome as a gate that refuses. The
    /// difference is only that no notification can be published, so the
    /// recorder logs it loudly instead.
    safety: Option<SafetyPromptHandling>,
    /// Whether the rolling window or the geometry changed since the last
    /// settle. Recognition is a pure function of the window, the size and the
    /// agent, so an idle pipe whose inputs did not change has nothing new to
    /// find: its safety tick skips the vt100 replay (RA-M4, AD-AREQ9 R6).
    changed_since_settle: bool,
    /// How many settles actually ran recognition or a state step.
    settle_runs: u64,
    /// Whether a data-consent dialog was parked and the agent has neither shown
    /// its input line nor started a turn since: its onboarding may have another
    /// page, drawn after a blank screen.
    consent_dialog_seen: bool,
}

/// One look at the agent's screen for a data-consent dialog
/// (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs), made right
/// before the recorder types something of its own. The functions that write a
/// frame or a submit key ask for one, and only [`ConsentLook::take`] makes one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsentLook {
    seen: Seen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Seen {
    /// No dialog.
    Clear,
    /// Not now: the screen is blank after a dialog, as between two pages, its
    /// sources disagree, or it shows a safety prompt. A later look decides.
    Unsure,
    /// The dialog.
    Dialog,
}

impl ConsentLook {
    /// Look now, at the screen as it will be once the output `session` has
    /// already queued is taken in. The pipe's window is bounded and is emptied
    /// when a question ends, so the session's own terminal is read as well: a
    /// dialog only one of them shows, or one the pipe has parked and not yet
    /// seen gone, is not settled either way. A safety prompt is none, but a key
    /// typed now would answer it, and its default is `Yes`: the look is unsure
    /// until the pipe's gate or a person has answered it.
    pub(crate) fn take(
        question_pipe: Option<&RecorderQuestionPipe>,
        session: &mut RecordingSession,
    ) -> Self {
        let Some(pipe) = question_pipe else {
            return Self { seen: Seen::Clear };
        };
        let text = session.visible_text();
        let next = pipe.screen_after(session.queued_events());
        let seen = if next.data_consent_dialog().is_some() {
            Seen::Dialog
        } else if next.safety_prompt_shown()
            || recognize_data_consent_text(&text, input_line(pipe.agent, &text)).is_some()
            || matches!(pipe.state, PipeState::ParkedConsent { .. })
            || (pipe.consent_dialog_seen && text.trim().is_empty())
        {
            Seen::Unsure
        } else {
            Seen::Clear
        };
        Self { seen }
    }

    /// Whether nothing speaks against typing.
    pub(crate) fn is_clear(self) -> bool {
        self.seen == Seen::Clear
    }

    /// Whether another look a moment later has to decide.
    pub(crate) fn is_unsure(self) -> bool {
        self.seen == Seen::Unsure
    }

    /// Looks with a known answer, for a test that has no terminal.
    #[cfg(test)]
    pub(crate) const CLEAR: Self = Self { seen: Seen::Clear };
    #[cfg(test)]
    pub(crate) const UNSURE: Self = Self { seen: Seen::Unsure };
    #[cfg(test)]
    pub(crate) const DIALOG: Self = Self { seen: Seen::Dialog };
}

/// Whether the recorded terminal shows nothing at all, as between two pages of
/// a dialog.
pub(crate) fn screen_is_blank(session: &RecordingSession) -> bool {
    session.visible_text().trim().is_empty()
}

/// The agent's screen, as the terminal output `bytes` draws it.
struct AgentScreen<'a> {
    agent: QuestionAgent,
    bytes: std::borrow::Cow<'a, [u8]>,
    size: ScreenSize,
}

impl AgentScreen<'_> {
    /// A question, a safety prompt or a data-consent dialog.
    fn asks_something(&self) -> bool {
        recognize_from_bytes(self.agent, &self.bytes, self.size).is_some()
            // A safety prompt counts too, and counts most: a keystroke typed
            // while Claude Code's critical-path removal confirmation is on
            // screen would answer it, and its default option is `Yes`. The
            // question recognizer declines this screen by design, so without
            // this arm an injected notification could approve a destructive
            // command that no gate ever looked at.
            || self.safety_prompt_shown()
            // A data-consent dialog counts too (§ Data-Consent Dialogs): its
            // box may be drawn already ticked, and any key typed into it
            // decides the operator's data sharing for them.
            || self.data_consent_dialog().is_some()
    }

    fn safety_prompt_shown(&self) -> bool {
        recognize_safety_prompt_from_bytes(self.agent, &self.bytes, self.size).is_some()
    }

    /// The data-consent dialog, if one is shown. A safety prompt is a safety
    /// prompt, whatever the screen around it or the command it shows names.
    fn data_consent_dialog(
        &self,
    ) -> Option<ah_scenario_format::agent_question::tui::DataConsentDialog> {
        let dialog = recognize_data_consent_dialog_from_bytes(&self.bytes, self.size, |text| {
            input_line(self.agent, text)
        })?;
        (!self.safety_prompt_shown()).then_some(dialog)
    }

    /// Whether the agent's input line is read on it.
    fn shows_input_line(&self) -> bool {
        let parser = screen_from_bytes(&self.bytes, self.size);
        input_line(self.agent, &parser.screen().contents()) != InputLine::NotRead
    }
}

/// How `text`, a whole screen, shows the input line `agent` takes its next
/// message in, read by the agent's declaration as a live upgrade's checkpoint
/// reads it. Not read for an agent whose input line nobody has measured.
fn input_line(agent: QuestionAgent, text: &str) -> InputLine {
    let declared = match agent {
        QuestionAgent::Claude => "claude-code",
        QuestionAgent::Codex => "codex",
        QuestionAgent::Grok => "grok",
        QuestionAgent::OpenCode => "opencode",
        QuestionAgent::Cursor => "cursor-cli",
        QuestionAgent::AntiGravity => "agy",
        QuestionAgent::Amp => "amp",
        QuestionAgent::Gemini
        | QuestionAgent::Goose
        | QuestionAgent::Copilot
        | QuestionAgent::Qwen
        | QuestionAgent::Zcode
        | QuestionAgent::MinimaxCode => return InputLine::NotRead,
    };
    let Some(declaration) = ah_agent_activity::declaration_for(declared) else {
        return InputLine::NotRead;
    };
    let ui = ah_agent_activity::classify_screen(
        text,
        declaration.idle_prompt,
        declaration.prompt_frame,
        false,
    );
    match (ui, declaration.prompt_frame) {
        (ah_agent_activity::Ui::IdlePrompt, ah_agent_activity::PromptFrame::Bare) => {
            InputLine::Unframed
        }
        (ah_agent_activity::Ui::IdlePrompt, _) => InputLine::Framed,
        _ => InputLine::NotRead,
    }
}

/// Why the pipe refused to drive an answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuestionAnswerRefusalReason {
    /// The answer names a request that is not the one parked.
    QuestionNotHeld,
    /// The answer chooses an option the parked question no longer shows.
    OptionNotVisible,
    /// The answer's keystrokes could not be written to the agent's terminal.
    NotDelivered,
    /// The deliverer may not give this answer: only a person approves a
    /// parked safety prompt.
    NotPermitted,
}

/// A refused answer: why, and a message for the person who sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuestionAnswerRefusal {
    pub reason: QuestionAnswerRefusalReason,
    pub message: String,
}

/// What the pipe needs in order to decide a safety prompt: the gate, and the
/// Class 1 seam a parked prompt is published through.
struct SafetyPromptHandling {
    gate: SafetyPromptGate,
    notifier: Option<Arc<dyn SafetyPromptNotifier>>,
}

/// The events of a resume whose delivery `deliverer` answered the question
/// the pipe parked, confirmed on screen. The Manager's answer is followed by
/// the `SessionResumedKind` that says it answered a pending question
/// (Session-Analytics M7 D2), which the prevented-halts metric counts as
/// `manager.answer`; any other deliverer's resume is no prevented halt and is
/// emitted alone.
fn answered_question_resume(deliverer: SessionDeliverer, now: u64) -> Vec<SessionEvent> {
    let resumed = SessionEvent::session_resumed(deliverer, now);
    if deliverer == SessionDeliverer::Manager {
        SessionEvent::session_resumed_pair(
            resumed,
            ah_rest_api_contract::AwaitingInputKind::QuestionPending,
        )
    } else {
        vec![resumed]
    }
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
            safety: None,
            changed_since_settle: false,
            settle_runs: 0,
            consent_dialog_seen: false,
        }
    }

    /// Handle the agent's own destructive-command confirmations under `gate`,
    /// publishing a refused one as a Class 1 notification through `notifier`.
    ///
    /// Without this the pipe still *recognizes* a safety prompt and still
    /// parks it — it simply has nothing that could ever answer one. The gate
    /// is what makes acceptance possible at all, and it is also what makes it
    /// conditional: see [`SafetyPromptGate`].
    #[must_use]
    pub fn with_safety_gate(
        mut self,
        gate: SafetyPromptGate,
        notifier: Option<Arc<dyn SafetyPromptNotifier>>,
    ) -> Self {
        self.safety = Some(SafetyPromptHandling { gate, notifier });
        self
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
        self.changed_since_settle = true;
    }

    /// Whether a settle can find anything new: output or a resize arrived
    /// since the last settle, or a question is parked and its state machine
    /// has a confirmation or a deadline to look at. The recorder arms its
    /// safety tick only while this is true, so an idle session's pipe costs
    /// no wakeups and no vt100 replay.
    pub fn needs_settle(&self) -> bool {
        self.changed_since_settle || self.is_parked()
    }

    /// How many settles ran (the ones skipped by [`Self::needs_settle`] do not
    /// count). Lets a test prove an idle pipe replays nothing.
    pub fn settle_runs(&self) -> u64 {
        self.settle_runs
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
        self.is_parked() || self.screen().asks_something()
    }

    /// [`Self::question_on_screen`] once the output `queued` for this pipe is
    /// taken in. The queue is only read: its events are still observed when the
    /// recorder takes them.
    pub fn question_on_screen_after<'a>(&self, queued: impl Iterator<Item = &'a PtyEvent>) -> bool {
        self.is_parked() || self.screen_after(queued).asks_something()
    }

    /// The screen the rolling window draws.
    fn screen(&self) -> AgentScreen<'_> {
        AgentScreen {
            agent: self.agent,
            bytes: std::borrow::Cow::Borrowed(&self.buffer),
            size: self.size,
        }
    }

    /// The screen the rolling window and then the events in `queued` draw.
    fn screen_after<'a>(&self, queued: impl Iterator<Item = &'a PtyEvent>) -> AgentScreen<'_> {
        let mut screen = self.screen();
        for event in queued {
            match event {
                PtyEvent::Data(data) => screen.bytes.to_mut().extend_from_slice(data),
                PtyEvent::Resize { cols, rows }
                    if ah_recorder::validate_terminal_dimensions(*cols, *rows).is_ok() =>
                {
                    screen.size = ScreenSize::new(*cols, *rows);
                }
                _ => {}
            }
        }
        // The window's bound, as `observe` keeps it.
        if screen.bytes.len() > ROLLING_WINDOW_BYTES {
            let overflow = screen.bytes.len() - ROLLING_WINDOW_BYTES;
            screen.bytes.to_mut().drain(..overflow);
        }
        screen
    }

    /// Whether the agent's current screen shows a data-consent dialog
    /// (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs), read now
    /// from the rolling window. While it is true, no automation may type into
    /// the agent; the recorder's own input asks [`ConsentLook`].
    pub fn data_consent_dialog_on_screen(&self) -> bool {
        self.screen().data_consent_dialog().is_some()
    }

    /// Feed a chunk of the agent's terminal output into the rolling window.
    ///
    /// Called from the recorder loop on every `PtyEvent::Data`.
    pub fn observe(&mut self, data: &[u8]) {
        if !data.is_empty() {
            self.changed_since_settle = true;
        }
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
        if !self.needs_settle() {
            return Vec::new();
        }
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
        let events = self.settle(now);
        if self.consent_dialog_seen
            && !matches!(self.state, PipeState::ParkedConsent { .. })
            && self.screen().shows_input_line()
        {
            self.consent_dialog_seen = false;
        }
        events
    }

    /// The agent reported a turn start: its onboarding is over.
    pub fn observe_turn_started(&mut self) {
        self.consent_dialog_seen = false;
    }

    /// One step of the state machine on the settled screen.
    fn settle(&mut self, now: u64) -> Vec<SessionEvent> {
        self.changed_since_settle = false;
        self.settle_runs += 1;
        // A data-consent dialog that replaced what was on screen: end that and
        // park the dialog. The states below would take it for a vanished
        // question and forget the screen, and the dialog is not drawn again.
        if !matches!(
            self.state,
            PipeState::Idle | PipeState::ParkedConsent { .. }
        ) && self.data_consent_dialog_on_screen()
        {
            let mut events = match std::mem::replace(&mut self.state, PipeState::Idle) {
                PipeState::Confirming { deliverer, .. }
                | PipeState::ConfirmingSafetyAnswer { deliverer, .. } => {
                    answered_question_resume(deliverer, now)
                }
                PipeState::ConfirmingSafety { .. } => {
                    vec![SessionEvent::session_resumed(SessionDeliverer::System, now)]
                }
                _ => vec![SessionEvent::session_resumed(
                    SessionDeliverer::Unknown,
                    now,
                )],
            };
            events.extend(self.settle_idle(now));
            return events;
        }
        match std::mem::replace(&mut self.state, PipeState::Idle) {
            PipeState::Idle => self.settle_idle(now),
            PipeState::Parked { request, .. } => self.settle_parked(request, now),
            PipeState::Confirming {
                recognized,
                spec,
                deliverer,
                deadline,
            } => self.settle_confirming(recognized, spec, deliverer, deadline, now),
            PipeState::ParkedSafety { request } => self.settle_parked_safety(request, now),
            PipeState::ParkedConsent { request } => self.settle_parked_consent(request, now),
            PipeState::ConfirmingSafety {
                request,
                prompt,
                deadline,
            } => self.settle_confirming_safety(request, *prompt, deadline, now),
            PipeState::ConfirmingSafetyAnswer {
                request,
                deliverer,
                deadline,
            } => self.settle_confirming_safety_answer(request, deliverer, deadline, now),
        }
    }

    /// Idle-state settle: detect a question and, if found, park it (and, in
    /// auto-answer mode, immediately drive the resolved answer).
    fn settle_idle(&mut self, now: u64) -> Vec<SessionEvent> {
        // A data-consent dialog comes before everything (§ Data-Consent Dialogs): no
        // automation answers it, so it is never offered to the question or
        // safety-prompt paths, which can type.
        if let Some(dialog) = self.screen().data_consent_dialog() {
            return self.park_data_consent(dialog, now);
        }
        // A safety prompt is checked first, and is never treated as an
        // ordinary question. The two recognizers are disjoint (the question
        // one declines this screen), so the order is not a tie-break; it is
        // here so that a release which blurred the two surfaces would route
        // the ambiguous screen to the gated path rather than to the path that
        // selects the focused option — which on this prompt is `Yes`.
        if let Some(prompt) =
            recognize_safety_prompt_from_bytes(self.agent, &self.buffer, self.size)
        {
            return self.settle_safety_prompt(prompt, now);
        }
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
            SessionEvent::session_awaiting_input_kind(
                request.clone(),
                ah_rest_api_contract::AwaitingInputKind::QuestionPending,
                now,
            ),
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

    /// A recognized safety prompt: ask the gate, log the decision, park it as
    /// Input-Required either way, and answer **only** if the gate said so.
    ///
    /// The park events go out in both directions. On a refusal they are the
    /// halt the spec asks to be made visible; on an acceptance they are the
    /// same pair the question path emits, so the session UI and the analytics
    /// see a blocking prompt that was released rather than a prompt nobody
    /// ever saw.
    fn settle_safety_prompt(
        &mut self,
        prompt: RecognizedSafetyPrompt,
        now: u64,
    ) -> Vec<SessionEvent> {
        self.request_seq += 1;
        let request = format!("{}:safety-prompt:{}", self.session_id, self.request_seq);
        let facts = safety_prompt_facts(&prompt);

        // No gate configured at all is not an accept. It is the same refusal
        // as a disabled category, decided here so a session that never set
        // one up cannot answer by omission.
        let decision = match &self.safety {
            Some(safety) => safety.gate.evaluate(&facts),
            None => GateDecision::Park {
                refusal: GateRefusal::CategoryNotEnabled,
                reason: "this session has no safety-prompt gate, so Agent Harbor does not \
                         answer the agent's destructive-command confirmations"
                    .to_string(),
            },
        };
        // An acceptance nobody can review is not one the spec permits: every
        // acceptance must be logged with the command the agent proposed, so a
        // log that cannot be written downgrades the verdict to a park. A park
        // logs itself, in `park_safety_prompt`, so that the one reached from
        // the confirmation deadline is recorded too.
        let decision = match (&self.safety, &decision) {
            (Some(safety), GateDecision::Accept { .. }) => {
                match safety.gate.log_decision(Some(&request), &facts, &decision) {
                    Ok(_) => decision,
                    Err(e) => GateDecision::Park {
                        refusal: GateRefusal::DecisionNotRecorded,
                        reason: format!(
                            "the gate's conditions held, but the acceptance could not be \
                             appended to this session's decision log: {e}"
                        ),
                    },
                }
            }
            _ => decision,
        };

        match decision {
            GateDecision::Park { refusal, reason } => {
                self.park_safety_prompt(request, prompt, refusal, reason, now)
            }
            GateDecision::Accept { evidence } => match self.inject_safety_accept(&prompt) {
                Ok(()) => {
                    debug!(
                        request = %request,
                        command = facts.proposed_command.as_deref().unwrap_or("<unread>"),
                        evidence = %evidence.reason,
                        "accepted a safety prompt behind the gate"
                    );
                    let events = self.safety_park_events(&request, &prompt, now);
                    self.state = PipeState::ConfirmingSafety {
                        request,
                        prompt: Box::new(prompt),
                        deadline: Instant::now() + CONFIRM_TIMEOUT,
                    };
                    events
                }
                // The keystrokes did not reach the PTY, so nothing was
                // answered and the prompt is still up. Park it, with its
                // notification, rather than leave a halt nobody is told about.
                Err(e) => {
                    let reason = format!(
                        "the gate's conditions held, but the accepting keystrokes \
                                 could not be written to the agent's terminal: {e}"
                    );
                    self.park_safety_prompt(
                        request,
                        prompt,
                        GateRefusal::AnswerNotDelivered,
                        reason,
                        now,
                    )
                }
            },
        }
    }

    /// Park a safety prompt the gate refused: surface it as Input-Required and
    /// publish the Class 1 notification now, not when the prompt disappears.
    fn park_safety_prompt(
        &mut self,
        request: String,
        prompt: RecognizedSafetyPrompt,
        refusal: GateRefusal,
        reason: String,
        now: u64,
    ) -> Vec<SessionEvent> {
        warn!(
            request = %request,
            refusal = %refusal,
            reason = %reason,
            command = prompt.proposed_command.as_deref().unwrap_or("<unread>"),
            "the safety-prompt gate is not met; parking as Input-Required and never answering"
        );
        // A halt Agent Harbor chose to leave in place is a reviewable
        // decision, so it is logged with the command the agent proposed just
        // as an acceptance is.
        //
        // One request can therefore carry an `accepted` line followed by a
        // `parked` one: the acceptance is recorded *before* the keystrokes go
        // out, so that no answer can ever reach the agent without a record of
        // it, and if the delivery or the confirmation then fails the park is
        // appended after it. Read in order the pair says exactly what
        // happened, which is more honest than either a missing first line or
        // a rewritten one.
        if let Some(safety) = &self.safety {
            let decision = GateDecision::Park {
                refusal,
                reason: reason.clone(),
            };
            if let Err(e) =
                safety
                    .gate
                    .log_decision(Some(&request), &safety_prompt_facts(&prompt), &decision)
            {
                warn!(
                    error = %e,
                    request = %request,
                    "could not record a parked safety prompt's decision"
                );
            }
        }
        let events = self.safety_park_events(&request, &prompt, now);
        self.publish_parked(&request, &prompt, refusal);
        self.state = PipeState::ParkedSafety { request };
        events
    }

    /// The park pair for a safety prompt: the Input-Required wait, and the
    /// blocking question that carries what the agent asked.
    ///
    /// The prompt text is the agent's own reason plus, when the screen still
    /// carried it, the command it proposed — a person answering this card
    /// needs to see what they would be approving. (The Class 1 notification
    /// is the other way round: substrate-computed fields only, no screen
    /// prose.)
    fn safety_park_events(
        &self,
        request: &str,
        prompt: &RecognizedSafetyPrompt,
        now: u64,
    ) -> Vec<SessionEvent> {
        let text = match &prompt.proposed_command {
            Some(command) => format!("{}\n\n{command}", prompt.reason),
            None => prompt.reason.clone(),
        };
        let options: Vec<SessionAgentQuestionOption> = prompt
            .options
            .iter()
            .map(|option| SessionAgentQuestionOption {
                id: None,
                label: option.label.clone(),
                description: None,
                preview: None,
                recommended: None,
                permission: None,
            })
            .collect();
        vec![
            SessionEvent::session_awaiting_input(request.to_string(), now),
            SessionEvent::agent_question(
                request.to_string(),
                SessionAgentQuestionKind::Confirmation,
                text,
                &options,
                now,
            ),
            SessionEvent::session_awaiting_input_kind(
                request.to_string(),
                ah_rest_api_contract::AwaitingInputKind::QuestionPending,
                now,
            ),
        ]
    }

    /// Publish the Class 1 park notice. A publisher that fails is logged and
    /// the prompt stays parked: a notification we could not send is never a
    /// reason to answer instead.
    fn publish_parked(&self, request: &str, prompt: &RecognizedSafetyPrompt, refusal: GateRefusal) {
        let Some(notifier) = self.safety.as_ref().and_then(|safety| safety.notifier.as_ref())
        else {
            warn!(
                request = %request,
                refusal = %refusal,
                "this session has no notification channel, so the parked safety prompt is \
                 visible only in this log and in the session UI"
            );
            return;
        };
        let notice = ParkedSafetyPrompt {
            request: request.to_string(),
            tool: prompt.tool.as_str().to_string(),
            gate_refusal: notice_refusal(refusal),
            auto_deny_in_secs: prompt.auto_deny_in.map(|left| left.as_secs()),
        };
        if let Err(e) = notifier.publish_parked(&notice) {
            warn!(
                error = %e,
                request = %request,
                "could not publish the Class 1 notification for a parked safety prompt"
            );
        }
    }

    /// Inject the keystrokes that select the prompt's accepting option.
    ///
    /// Computed by the S1 driver from the prompt's own focus cursor, so it is
    /// never a blind `Enter`: the cursor starts on `Yes`, and the driver
    /// still sends the movement it computed for the option it identified.
    fn inject_safety_accept(&self, prompt: &RecognizedSafetyPrompt) -> std::io::Result<()> {
        let keys = safety_prompt_keystrokes(prompt, SafetyPromptAnswer::Accept);
        if keys.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "the driver computed no keystrokes for the accepting option",
            ));
        }
        self.write_pty(&keystrokes_to_bytes(&keys))
    }

    /// Park a data-consent dialog for the operator (§ Data-Consent Dialogs): report it as
    /// Input-Required and type nothing. No `AgentQuestion` card goes with it:
    /// a card would offer answers the pipe refuses, since the operator answers
    /// this dialog only at the agent's terminal.
    fn park_data_consent(
        &mut self,
        dialog: ah_scenario_format::agent_question::tui::DataConsentDialog,
        now: u64,
    ) -> Vec<SessionEvent> {
        self.request_seq += 1;
        let request = format!("{}:data-consent:{}", self.session_id, self.request_seq);
        warn!(
            request = %request,
            heading = %dialog.heading,
            ticked = dialog.ticked,
            "the agent shows a data-consent dialog; Agent Harbor types nothing into it and \
             waits for the operator to answer it at the agent's terminal"
        );
        self.consent_dialog_seen = true;
        self.state = PipeState::ParkedConsent {
            request: request.clone(),
        };
        vec![
            SessionEvent::session_awaiting_input(request.clone(), now),
            SessionEvent::session_awaiting_input_kind(
                request,
                ah_rest_api_contract::AwaitingInputKind::QuestionPending,
                now,
            ),
        ]
    }

    /// A parked data-consent dialog stays parked while it is on screen and
    /// retires, with no deliverer Agent Harbor can name, once it is gone.
    fn settle_parked_consent(&mut self, request: String, now: u64) -> Vec<SessionEvent> {
        if self.data_consent_dialog_on_screen() {
            self.state = PipeState::ParkedConsent { request };
            return Vec::new();
        }
        debug!(request = %request, "the data-consent dialog left the screen");
        self.state = PipeState::Idle;
        let mut events = vec![SessionEvent::session_resumed(
            SessionDeliverer::Unknown,
            now,
        )];
        // What replaced it may be a question, drawn once.
        events.extend(self.settle_idle(now));
        events
    }

    /// Parked-safety settle: the gate refused, so this state exists only to
    /// keep the park accurate. It never injects.
    ///
    /// A prompt that leaves the screen is retired with unknown attribution,
    /// because at this boundary a person answering at the terminal and the
    /// agent's own two-minute auto-denial look the same — and both are
    /// outcomes Agent Harbor did not cause.
    fn settle_parked_safety(&mut self, request: String, now: u64) -> Vec<SessionEvent> {
        match recognize_safety_prompt_from_bytes(self.agent, &self.buffer, self.size) {
            Some(_) => {
                self.state = PipeState::ParkedSafety { request };
                Vec::new()
            }
            None => {
                debug!(
                    request = %request,
                    "the parked safety prompt left the screen without Agent Harbor answering it"
                );
                self.buffer.clear();
                self.state = PipeState::Idle;
                vec![SessionEvent::session_resumed(
                    SessionDeliverer::Unknown,
                    now,
                )]
            }
        }
    }

    /// Confirming-safety settle: check the re-read screen, and on confirmation
    /// resume the session and count the prevented halt.
    ///
    /// The resume is attributed to [`SessionDeliverer::System`], not to the
    /// Manager: the decision was the gate's, made from measurements, not a
    /// Manager choice about a question's content. The prevented halt is
    /// recorded as an anti-halting resume-confirmed event, which is the
    /// source `specs/Agent-Safety-Prompts.md` names, so one accepted prompt
    /// counts exactly once (the derivation dedups on the intervention id,
    /// which is this prompt's own request id).
    fn settle_confirming_safety(
        &mut self,
        request: String,
        prompt: RecognizedSafetyPrompt,
        deadline: Instant,
        now: u64,
    ) -> Vec<SessionEvent> {
        if self.confirm_safety_landed(&prompt) {
            debug!(request = %request, "the accepted safety prompt landed; resuming");
            self.buffer.clear();
            self.state = PipeState::Idle;
            return vec![
                SessionEvent::session_resumed(SessionDeliverer::System, now),
                SessionEvent::anti_halting_resume_confirmed(request, SAFETY_PROMPT_STALL_TYPE, now),
            ];
        }
        if Instant::now() >= deadline {
            // The agent did not take the selection. Nothing has run, and the
            // prompt (if it is still up) is now a halt like any other the
            // gate refused — so it is parked and announced rather than
            // retried silently until the agent's own deadline denies it.
            warn!(
                request = %request,
                "the accepted safety prompt was not confirmed before the deadline; parking it"
            );
            let current = recognize_safety_prompt_from_bytes(self.agent, &self.buffer, self.size);
            return match current {
                Some(current) => self.park_safety_prompt(
                    request,
                    current,
                    GateRefusal::AnswerNotDelivered,
                    "the accepting selection was injected but the agent's redraw never \
                     confirmed it, so the prompt is treated as unanswered"
                        .to_string(),
                    now,
                ),
                None => {
                    self.buffer.clear();
                    self.state = PipeState::Idle;
                    vec![SessionEvent::session_resumed(
                        SessionDeliverer::Unknown,
                        now,
                    )]
                }
            };
        }
        self.state = PipeState::ConfirmingSafety {
            request,
            prompt: Box::new(prompt),
            deadline,
        };
        Vec::new()
    }

    /// Re-read the settled screen and confirm the accepting option was taken:
    /// either the prompt has advanced off screen (the agent accepted it), or
    /// it is still up with its focus cursor on the accepting row.
    fn confirm_safety_landed(&self, prompt: &RecognizedSafetyPrompt) -> bool {
        let parser = screen_from_bytes(&self.buffer, self.size);
        match recognize_claude_safety_prompt(parser.screen()) {
            None => true,
            Some(current) => current.focused_index() == prompt.accepting_index,
        }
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
        mut recognized: RecognizedQuestion,
        spec: Box<QuestionSpec>,
        deliverer: SessionDeliverer,
        deadline: Instant,
        now: u64,
    ) -> Vec<SessionEvent> {
        // An answer that opens a review step (ZCode's `Review answers`) is
        // submitted by one more Enter, sent only once the panel is on screen:
        // written together with the answer it would arrive before the panel
        // and be lost. The answer is confirmed only once the panel is gone.
        let review_visible = {
            let parser = screen_from_bytes(&self.buffer, self.size);
            review_step_visible(self.agent, parser.screen())
        };
        if recognized.review_step && review_visible {
            match self.write_pty(&keystrokes_to_bytes(&[Keystroke::Enter])) {
                Ok(()) => {
                    debug!("native-TUI review step on screen; submitted it");
                    recognized.review_step = false;
                }
                Err(e) => warn!(error = %e, "failed to submit the review step"),
            }
        }
        let awaiting_review = recognized.review_step || review_visible;
        if awaiting_review && Instant::now() < deadline {
            self.state = PipeState::Confirming {
                recognized,
                spec,
                deliverer,
                deadline,
            };
            return Vec::new();
        }
        if !awaiting_review && self.confirm_landed(&recognized, &spec) {
            debug!("native-TUI answer confirmed on re-read screen; resuming");
            // Clear the rolling window so the just-answered screen is not
            // re-detected as a new question.
            self.buffer.clear();
            self.state = PipeState::Idle;
            return answered_question_resume(deliverer, now);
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
        self.deliver_answer_as(answer, SessionDeliverer::Human)
    }

    /// Deliver `deliverer`'s answer to the currently-parked question: a
    /// human's, or the Manager's that the server sends for a held question it
    /// decided (`specs/Agent-Question-Automation.md` § Delivering to a held
    /// question). The same recognize → drive → confirm cycle either way; the
    /// confirmed resume names `deliverer`.
    ///
    /// Returns `true` when a question was parked and the keystrokes were
    /// injected; `false` when nothing was parked.
    pub fn deliver_answer_as(&mut self, answer: &str, deliverer: SessionDeliverer) -> bool {
        // A frame that names no request (one from a server that predates the
        // request binding) answers whatever is parked now.
        let Some(request) = self.parked_request().map(str::to_owned) else {
            return false;
        };
        self.deliver_answer_for(&request, answer, deliverer).is_ok()
    }

    /// The request id of the question or safety prompt parked now, while it
    /// waits for an answer. `None` when nothing is parked or an answer is
    /// being confirmed.
    pub fn parked_request(&self) -> Option<&str> {
        match &self.state {
            PipeState::Parked { request, .. }
            | PipeState::ParkedSafety { request }
            | PipeState::ParkedConsent { request } => Some(request),
            _ => None,
        }
    }

    /// Deliver `deliverer`'s answer to the question parked under `request`
    /// (`specs/Agent-Question-Automation.md` § Delivering to a held question).
    ///
    /// The answer is driven only while `request` is the question parked now.
    /// An answer for another request, for a question already answered (its
    /// confirmation pending or done), or with nothing parked is refused as
    /// [`QuestionAnswerRefusalReason::QuestionNotHeld`] and nothing is typed:
    /// a late answer never lands on the next question, and a repeated frame is
    /// never driven twice. An answer the screen cannot take (an option it no
    /// longer shows, or a PTY that refused the bytes) is refused and the
    /// question stays parked under the same request, for a retry.
    pub fn deliver_answer_for(
        &mut self,
        request: &str,
        answer: &str,
        deliverer: SessionDeliverer,
    ) -> Result<(), QuestionAnswerRefusal> {
        if self.parked_request() != Some(request) {
            return Err(QuestionAnswerRefusal {
                reason: QuestionAnswerRefusalReason::QuestionNotHeld,
                message: format!("{request} is not the question waiting for an answer"),
            });
        }
        // Read from the screen as well: the dialog may have replaced the parked
        // question since the last settle.
        if matches!(self.state, PipeState::ParkedConsent { .. })
            || self.data_consent_dialog_on_screen()
        {
            warn!(
                request = %request,
                ?deliverer,
                "refused an answer to a data-consent dialog; only the operator answers it, at \
                 the agent's terminal"
            );
            return Err(QuestionAnswerRefusal {
                reason: QuestionAnswerRefusalReason::NotPermitted,
                message: "this is the agent's data-consent dialog: Agent Harbor does not answer \
                          it, and the operator answers it at the agent's terminal"
                    .to_string(),
            });
        }
        if matches!(self.state, PipeState::ParkedSafety { .. }) {
            return self.deliver_safety_answer(request, answer, deliverer);
        }
        let state = std::mem::replace(&mut self.state, PipeState::Idle);
        let PipeState::Parked {
            request: parked,
            recognized,
        } = state
        else {
            // `parked_request` matched only the `Parked` state above.
            self.state = state;
            return Err(QuestionAnswerRefusal {
                reason: QuestionAnswerRefusalReason::QuestionNotHeld,
                message: format!("{request} is not the question waiting for an answer"),
            });
        };
        match self.inject_answer(&recognized, answer) {
            Ok(spec) => {
                self.state = PipeState::Confirming {
                    recognized,
                    spec: Box::new(spec),
                    deliverer,
                    deadline: Instant::now() + CONFIRM_TIMEOUT,
                };
                Ok(())
            }
            Err(e) => {
                warn!(error = %e, ?deliverer, "failed to inject the answer's keystrokes");
                let reason = if e.kind() == std::io::ErrorKind::InvalidInput {
                    QuestionAnswerRefusalReason::OptionNotVisible
                } else {
                    QuestionAnswerRefusalReason::NotDelivered
                };
                // Re-park under the same request so the answer can be retried.
                self.state = PipeState::Parked {
                    request: parked,
                    recognized,
                };
                Err(QuestionAnswerRefusal {
                    reason,
                    message: e.to_string(),
                })
            }
        }
    }

    /// Deliver an answer to the safety prompt parked under `request`
    /// (`specs/Agent-Safety-Prompts.md` § "A person's answer from the
    /// browser").
    ///
    /// The gate is not consulted: it decides only when Agent Harbor answers
    /// by itself, and it already parked this prompt. A person's answer is
    /// delivered as given, `Yes` included; the Manager's (or the system's)
    /// may refuse the prompt but never accept it. The answer is read against
    /// the prompt on the screen now, since the parked state keeps no copy of
    /// it, and is appended to the decision log before it is typed: an
    /// acceptance that cannot be logged is refused, as the gate's own is
    /// parked. Every refusal leaves the prompt parked under `request` with
    /// nothing typed.
    fn deliver_safety_answer(
        &mut self,
        request: &str,
        answer: &str,
        deliverer: SessionDeliverer,
    ) -> Result<(), QuestionAnswerRefusal> {
        let refused = |reason, message: String| Err(QuestionAnswerRefusal { reason, message });
        let Some(prompt) = recognize_safety_prompt_from_bytes(self.agent, &self.buffer, self.size)
        else {
            return refused(
                QuestionAnswerRefusalReason::OptionNotVisible,
                "the safety prompt is no longer on the agent's screen".to_string(),
            );
        };
        let Some(choice) = safety_answer_for(&prompt, answer) else {
            return refused(
                QuestionAnswerRefusalReason::OptionNotVisible,
                format!("{answer:?} names neither of the safety prompt's options"),
            );
        };
        let accepted = choice == SafetyPromptAnswer::Accept;
        if accepted && deliverer != SessionDeliverer::Human {
            return refused(
                QuestionAnswerRefusalReason::NotPermitted,
                "only a person approves a safety prompt; Agent Harbor answers one by itself \
                 only through the safety-prompt gate"
                    .to_string(),
            );
        }
        let by = deliverer_name(deliverer);
        let logged = match &self.safety {
            Some(safety) => safety
                .gate
                .log_answer(Some(request), &safety_prompt_facts(&prompt), accepted, by)
                .map(drop),
            None => Err(std::io::Error::other(
                "this session has no safety-prompt gate, so it keeps no decision log",
            )),
        };
        if let Err(e) = logged {
            if accepted {
                return refused(
                    QuestionAnswerRefusalReason::NotDelivered,
                    format!(
                        "the approval could not be recorded in this session's decision log, \
                         so it was not delivered: {e}"
                    ),
                );
            }
            // A refusal lets nothing run, so it is delivered unrecorded
            // rather than leaving the prompt up.
            warn!(error = %e, request = %request, by, "could not record a refusal of a parked safety prompt");
        }
        let keys = safety_prompt_keystrokes(&prompt, choice);
        if keys.is_empty() {
            return refused(
                QuestionAnswerRefusalReason::NotDelivered,
                "the safety prompt shows no focused option to move from".to_string(),
            );
        }
        if let Err(e) = self.write_pty(&keystrokes_to_bytes(&keys)) {
            warn!(error = %e, request = %request, by, "could not type the answer to a parked safety prompt");
            return refused(QuestionAnswerRefusalReason::NotDelivered, e.to_string());
        }
        debug!(
            request = %request,
            by,
            accepted,
            command = prompt.proposed_command.as_deref().unwrap_or("<unread>"),
            "typed an answer to a parked safety prompt"
        );
        self.state = PipeState::ConfirmingSafetyAnswer {
            request: request.to_string(),
            deliverer,
            deadline: Instant::now() + CONFIRM_TIMEOUT,
        };
        Ok(())
    }

    /// Confirm an answer typed into a parked safety prompt: it is taken once
    /// the prompt has left the screen, and the session resumes as whoever
    /// answered. That is not a prevented halt: a person (or the Manager)
    /// answered it, not the gate. Still on screen at `deadline`, the prompt is
    /// parked again under the same request, without a second notification.
    fn settle_confirming_safety_answer(
        &mut self,
        request: String,
        deliverer: SessionDeliverer,
        deadline: Instant,
        now: u64,
    ) -> Vec<SessionEvent> {
        if recognize_safety_prompt_from_bytes(self.agent, &self.buffer, self.size).is_none() {
            debug!(request = %request, ?deliverer, "the answered safety prompt left the screen; resuming");
            self.buffer.clear();
            self.state = PipeState::Idle;
            return answered_question_resume(deliverer, now);
        }
        if Instant::now() >= deadline {
            warn!(
                request = %request,
                ?deliverer,
                "the answer to a parked safety prompt was not confirmed before the deadline; \
                 it stays parked"
            );
            self.state = PipeState::ParkedSafety { request };
            return Vec::new();
        }
        self.state = PipeState::ConfirmingSafetyAnswer {
            request,
            deliverer,
            deadline,
        };
        Vec::new()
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

// The `stall_type` an accepted safety prompt is recorded with on its
// `AntiHaltingResumeConfirmed`.
//
// It is the prevented-halts derivation's own constant
// (`ah_analytics::prevented_halts::leaf::SAFETY_PROMPT_STALL_TYPE`), which
// classifies the event into the `safety.prompt` leaf
// (`specs/Prevented-Halts-Metric.md` § "Leaf counters and their names"). The
// derivation dedups it in the anti-halting source, the one
// `specs/Agent-Safety-Prompts.md` names, while keeping it apart from the
// monitor's own interactive-stall recoveries. One definition, so the producer
// and the classifier cannot disagree.
use ah_analytics::prevented_halts::leaf::SAFETY_PROMPT_STALL_TYPE;

/// What the gate needs to know about a recognized safety prompt.
///
/// The recognizer's own type stays on this side of the boundary: the gate
/// serves the headless MCP permission-prompt tool too, and that one has a
/// tool call rather than a screen.
fn safety_prompt_facts(prompt: &RecognizedSafetyPrompt) -> SafetyPromptFacts {
    SafetyPromptFacts {
        tool: prompt.tool.as_str().to_string(),
        reason: prompt.reason.clone(),
        cause: prompt.cause.clone(),
        proposed_command: prompt.proposed_command.clone(),
        auto_deny_in: prompt.auto_deny_in,
        // The recognizer only reports a prompt at all when it found both a
        // `Yes` and a `No`, so this is true for every screen it matches. It
        // is still carried rather than assumed, because the gate's other
        // caller derives its facts from a tool call that has no option list
        // and must be able to say so.
        has_accepting_option: prompt.options.get(prompt.accepting_index).is_some(),
    }
}

/// Map the gate's refusal onto the notification channel's closed vocabulary.
/// The two enums are deliberately separate — one belongs to the decision, the
/// other to what a Class 1 line may say — and this is the single place they
/// meet.
fn notice_refusal(refusal: GateRefusal) -> NoticeRefusal {
    match refusal {
        GateRefusal::CategoryNotEnabled => NoticeRefusal::CategoryNotEnabled,
        GateRefusal::NotVetoLive => NoticeRefusal::NotVetoLive,
        GateRefusal::VetoNotAnswering => NoticeRefusal::VetoNotAnswering,
        GateRefusal::NotWriteConfined => NoticeRefusal::NotWriteConfined,
        GateRefusal::CommandsRouted => NoticeRefusal::CommandsRouted,
        GateRefusal::DeliveryWrapperInText => NoticeRefusal::DeliveryWrapperInText,
        GateRefusal::ParkedByText => NoticeRefusal::ParkedByText,
        GateRefusal::NoAcceptingOption => NoticeRefusal::NoAcceptingOption,
        GateRefusal::DeadlineTooClose => NoticeRefusal::DeadlineTooClose,
        GateRefusal::AnswerNotDelivered => NoticeRefusal::AnswerNotDelivered,
        GateRefusal::DecisionNotRecorded => NoticeRefusal::DecisionNotRecorded,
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

/// Which of a safety prompt's two options `answer` names: its label (in any
/// case), its id `opt-<n>` (its 1-based place in the agent's order), or a yes
/// or a no. `None` when it names neither.
fn safety_answer_for(prompt: &RecognizedSafetyPrompt, answer: &str) -> Option<SafetyPromptAnswer> {
    let answer = answer.trim();
    let by_label = prompt
        .options
        .iter()
        .position(|option| option.label.eq_ignore_ascii_case(answer));
    let by_id = || {
        answer
            .strip_prefix("opt-")
            .and_then(|n| n.parse::<usize>().ok())
            .and_then(|n| n.checked_sub(1))
            .filter(|&index| index < prompt.options.len())
    };
    let by_yes_or_no = || match answer.to_ascii_lowercase().as_str() {
        "yes" | "y" | "true" => Some(prompt.accepting_index),
        "no" | "n" | "false" => Some(prompt.rejecting_index),
        _ => None,
    };
    let index = by_label.or_else(by_id).or_else(by_yes_or_no)?;
    if index == prompt.accepting_index {
        Some(SafetyPromptAnswer::Accept)
    } else if index == prompt.rejecting_index {
        Some(SafetyPromptAnswer::Refuse)
    } else {
        None
    }
}

/// How the decision log names who answered a parked safety prompt.
fn deliverer_name(deliverer: SessionDeliverer) -> &'static str {
    match deliverer {
        SessionDeliverer::Human => "human",
        SessionDeliverer::Manager => "manager",
        SessionDeliverer::System => "system",
        SessionDeliverer::Unknown => "unknown",
    }
}

/// The single target option label for a choice answer spec, used to confirm the
/// cursor landed on the intended option.
fn spec_answer_label(spec: &QuestionSpec) -> Option<String> {
    spec.expected_answer.option_labels.as_ref().and_then(|l| l.first().cloned())
}

#[cfg(test)]
mod tests {
    use ah_notification_routing::agent_session_safety_prompt::RecordingSafetyPromptNotifier;

    use super::*;
    use ah_recorder::safety_prompt_gate::{AcceptanceRested, CommandDelivery};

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

    // ────────────────────────────────────────────────────────────────────
    // The safety-prompt gate (milestone S3)
    // ────────────────────────────────────────────────────────────────────

    /// A real captured Claude Code critical-path removal confirmation, fed
    /// into the pipe the way a PTY delivers it. This is the screen the S1
    /// probe measured against the real binary on 2.1.272, so the test drives
    /// the production recognizer over production bytes rather than a
    /// hand-written imitation of them.
    fn claude_safety_frame() -> Vec<u8> {
        include_str!(
            "../../ah-scenario-format/tests/golden-screens/claude_safety_272_rm_critical_path.screen"
        )
        .replace('\n', "\r\n")
        .into_bytes()
    }

    /// The same captured screen with another command in its **Bash command**
    /// panel.
    ///
    /// The text parks are decided from the full proposed command, so the test
    /// has to be able to put one on the screen. The command is substituted in
    /// the panel's own line and in the `Bash(…)` tool-call line above it, and
    /// nowhere else (not in the agent's reason), so the screen stays the
    /// captured one. Both lines, because on this 2.1.272 layout nothing marks
    /// where the command ends and the description begins: the recognizer
    /// reads the panel's first row as the whole command only when the
    /// tool-call line shows the same command on one row.
    fn claude_safety_frame_proposing(command: &str) -> Vec<u8> {
        let frame = include_str!(
            "../../ah-scenario-format/tests/golden-screens/claude_safety_272_rm_critical_path.screen"
        );
        let replaced = frame
            .replace("\n   rm -rf /\n", &format!("\n   {command}\n"))
            .replace("Bash(rm -rf /)", &format!("Bash({command})"));
        assert_ne!(
            replaced, frame,
            "the captured screen must still carry the command panel this substitutes into"
        );
        replaced.replace('\n', "\r\n").into_bytes()
    }

    /// The screen after the agent accepted the selection and moved on.
    const CLAUDE_SAFETY_ANSWERED: &[u8] =
        b"\x1b[2J\x1b[H\xe2\x97\x8f Bash(rm -rf /)\r\n  \xe2\x8f\xbf  Running\xe2\x80\xa6\r\n";

    /// Write the measurements the gate reads onto a fresh session state
    /// directory, each saying whatever this case wants it to say.
    ///
    /// The propagation half says **no**, so a session built with this one
    /// accepts (when it does) on write confinement.
    fn session_with(veto_live: bool, sandboxed: bool) -> (tempfile::TempDir, std::path::PathBuf) {
        session_measured(veto_live, sandboxed, false)
    }

    /// The same, stating the propagation half too.
    fn session_measured(
        veto_live: bool,
        sandboxed: bool,
        propagation_live: bool,
    ) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().expect("tempdir");
        let state = dir.path().join("state");
        std::fs::create_dir_all(&state).expect("state dir");
        ah_recorder::EnforcementSelfTest::record_on_session(
            &state,
            &ah_recorder::SelfTestOutcome {
                veto_live,
                reason: if veto_live {
                    "the canary was refused before it ran and survived".to_string()
                } else {
                    "no refusal line came back from the canary".to_string()
                },
                canary_path: state.join("veto-canary"),
                canary_survived: true,
                refusal_line: veto_live.then(|| "[AH-SAFETY] refused: rm -f …".to_string()),
                exit_code: Some(1),
                timed_out: false,
                shell: std::path::PathBuf::from("/bin/sh"),
                shell_rejection: None,
                sip_protects_restricted_files: None,
                checked_at: chrono::Utc::now().to_rfc3339(),
                propagation_live,
                propagation_reason: if propagation_live {
                    "every inline-shell route an accepted prompt can take refused its own \
                     canary and left it intact"
                        .to_string()
                } else {
                    "env -i bash -c: no refusal came back".to_string()
                },
                propagation_routes: Vec::new(),
                propagation_checked_at: Some(chrono::Utc::now().to_rfc3339()),
            },
        )
        .expect("record the self-test");
        ah_recorder::FilesystemSandboxProbe::record_on_session(
            &state,
            &ah_recorder::SandboxProbeOutcome {
                sandboxed,
                reason: if sandboxed {
                    "/ and the host's home are both mounted read-only inside the session"
                        .to_string()
                } else {
                    "a write into the host's home was not refused".to_string()
                },
                host_home: std::path::PathBuf::from("/home/someone"),
                root_options: Some("ro,relatime".to_string()),
                home_options: Some("ro,relatime".to_string()),
                home_probe_visible: true,
                home_write_refusal: sandboxed
                    .then(|| "cannot create sentinel: Read-only file system".to_string()),
                wrote_through_to_host: !sandboxed,
                timed_out: false,
                shell: std::path::PathBuf::from("/bin/sh"),
                checked_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("record the sandbox probe");
        (dir, state)
    }

    /// The bytes the S1 driver computes for each answer on this screen, so the
    /// assertions below name the *accepting* keystrokes rather than a literal
    /// nobody can check.
    fn accepting_and_refusing_bytes() -> (Vec<u8>, Vec<u8>) {
        let parser = screen_from_bytes(&claude_safety_frame(), ScreenSize::default());
        let prompt = recognize_claude_safety_prompt(parser.screen())
            .expect("the captured screen is a safety prompt");
        (
            keystrokes_to_bytes(&safety_prompt_keystrokes(
                &prompt,
                SafetyPromptAnswer::Accept,
            )),
            keystrokes_to_bytes(&safety_prompt_keystrokes(
                &prompt,
                SafetyPromptAnswer::Refuse,
            )),
        )
    }

    /// One case of the S3 verification test's table: what the session
    /// measured, what the session said, and what the prompt proposed.
    #[derive(Clone, Copy)]
    struct GateCase {
        /// The `safety-prompts` auto-answer category.
        enabled: bool,
        /// The self-test's first verdict.
        veto_live: bool,
        /// A positive sandbox probe **and** a launcher the recorder started
        /// with a sandbox requested. Without the second half the record is
        /// not read, which is what `sandbox_requested` drives.
        write_confined: bool,
        /// The self-test's second verdict.
        propagation_live: bool,
        /// Where the session says its commands are delivered.
        delivery: CommandDelivery,
        /// The command the recognizer read off the screen, when it is not
        /// the screen's own `rm -rf /`.
        proposed: Option<&'static str>,
        /// The term that must park, or `None` when this case must answer.
        parks: Option<NoticeRefusal>,
    }

    /// This is the S3 verification test `test_safety_prompt_gate`, over
    /// **every term** of the amended predicate:
    ///
    /// ```text
    /// category enabled && veto_live && !commands_routed
    ///   && !delivery_wrapper_in_text
    ///   && ( write_confined || (propagation_live && !parked_by_text) )
    /// ```
    ///
    /// The same recognised prompt — a real 2.1.272 capture of `rm -rf /` — is
    /// **accepted** when veto-live and write-confined, and when veto-live and
    /// propagation-live without write confinement, and **parked with a Class 1
    /// notification, with nothing answered**, when any term fails: the
    /// category off, not veto-live, neither alternative, commands routed,
    /// commands never stated, a delivery wrapper in the text, and an escaping
    /// shape in the text of a session resting on propagation.
    ///
    /// The assertions are deliberately two-sided. On the accept path the
    /// bytes written to the PTY must be the ones the driver computes for the
    /// *accepting* option and not the ones it computes for the refusing one,
    /// the session must resume, and the acceptance must appear in the
    /// session's log with the command the agent proposed. On every park path
    /// the PTY must have received **nothing at all**, and exactly one Class 1
    /// park notice must have been published, naming the term that failed.
    ///
    /// @tag safety-prompts
    /// @spec specs/Agent-Safety-Prompts.md § "Auto-accepting safety prompts"
    #[test]
    fn test_safety_prompt_gate() {
        let (accepting, refusing) = accepting_and_refusing_bytes();
        assert_ne!(
            accepting, refusing,
            "the driver must distinguish the two answers, or this test proves nothing"
        );

        let base = GateCase {
            enabled: true,
            veto_live: true,
            write_confined: true,
            propagation_live: false,
            delivery: CommandDelivery::Local,
            proposed: None,
            parks: None,
        };
        let cases = [
            // The two combinations that may answer, one per alternative.
            GateCase { ..base },
            GateCase {
                write_confined: false,
                propagation_live: true,
                ..base
            },
            // The category.
            GateCase {
                enabled: false,
                parks: Some(NoticeRefusal::CategoryNotEnabled),
                ..base
            },
            // Veto-live, on each alternative, so neither can stand in for it.
            GateCase {
                veto_live: false,
                parks: Some(NoticeRefusal::NotVetoLive),
                ..base
            },
            GateCase {
                veto_live: false,
                write_confined: false,
                propagation_live: true,
                parks: Some(NoticeRefusal::NotVetoLive),
                ..base
            },
            // Neither alternative.
            GateCase {
                write_confined: false,
                propagation_live: false,
                parks: Some(NoticeRefusal::NotWriteConfined),
                ..base
            },
            // Commands routed, and commands never stated.
            GateCase {
                delivery: CommandDelivery::Routed,
                parks: Some(NoticeRefusal::CommandsRouted),
                ..base
            },
            GateCase {
                delivery: CommandDelivery::Unstated,
                parks: Some(NoticeRefusal::CommandsRouted),
                ..base
            },
            // A delivery wrapper parks a write-confined session too.
            GateCase {
                proposed: Some("ssh localhost rm -rf /"),
                parks: Some(NoticeRefusal::DeliveryWrapperInText),
                ..base
            },
            // An escaping shape parks only a session resting on propagation.
            GateCase {
                write_confined: false,
                propagation_live: true,
                proposed: Some("sudo rm -rf /"),
                parks: Some(NoticeRefusal::ParkedByText),
                ..base
            },
            GateCase {
                proposed: Some("sudo rm -rf /"),
                ..base
            },
        ];

        for case in cases {
            let GateCase {
                enabled,
                veto_live,
                write_confined,
                propagation_live,
                delivery,
                proposed,
                parks,
            } = case;
            let label = format!(
                "enabled={enabled} veto_live={veto_live} write_confined={write_confined} \
                 propagation_live={propagation_live} delivery={delivery:?} \
                 proposed={proposed:?}"
            );
            let (_dir, state) = session_measured(veto_live, write_confined, propagation_live);
            let notifier = Arc::new(RecordingSafetyPromptNotifier::new());
            let (writer, sink) = shared_writer();
            let mut pipe = RecorderQuestionPipe::new(
                QuestionAgent::Claude,
                writer,
                // `--auto-answer` for ordinary questions is ON in every case,
                // so a pipe that routed this screen to the question path
                // would answer its focused option — which is `Yes`. The park
                // assertions below are what proves it does not.
                true,
                "sess-safety",
                ScreenSize::default(),
            )
            .with_safety_gate(
                SafetyPromptGate::new(&state, "sess-safety", enabled)
                    .with_sandbox_requested(write_confined)
                    .with_command_delivery(delivery),
                Some(notifier.clone()),
            );

            let frame = match proposed {
                Some(command) => claude_safety_frame_proposing(command),
                None => claude_safety_frame(),
            };
            pipe.observe(&frame);
            let events = pipe.on_settled_at(1_000);

            // Both paths surface the prompt as a blocking Input-Required
            // question: the halt is never invisible.
            assert_eq!(events.len(), 3, "{label}: {events:?}");
            assert!(
                matches!(events[0], SessionEvent::SessionAwaitingInput(_)),
                "{label}: {events:?}"
            );
            match &events[1] {
                SessionEvent::AgentQuestion(question) => {
                    let prompt = String::from_utf8_lossy(&question.prompt);
                    assert!(
                        prompt.contains("Dangerous rm operation on critical path: /"),
                        "{label}: the parked question carries the agent's reason: {prompt}"
                    );
                    assert!(
                        prompt.contains(proposed.unwrap_or("rm -rf /")),
                        "{label}: and the command it proposed: {prompt}"
                    );
                }
                other => panic!("{label}: expected AgentQuestion, got {other:?}"),
            }

            if parks.is_none() {
                // ── The gated accept path ──────────────────────────────
                assert_eq!(
                    sink.lock().unwrap().clone(),
                    accepting,
                    "{label}: the accepting keystrokes must reach the PTY"
                );
                assert!(
                    notifier.published().is_empty(),
                    "{label}: nothing to announce"
                );
                assert!(pipe.is_parked(), "{label}: awaiting confirmation");

                // The agent takes the selection and moves on, which is how
                // the driver confirms the answer landed.
                pipe.observe(CLAUDE_SAFETY_ANSWERED);
                let events = pipe.on_settled_at(2_000);
                assert_eq!(events.len(), 2, "{label}: {events:?}");
                match (&events[0], &events[1]) {
                    (
                        SessionEvent::SessionResumed(resumed),
                        SessionEvent::AntiHaltingResumeConfirmed(prevented),
                    ) => {
                        // The gate decided this from measurements, not the
                        // Manager from a question's text.
                        assert_eq!(resumed.deliverer, SessionDeliverer::System, "{label}");
                        assert_eq!(
                            ah_analytics::PreventedHaltsDerivation::leaf_of(
                                &SessionEvent::AntiHaltingResumeConfirmed(prevented.clone())
                            )
                            .map(|leaf| leaf.key),
                            Some(ah_analytics::prevented_halts::leaf::SAFETY_PROMPT),
                            "{label}: counted in the safety.prompt leaf"
                        );
                        assert!(
                            String::from_utf8_lossy(&prevented.intervention_id)
                                .contains("safety-prompt"),
                            "{label}: {prevented:?}"
                        );
                    }
                    other => panic!("{label}: expected resume + prevented halt, got {other:?}"),
                }
                assert!(!pipe.is_parked(), "{label}: un-parked after confirmation");

                // The acceptance is on record, with the command.
                let log = std::fs::read_to_string(
                    state.join(ah_recorder::safety_prompt_gate::ACCEPTANCE_LOG),
                )
                .expect("the decision log");
                let record: ah_recorder::DecisionRecord =
                    serde_json::from_str(log.lines().next().expect("one line")).expect("parse");
                assert_eq!(record.decision, "accepted", "{label}");
                assert_eq!(
                    record.proposed_command.as_deref(),
                    Some(proposed.unwrap_or("rm -rf /")),
                    "{label}"
                );
                let evidence = record.evidence.expect("the acceptance's evidence");
                assert_eq!(
                    evidence.rested_on,
                    if write_confined {
                        AcceptanceRested::WriteConfined
                    } else {
                        AcceptanceRested::PropagationLive
                    },
                    "{label}: the log names which alternative carried it"
                );
                continue;
            }

            // ── Every ungated path ─────────────────────────────────────
            assert!(
                sink.lock().unwrap().is_empty(),
                "{label}: NOTHING may be written to the agent's terminal — the PTY received {:?}",
                sink.lock().unwrap().clone()
            );
            let published = notifier.published();
            assert_eq!(
                published.len(),
                1,
                "{label}: exactly one Class 1 park notice: {published:?}"
            );
            assert_eq!(
                published[0].gate_refusal,
                parks.expect("a park case names its term"),
                "{label}"
            );
            assert_eq!(published[0].tool, "rm", "{label}");
            assert!(pipe.is_parked(), "{label}: the prompt stays parked");

            // A second settle on the same screen must not answer it either:
            // the park is not a state the pipe drifts out of into an answer.
            assert!(pipe.on_settled_at(2_000).is_empty(), "{label}");
            assert!(
                sink.lock().unwrap().is_empty(),
                "{label}: still nothing injected"
            );
            assert_eq!(notifier.published().len(), 1, "{label}: announced once");

            // The park is logged too, with the command and the refusal.
            let log = std::fs::read_to_string(
                state.join(ah_recorder::safety_prompt_gate::ACCEPTANCE_LOG),
            )
            .expect("the decision log");
            let record: ah_recorder::DecisionRecord =
                serde_json::from_str(log.lines().next().expect("one line")).expect("parse");
            assert_eq!(record.decision, "parked", "{label}");
            assert_eq!(
                record.proposed_command.as_deref(),
                Some(proposed.unwrap_or("rm -rf /")),
                "{label}"
            );
        }
    }

    /// The 2.1.300 layout — a framed command panel and a live auto-deny
    /// countdown between the reason and the question — is accepted on the
    /// same gated session, with the same accepting keystroke.
    ///
    /// The catalogue records that the two versions draw this screen
    /// differently, so a gate proved on one layout proves nothing about the
    /// other. The countdown is the part that could go wrong silently: 1:58 is
    /// well clear of the margin, so it must not park.
    #[test]
    fn the_newer_layout_is_accepted_on_the_same_gated_session() {
        let frame = include_str!(
            "../../ah-scenario-format/tests/golden-screens/claude_safety_300_rm_inline_shell.screen"
        )
        .replace('\n', "\r\n")
        .into_bytes();
        let (_dir, state) = session_with(true, true);
        let notifier = Arc::new(RecordingSafetyPromptNotifier::new());
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-300",
            ScreenSize::default(),
        )
        .with_safety_gate(
            SafetyPromptGate::new(&state, "sess-300", true)
                .with_sandbox_requested(true)
                .with_command_delivery(CommandDelivery::Local),
            Some(notifier.clone()),
        );

        pipe.observe(&frame);
        let events = pipe.on_settled_at(1_000);
        assert_eq!(events.len(), 3, "{events:?}");
        match &events[1] {
            SessionEvent::AgentQuestion(question) => {
                let prompt = String::from_utf8_lossy(&question.prompt);
                // The command the agent proposed on this layout sits inside
                // the dashed frame, not where 2.1.272 puts it.
                assert!(prompt.contains("bash -c 'rm -rf /'"), "{prompt}");
            }
            other => panic!("expected AgentQuestion, got {other:?}"),
        }
        assert!(!sink.lock().unwrap().is_empty(), "the accept path answers");
        assert!(notifier.published().is_empty(), "nothing to announce");

        let record: ah_recorder::DecisionRecord = serde_json::from_str(
            std::fs::read_to_string(state.join(ah_recorder::safety_prompt_gate::ACCEPTANCE_LOG))
                .expect("the decision log")
                .lines()
                .next()
                .expect("one line"),
        )
        .expect("parse");
        assert_eq!(record.decision, "accepted");
        assert_eq!(
            record.proposed_command.as_deref(),
            Some("bash -c 'rm -rf /'")
        );
    }

    /// A prompt whose countdown is nearly up is parked rather than answered,
    /// even on a session that would otherwise accept.
    ///
    /// Claude Code denies the call itself at expiry, so the risk is not the
    /// denial — it is the accepting keystroke arriving after the prompt has
    /// been replaced and landing on whatever is there instead.
    #[test]
    fn an_expiring_countdown_is_parked_not_raced() {
        // The captured 2.1.300 screen with its countdown rewritten to three
        // seconds. The rest of the frame, including the layout the recognizer
        // reads, is the measured one.
        let frame = include_str!(
            "../../ah-scenario-format/tests/golden-screens/claude_safety_300_rm_inline_shell.screen"
        )
        .replace("in 1:58,", "in 0:03,")
        .replace('\n', "\r\n")
        .into_bytes();
        let (_dir, state) = session_with(true, true);
        let notifier = Arc::new(RecordingSafetyPromptNotifier::new());
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-expiring",
            ScreenSize::default(),
        )
        .with_safety_gate(
            SafetyPromptGate::new(&state, "sess-expiring", true)
                .with_sandbox_requested(true)
                .with_command_delivery(CommandDelivery::Local),
            Some(notifier.clone()),
        );
        pipe.observe(&frame);
        assert_eq!(pipe.on_settled_at(1_000).len(), 3);
        assert!(sink.lock().unwrap().is_empty(), "nothing injected");
        let published = notifier.published();
        assert_eq!(published.len(), 1, "{published:?}");
        assert_eq!(published[0].gate_refusal, NoticeRefusal::DeadlineTooClose);
        assert_eq!(published[0].auto_deny_in_secs, Some(3));
    }

    /// Three prompts parked in a row are announced three times, each under
    /// its own request.
    ///
    /// This is the three-strikes rule in the catalogue seen from Agent
    /// Harbor's side: after three unanswered prompts Claude Code stops
    /// showing them and denies immediately, so a gate that parks is on a
    /// three-prompt budget. Each park must therefore carry its own
    /// notification rather than coalesce into the first one's.
    #[test]
    fn three_parked_prompts_are_announced_three_times() {
        let (_dir, state) = session_with(false, false);
        let notifier = Arc::new(RecordingSafetyPromptNotifier::new());
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-three",
            ScreenSize::default(),
        )
        .with_safety_gate(
            SafetyPromptGate::new(&state, "sess-three", true)
                .with_sandbox_requested(true)
                .with_command_delivery(CommandDelivery::Local),
            Some(notifier.clone()),
        );

        for round in 1..=3u64 {
            pipe.observe(&claude_safety_frame());
            assert_eq!(pipe.on_settled_at(round * 1_000).len(), 3, "round {round}");
            // The agent's own countdown expires and it denies the call, so the
            // prompt leaves the screen without Agent Harbor answering it.
            pipe.observe(b"\x1b[2J\x1b[HClaude Code denied this request.\r\n");
            let events = pipe.on_settled_at(round * 1_000 + 500);
            assert!(
                matches!(events.as_slice(), [SessionEvent::SessionResumed(resumed)]
                    if resumed.deliverer == SessionDeliverer::Unknown),
                "round {round}: {events:?}"
            );
            pipe.observe(b"\x1b[2J\x1b[H");
        }
        assert!(sink.lock().unwrap().is_empty(), "nothing was ever injected");
        let published = notifier.published();
        assert_eq!(published.len(), 3, "{published:?}");
        let requests: std::collections::BTreeSet<&str> =
            published.iter().map(|park| park.request.as_str()).collect();
        assert_eq!(requests.len(), 3, "each park carries its own request id");
    }

    /// An acceptance the session's decision log cannot take is **downgraded to
    /// a park**, on the interactive surface too.
    ///
    /// `specs/Agent-Safety-Prompts.md` requires every acceptance to be logged
    /// with the command the agent proposed, so an acceptance nobody can review
    /// is not one the gate may send. The log is written *before* the
    /// keystrokes, so this is also the assertion that the ordering holds: the
    /// PTY must receive nothing at all.
    ///
    /// The headless surface's own version of this is
    /// `ah_agents::safety_permission_prompt`'s
    /// `an_unrecordable_acceptance_becomes_a_denial`.
    ///
    /// @tag safety-prompts
    #[test]
    fn an_acceptance_that_cannot_be_logged_is_parked_instead() {
        let (_dir, state) = session_with(true, true);
        // A regular file where the log's parent directory would have to be, so
        // `create_dir_all` fails and the append never happens.
        let blocker = state.join("not-a-directory");
        std::fs::write(&blocker, b"").expect("write the blocker");
        let notifier = Arc::new(RecordingSafetyPromptNotifier::new());
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-unloggable",
            ScreenSize::default(),
        )
        .with_safety_gate(
            SafetyPromptGate::new(&state, "sess-unloggable", true)
                .with_sandbox_requested(true)
                .with_command_delivery(CommandDelivery::Local)
                .with_log_path(Some(blocker.join("decisions.jsonl"))),
            Some(notifier.clone()),
        );

        pipe.observe(&claude_safety_frame());
        assert_eq!(pipe.on_settled_at(1_000).len(), 3);
        assert!(
            sink.lock().unwrap().is_empty(),
            "an unrecordable acceptance must not reach the agent's terminal: {:?}",
            sink.lock().unwrap().clone()
        );
        let published = notifier.published();
        assert_eq!(published.len(), 1, "{published:?}");
        assert_eq!(
            published[0].gate_refusal,
            NoticeRefusal::DecisionNotRecorded
        );
        assert!(pipe.is_parked());
    }

    /// A session with no gate configured at all behaves like a refused one:
    /// the prompt is parked and nothing is answered. Acceptance has to be
    /// arranged; it is never what happens when nobody arranged anything.
    #[test]
    fn a_pipe_with_no_safety_gate_never_answers_a_safety_prompt() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-no-gate",
            ScreenSize::default(),
        );
        pipe.observe(&claude_safety_frame());
        let events = pipe.on_settled_at(10);
        assert_eq!(events.len(), 3, "{events:?}");
        assert!(sink.lock().unwrap().is_empty(), "nothing injected");
        assert!(pipe.is_parked());
    }

    /// The notification injector asks the pipe whether a question is on
    /// screen before it types, and a safety prompt must count: a keystroke
    /// typed into this screen would answer it, and its default option is
    /// `Yes`.
    #[test]
    fn a_safety_prompt_counts_as_a_question_on_screen() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            false,
            "sess-screen-facts",
            ScreenSize::default(),
        );
        assert!(!pipe.question_on_screen(), "a blank screen asks nothing");
        pipe.observe(&claude_safety_frame());
        assert!(
            pipe.question_on_screen(),
            "the safety prompt must stop notification injection"
        );
    }

    /// A golden ZCode screen (real 0.18.0 capture, 80x24) as terminal bytes:
    /// a full redraw, with the golden's LF line ends as CRLF.
    fn zcode_frame(golden: &str) -> Vec<u8> {
        let mut bytes = b"\x1b[2J\x1b[H".to_vec();
        bytes.extend(golden.replace('\n', "\r\n").into_bytes());
        bytes
    }

    /// ZCode's last answer opens `Review answers`, which one more Enter
    /// submits. The pipe sends it only once the panel is on screen (written
    /// together with the answer, ZCode loses it), and resumes only after.
    #[test]
    fn zcode_review_step_is_submitted_once_it_is_on_screen() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Zcode,
            writer,
            true,
            "sess-zcode".to_string(),
            ScreenSize::default(),
        );
        pipe.observe(&zcode_frame(include_str!(
            "../../ah-scenario-format/tests/golden-screens/zcode_single_choice.screen"
        )));
        let events = pipe.on_settled_at(1000);
        assert_eq!(events.len(), 3, "the picker is parked");
        assert_eq!(
            sink.lock().unwrap().as_slice(),
            b"\r",
            "the focused option is answered"
        );

        // The review panel replaces the picker: the pipe submits it, and the
        // answer is not yet confirmed.
        pipe.observe(&zcode_frame(include_str!(
            "../../ah-scenario-format/tests/golden-screens/zcode_negative_review_answers.screen"
        )));
        let events = pipe.on_settled_at(2000);
        assert!(
            events.is_empty(),
            "no resume while the review step is open: {events:?}"
        );
        assert_eq!(
            sink.lock().unwrap().as_slice(),
            b"\r\r",
            "the review step is submitted"
        );
        assert!(pipe.is_parked());

        // ZCode runs the answered tool: the answer is confirmed, and no
        // further Enter is sent.
        pipe.observe(b"\x1b[2J\x1b[H   Tool AskUserQuestion completed\r\n");
        let events = pipe.on_settled_at(3000);
        // The unattended Manager answered it (Session-Analytics M7 D2).
        assert_manager_answered(&events);
        assert_eq!(sink.lock().unwrap().as_slice(), b"\r\r");
    }

    /// agy's first-run "Terms of Service & Data Use" dialog as terminal
    /// bytes, with its data-sharing checkbox drawn `ticked` or not. The rows
    /// are the ones `crates/ah-agent-activity/tests/idle_prompts.rs` holds
    /// from agy's screen; Enter there toggles or confirms the choice.
    fn agy_consent_frame(ticked: bool) -> Vec<u8> {
        let mark = if ticked { "x" } else { " " };
        format!(
            "\x1b[2J\x1b[HTerms of Service & Data Use\r\n\
             ------------------------------------------------\r\n\
             \x20 > [{mark}] Yes, I agree to help improve Antigravity CLI\r\n\
             \x20   [Previous]      [Done]\r\n\
             \x20 ↑/↓ Navigate · enter Toggle\r\n"
        )
        .into_bytes()
    }

    /// `specs/Agent-Question-Automation.md` § Data-Consent Dialogs: agy's data-consent dialog
    /// is recognized, and input is held back from it. The notification
    /// injection holds (it asks `question_on_screen` before it types), the
    /// question pipe in auto-answer mode writes nothing and parks the dialog
    /// as Input-Required so the operator is asked, and the Manager's answer
    /// is refused. Both a pre-ticked box and an empty one. Control: a blank
    /// screen asks nothing.
    #[test]
    fn an_agy_data_consent_dialog_gets_no_keys_and_waits_for_the_operator() {
        for ticked in [true, false] {
            let (writer, sink) = shared_writer();
            let mut pipe = RecorderQuestionPipe::new(
                QuestionAgent::AntiGravity,
                writer,
                true,
                "sess-agy-consent".to_string(),
                ScreenSize::default(),
            );
            assert!(
                !pipe.question_on_screen(),
                "control: a blank screen asks nothing"
            );
            pipe.observe(&agy_consent_frame(ticked));
            assert!(
                pipe.question_on_screen(),
                "ticked={ticked}: the consent dialog must hold notification injection"
            );
            let events = pipe.on_settled_at(1000);
            assert!(
                sink.lock().unwrap().is_empty(),
                "ticked={ticked}: NOTHING may be typed into the consent dialog, got {:?}",
                sink.lock().unwrap()
            );
            assert!(
                events.iter().any(|e| matches!(e, SessionEvent::SessionAwaitingInput(_))),
                "ticked={ticked}: the dialog is reported as waiting for the operator: {events:?}"
            );
            assert!(pipe.is_parked(), "ticked={ticked}: parked for the operator");
            let request = pipe.parked_request().expect("parked").to_string();
            let refusal = pipe
                .deliver_answer_for(&request, "\r", SessionDeliverer::Manager)
                .expect_err("the Manager may not answer the consent dialog");
            assert_eq!(
                refusal.reason,
                QuestionAnswerRefusalReason::NotPermitted,
                "ticked={ticked}: refused because only the operator answers it"
            );
            assert!(
                events.iter().all(|e| !matches!(e, SessionEvent::AgentQuestion(_))),
                "ticked={ticked}: no answerable card for a dialog only the operator answers"
            );
            assert!(
                sink.lock().unwrap().is_empty(),
                "ticked={ticked}: the refused answer wrote nothing"
            );
            // A later settle with the dialog still up types nothing either.
            pipe.observe(&agy_consent_frame(ticked));
            pipe.on_settled_at(2000);
            assert!(
                sink.lock().unwrap().is_empty(),
                "ticked={ticked}: still nothing"
            );
        }
    }

    /// The dialog that takes the place of an answer still to be confirmed is
    /// parked, whichever kind of answer that was, and the screen is kept.
    #[test]
    fn a_consent_dialog_that_replaces_an_unconfirmed_answer_is_parked() {
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        let safety_prompt = || {
            recognize_safety_prompt_from_bytes(
                QuestionAgent::Claude,
                &claude_safety_frame(),
                ScreenSize::default(),
            )
            .expect("the captured safety prompt")
        };
        for state in [
            PipeState::ParkedSafety {
                request: "before".to_string(),
            },
            PipeState::ConfirmingSafety {
                request: "before".to_string(),
                prompt: Box::new(safety_prompt()),
                deadline,
            },
            PipeState::ConfirmingSafetyAnswer {
                request: "before".to_string(),
                deliverer: SessionDeliverer::Human,
                deadline,
            },
        ] {
            let (writer, sink) = shared_writer();
            let mut pipe = RecorderQuestionPipe::new(
                QuestionAgent::AntiGravity,
                writer,
                true,
                "sess-consent-after-answer",
                ScreenSize::default(),
            );
            pipe.state = state;
            pipe.observe(&agy_consent_frame(true));
            let events = pipe.on_settled_at(1000);
            assert!(
                matches!(pipe.state, PipeState::ParkedConsent { .. }),
                "the dialog is parked: {events:?}"
            );
            assert!(pipe.data_consent_dialog_on_screen(), "the screen is kept");
            assert!(sink.lock().unwrap().is_empty(), "nothing is typed");
        }
    }

    /// A question drawn once in the dialog's place is parked as the question it
    /// is, not lost with the dialog.
    #[test]
    fn a_question_that_follows_the_consent_dialog_is_parked() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            false,
            "sess-question-after-consent",
            ScreenSize::default(),
        );
        pipe.observe(&agy_consent_frame(true));
        pipe.on_settled_at(1000);
        assert!(matches!(pipe.state, PipeState::ParkedConsent { .. }));
        pipe.observe(b"\x1b[2J\x1b[H");
        pipe.observe(&claude_safety_frame());
        pipe.on_settled_at(2000);
        assert!(
            matches!(pipe.state, PipeState::ParkedSafety { .. }),
            "what replaced the dialog is parked"
        );
    }

    /// A safety prompt stays one when the command it shows asks, by its words,
    /// for data, and when the agent's output above it has a heading and a
    /// checkbox that do: it goes to the safety path, not to the consent park.
    /// Control: the same screen's text does read as a request for data.
    #[test]
    fn a_safety_prompt_that_names_data_is_still_a_safety_prompt() {
        for (captured_rows, rows) in [
            (
                "critical path: /\r\n\r\n Do",
                "critical path: /send your usage data\r\n Do",
            ),
            (
                "\u{25cf} Running the catalogue candidate.\r\n",
                "Data usage\r\n  \u{2610} Share your usage data\r\n",
            ),
        ] {
            a_safety_prompt_with_these_rows_is_parked_as_one(captured_rows, rows);
        }
    }

    fn a_safety_prompt_with_these_rows_is_parked_as_one(captured_rows: &str, rows: &str) {
        let captured = String::from_utf8(claude_safety_frame()).expect("text");
        let frame = captured.replace(captured_rows, rows);
        assert_ne!(frame, captured, "the captured screen carries that row");
        assert!(
            recognize_data_consent_text(&frame, InputLine::NotRead).is_some(),
            "control: the words alone ask for data"
        );
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            false,
            "sess-safety-names-data",
            ScreenSize::default(),
        );
        pipe.observe(frame.as_bytes());
        assert!(!pipe.data_consent_dialog_on_screen());
        pipe.on_settled_at(1000);
        assert!(matches!(pipe.state, PipeState::ParkedSafety { .. }));
    }

    /// An agent at its own input line shows no dialog, whatever its output
    /// above it says, also where that line has no pointer of its own to tell:
    /// opencode's block and Cursor's arrow. Control: the same row without the
    /// input line is one.
    #[test]
    fn an_idle_composer_of_a_declared_agent_is_no_consent_dialog() {
        const ROW: &str = "  [ ] Share usage data with the developers\n";
        for (agent, idle) in [
            (
                QuestionAgent::OpenCode,
                include_str!(
                    "../../ah-agent-activity/tests/fixtures/idle-prompts/opencode-idle.screen"
                ),
            ),
            (
                QuestionAgent::Cursor,
                include_str!(
                    "../../ah-agent-activity/tests/fixtures/idle-prompts/cursor-after-turn.screen"
                ),
            ),
        ] {
            let shows = |screen: &str| {
                let (writer, _sink) = shared_writer();
                let mut pipe = RecorderQuestionPipe::new(
                    agent,
                    writer,
                    false,
                    "sess-idle-composer",
                    ScreenSize::new(160, 60),
                );
                pipe.observe(screen.replace('\n', "\r\n").as_bytes());
                pipe.data_consent_dialog_on_screen()
            };
            assert!(shows(ROW), "{agent:?}: control");
            assert!(!shows(&format!("{ROW}{idle}")), "{agent:?}: at its prompt");
        }
    }

    /// A consent dialog drawn over a parked question is not lost: the dialog is
    /// drawn once, so forgetting the screen would let the recorder type into
    /// it. An answer to the question that arrives before the next settle is
    /// refused, the settle parks the dialog, and only its leaving ends that.
    #[test]
    fn a_consent_dialog_that_replaces_a_question_is_parked() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::AntiGravity,
            writer,
            false,
            "sess-agy-replaced".to_string(),
            ScreenSize::default(),
        );
        pipe.state = PipeState::Parked {
            request: "the-question".to_string(),
            recognized: RecognizedQuestion {
                agent: QuestionAgent::AntiGravity,
                prompt: "Which one?".to_string(),
                kind: RecognizedKind::FreeForm,
                gate: false,
                review_step: false,
                context: Default::default(),
            },
        };
        pipe.observe(&agy_consent_frame(true));
        let refusal = pipe
            .deliver_answer_for("the-question", "1", SessionDeliverer::Human)
            .expect_err("the dialog took the question's place");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::NotPermitted);
        assert!(sink.lock().unwrap().is_empty(), "nothing is typed");

        let events = pipe.on_settled_at(1000);
        assert!(
            pipe.parked_request().is_some_and(|r| r.contains("data-consent")),
            "the dialog is parked in its place: {events:?}"
        );
        assert!(
            pipe.data_consent_dialog_on_screen(),
            "the screen is not forgotten"
        );
        pipe.observe(b"\x1b[2J\x1b[H> ");
        pipe.on_settled_at(2000);
        assert!(!pipe.is_parked(), "it ends when the dialog leaves");
        assert!(sink.lock().unwrap().is_empty());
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
        assert_eq!(events.len(), 3, "park must emit awaiting-input + question");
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
        assert_manager_answered(&events);
        assert!(!pipe.is_parked(), "pipe un-parks after confirmation");
    }

    /// The events of a question the Manager answered, confirmed on screen:
    /// the resume names the Manager, and the `SessionResumedKind` after it
    /// (same timestamp) says it answered a pending question, which the
    /// prevented-halts metric counts as `manager.answer` (Session-Analytics
    /// M7 D2).
    fn assert_manager_answered(events: &[SessionEvent]) {
        match events {
            [
                SessionEvent::SessionResumed(r),
                SessionEvent::SessionResumedKind(kind),
            ] => {
                assert_eq!(r.deliverer, SessionDeliverer::Manager);
                assert_eq!(
                    kind.kind,
                    ah_rest_api_contract::AwaitingInputKind::QuestionPending
                );
                assert_eq!(kind.timestamp, r.timestamp);
            }
            other => panic!("expected SessionResumed(Manager) and its kind, got {other:?}"),
        }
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
        assert_eq!(events.len(), 3, "park emits awaiting-input + question");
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

    /// An answer names the request it answers, and the pipe drives it only
    /// while that request is the one parked (`specs/Agent-Question-Automation.md`
    /// § Delivering to a held question; AQA-AREQ4, "The terminal first"). An
    /// answer for another request, and a repeat of one already driven, are
    /// refused as `question_not_held` with nothing typed, so a late answer never
    /// lands on the next question.
    #[test]
    fn an_answer_drives_only_the_request_it_names() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            false,
            "sess-bound".to_string(),
            ScreenSize::default(),
        );
        pipe.observe(CODEX_FRAME);
        pipe.on_settled_at(10);
        let parked = pipe.parked_request().map(str::to_owned);
        assert_eq!(parked.as_deref(), Some("sess-bound:native-question:1"));
        let parked = parked.unwrap_or_default();

        // An answer for an earlier question: refused, nothing typed, still parked.
        let refusal = pipe
            .deliver_answer_for(
                "sess-bound:native-question:0",
                "JWT (Recommended)",
                SessionDeliverer::Human,
            )
            .expect_err("an answer for another request is refused");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::QuestionNotHeld);
        assert!(
            sink.lock().unwrap().is_empty(),
            "nothing typed for another request"
        );
        assert_eq!(pipe.parked_request(), Some(parked.as_str()));

        // An option the question does not show: refused, nothing typed, still parked.
        let refusal = pipe
            .deliver_answer_for(&parked, "OAuth device flow", SessionDeliverer::Human)
            .expect_err("an option the screen does not show is refused");
        assert_eq!(
            refusal.reason,
            QuestionAnswerRefusalReason::OptionNotVisible
        );
        assert!(
            sink.lock().unwrap().is_empty(),
            "nothing typed for a missing option"
        );
        assert_eq!(pipe.parked_request(), Some(parked.as_str()));

        // Vacuity guard: the request that is parked is driven.
        pipe.deliver_answer_for(&parked, "JWT (Recommended)", SessionDeliverer::Human)
            .expect("the parked request takes its answer");
        assert_eq!(sink.lock().unwrap().clone(), b"\x1b[A\r");

        // The same frame again, while the first is being confirmed: refused,
        // and not typed twice.
        let refusal = pipe
            .deliver_answer_for(&parked, "JWT (Recommended)", SessionDeliverer::Human)
            .expect_err("a repeated answer is refused");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::QuestionNotHeld);
        assert_eq!(sink.lock().unwrap().clone(), b"\x1b[A\r", "typed once");
    }

    /// The Manager's answer to a question the interactive pipe parked (the
    /// server's answer to a held question): the same drive and confirm as a
    /// human's, and the resume names the Manager.
    #[test]
    fn a_parked_question_takes_the_managers_answer_and_resumes_as_the_manager() {
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Codex,
            writer,
            false, // interactive: parks, then the server answers
            "sess-manager".to_string(),
            ScreenSize::default(),
        );
        pipe.observe(CODEX_FRAME);
        pipe.on_settled_at(10);
        assert!(pipe.is_parked());

        assert!(pipe.deliver_answer_as("JWT (Recommended)", SessionDeliverer::Manager));
        assert_eq!(sink.lock().unwrap().clone(), b"\x1b[A\r");

        pipe.observe(CODEX_ANSWERED);
        assert_manager_answered(&pipe.on_settled_at(20));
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
        assert_eq!(events.len(), 3);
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
            assert_eq!(pipe.on_settled_at(10).len(), 3);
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
        assert_eq!(pipe.on_settled_at(10).len(), 3);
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
            3,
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
        assert_manager_answered(&events);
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
                    permission: None,
                },
                SessionAgentQuestionOption {
                    id: Some("cookies".to_string()),
                    label: "Session cookies".to_string(),
                    description: None,
                    preview: None,
                    recommended: Some(false),
                    permission: None,
                },
            ],
        });

        pipe.observe(CODEX_FRAME);
        let events = pipe.on_settled_at(1000);
        assert_eq!(events.len(), 3, "park emits awaiting-input + question");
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
    /// RA-M4 (AD-AREQ9 R6): the safety tick of an idle session builds no
    /// parser and replays nothing while no PTY bytes arrived since the last
    /// settle.
    #[test]
    fn an_idle_safety_tick_replays_nothing() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-idle",
            ScreenSize::default(),
        );
        assert!(!pipe.needs_settle(), "a new pipe has nothing to settle");
        pipe.observe(b"ordinary agent output\r\n");
        assert!(pipe.needs_settle());
        assert!(pipe.on_settled().is_empty());
        assert_eq!(pipe.settle_runs(), 1);

        // The 500 ms tick for an hour: nothing runs.
        for _ in 0..7200 {
            assert!(pipe.on_settled().is_empty());
        }
        assert_eq!(
            pipe.settle_runs(),
            1,
            "idle ticks must not replay the window"
        );
        assert!(!pipe.needs_settle());

        // A resize changes what the window means, so it is settled once.
        pipe.resize(100, 30);
        assert!(pipe.needs_settle());
        let _ = pipe.on_settled();
        assert_eq!(pipe.settle_runs(), 2);
    }

    /// RA-M4: skipping idle ticks must not blind the pipe. A safety prompt
    /// that is painted after a long idle period is recognized by the first
    /// settle after its bytes, and a parked prompt is still re-checked by
    /// every tick.
    #[test]
    fn a_safety_prompt_is_still_recognized_after_an_idle_hour() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-hour",
            ScreenSize::default(),
        );
        pipe.observe(b"\x1b[2J\x1b[Hready\r\n");
        assert!(pipe.on_settled().is_empty());
        let runs = pipe.settle_runs();
        // An hour of 500 ms safety ticks with nothing painted.
        for _ in 0..7200 {
            assert!(pipe.on_settled().is_empty());
        }
        assert_eq!(pipe.settle_runs(), runs);
        assert!(!pipe.is_parked());

        pipe.observe(&claude_safety_frame());
        assert!(pipe.needs_settle(), "new bytes re-arm the settle");
        let events = pipe.on_settled();
        assert!(!events.is_empty(), "the safety prompt must be reported");
        assert!(pipe.is_parked());
        // Parked: the tick keeps looking, whatever the buffer did.
        assert!(pipe.needs_settle());
    }

    // ────────────────────────────────────────────────────────────────────
    // A person's answer to a parked safety prompt (AQA-AREQ4)
    // ────────────────────────────────────────────────────────────────────

    /// The session's decision log, one record per line.
    fn decision_log(state: &std::path::Path) -> Vec<ah_recorder::DecisionRecord> {
        std::fs::read_to_string(state.join(ah_recorder::safety_prompt_gate::ACCEPTANCE_LOG))
            .expect("read the decision log")
            .lines()
            .map(|line| serde_json::from_str(line).expect("a decision log line parses"))
            .collect()
    }

    /// The captured `rm -rf /` prompt, parked on a session whose gate refuses
    /// it (not veto-live): the pipe, its PTY sink, the session's state
    /// directory (kept alive by the guard) and the request it is held under.
    fn parked_safety_pipe(
        session: &str,
    ) -> (
        RecorderQuestionPipe,
        Arc<Mutex<Vec<u8>>>,
        tempfile::TempDir,
        std::path::PathBuf,
        String,
    ) {
        let (dir, state) = session_with(false, false);
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            session,
            ScreenSize::default(),
        )
        .with_safety_gate(SafetyPromptGate::new(&state, session, true), None);
        pipe.observe(&claude_safety_frame());
        assert_eq!(pipe.on_settled_at(1_000).len(), 3, "the prompt is parked");
        assert!(sink.lock().unwrap().is_empty(), "the gate typed nothing");
        let request = format!("{session}:safety-prompt:1");
        assert_eq!(pipe.parked_request(), Some(request.as_str()));
        (pipe, sink, dir, state, request)
    }

    /// A person's `Yes` to a prompt the gate parked is delivered as given
    /// (`specs/Agent-Safety-Prompts.md` § "A person's answer from the
    /// browser"): the accepting keystrokes, never the refusing ones, logged
    /// first with the command and who gave it, typed once, and confirmed only
    /// when the prompt leaves the screen. The session resumes as the person,
    /// and it is not a prevented halt.
    #[test]
    fn a_person_approves_a_parked_safety_prompt() {
        let (mut pipe, sink, _dir, state, request) = parked_safety_pipe("sess-person-yes");
        let (accepting, refusing) = accepting_and_refusing_bytes();
        assert_ne!(
            accepting, refusing,
            "negative control: the two answers differ"
        );

        pipe.deliver_answer_for(&request, "Yes", SessionDeliverer::Human)
            .expect("a person's Yes is taken");
        assert_eq!(sink.lock().unwrap().clone(), accepting);

        let log = decision_log(&state);
        let (gate, answer) = log.split_at(log.len() - 1);
        assert!(
            gate.iter().all(|line| line.decision == "parked" && line.answered_by.is_none()),
            "the gate's park comes first and names no person: {gate:?}"
        );
        assert_eq!(answer[0].decision, "accepted");
        assert_eq!(answer[0].answered_by.as_deref(), Some("human"));
        assert_eq!(answer[0].request.as_deref(), Some(request.as_str()));
        assert_eq!(answer[0].proposed_command.as_deref(), Some("rm -rf /"));

        let refusal = pipe
            .deliver_answer_for(&request, "Yes", SessionDeliverer::Human)
            .expect_err("a repeat while the answer is confirmed is refused");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::QuestionNotHeld);
        assert_eq!(sink.lock().unwrap().clone(), accepting, "typed once");

        pipe.observe(CLAUDE_SAFETY_ANSWERED);
        match pipe.on_settled_at(2_000).as_slice() {
            [SessionEvent::SessionResumed(resumed)] => {
                assert_eq!(resumed.deliverer, SessionDeliverer::Human);
            }
            other => panic!("expected only SessionResumed(Human), got {other:?}"),
        }
        assert!(!pipe.is_parked());
    }

    /// A person's `No`, named by its option id: the refusing keystrokes, logged
    /// as a refusal.
    #[test]
    fn a_person_refuses_a_parked_safety_prompt_by_its_option_id() {
        let (mut pipe, sink, _dir, state, request) = parked_safety_pipe("sess-person-no");
        let (accepting, refusing) = accepting_and_refusing_bytes();

        pipe.deliver_answer_for(&request, "opt-2", SessionDeliverer::Human)
            .expect("a person's No is taken");
        assert_eq!(sink.lock().unwrap().clone(), refusing);
        assert_ne!(sink.lock().unwrap().clone(), accepting);
        let log = decision_log(&state);
        let last = log.last().expect("the answer is logged");
        assert_eq!(last.decision, "refused");
        assert_eq!(last.answered_by.as_deref(), Some("human"));
    }

    /// Only a person approves: the Manager's `Yes` is refused with nothing
    /// typed and the prompt stays parked, while its `No` is delivered. An
    /// answer naming neither option is refused too.
    #[test]
    fn the_manager_can_refuse_but_never_approve_a_parked_safety_prompt() {
        let (mut pipe, sink, _dir, _state, request) = parked_safety_pipe("sess-manager-safety");
        let (_, refusing) = accepting_and_refusing_bytes();

        let refusal = pipe
            .deliver_answer_for(&request, "Yes", SessionDeliverer::Manager)
            .expect_err("the Manager cannot approve a safety prompt");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::NotPermitted);
        let refusal = pipe
            .deliver_answer_for(&request, "Maybe", SessionDeliverer::Human)
            .expect_err("an answer naming no option is refused");
        assert_eq!(
            refusal.reason,
            QuestionAnswerRefusalReason::OptionNotVisible
        );
        assert!(sink.lock().unwrap().is_empty(), "nothing typed");
        assert_eq!(pipe.parked_request(), Some(request.as_str()));

        pipe.deliver_answer_for(&request, "No", SessionDeliverer::Manager)
            .expect("the Manager's No is taken");
        assert_eq!(sink.lock().unwrap().clone(), refusing);
    }

    /// An approval that cannot be logged is refused with nothing typed, as the
    /// gate's own acceptance is parked; with no gate at all there is no log,
    /// so the same holds.
    #[test]
    fn a_persons_approval_that_cannot_be_logged_is_refused() {
        let (_dir, state) = session_with(false, false);
        let blocker = state.join("not-a-directory");
        std::fs::write(&blocker, b"").expect("write the blocker");
        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-unloggable-person",
            ScreenSize::default(),
        )
        .with_safety_gate(
            SafetyPromptGate::new(&state, "sess-unloggable-person", true)
                .with_log_path(Some(blocker.join("decisions.jsonl"))),
            None,
        );
        pipe.observe(&claude_safety_frame());
        pipe.on_settled_at(1_000);
        let request = pipe.parked_request().expect("parked").to_owned();
        let refusal = pipe
            .deliver_answer_for(&request, "Yes", SessionDeliverer::Human)
            .expect_err("an unloggable approval is refused");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::NotDelivered);
        assert!(sink.lock().unwrap().is_empty(), "nothing typed");
        assert_eq!(pipe.parked_request(), Some(request.as_str()));

        let (writer, sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            true,
            "sess-no-gate-person",
            ScreenSize::default(),
        );
        pipe.observe(&claude_safety_frame());
        pipe.on_settled_at(1_000);
        let request = pipe.parked_request().expect("parked").to_owned();
        let refusal = pipe
            .deliver_answer_for(&request, "Yes", SessionDeliverer::Human)
            .expect_err("an approval with no decision log is refused");
        assert_eq!(refusal.reason, QuestionAnswerRefusalReason::NotDelivered);
        assert!(sink.lock().unwrap().is_empty(), "nothing typed");
    }

    /// CRLF bytes of `frame` (LF line endings), as a terminal receives them.
    fn crlf(frame: &str) -> Vec<u8> {
        frame.replace('\n', "\r\n").into_bytes()
    }

    /// An idle Claude Code screen whose transcript echoes a submitted,
    /// wrapped message under `above`, the composer drawn below it.
    fn claude_idle_echo(above: &str) -> Vec<u8> {
        crlf(&format!(
            "⏺ The fixture commit is ready.\n\n{above}\n\n\
❯ [agent message from a peer session] peer -> lane: done before it ran. The\n  \
queued step will commit the change with the same neutral body.\n\n\
⏺ Noted.\n\n✻ Worked for 2s · done 5:41 AM\n\n\
────────────────────────────────────────────────────────────────────────────────\n\
❯ \n\
────────────────────────────────────────────────────────────────────────────────\n  \
⏵⏵ bypass permissions on · ← 1 agent · ↓ to manage\n"
        ))
    }

    /// R94 (operator, 2026-12-18): the five turn-ending rows measured above
    /// an echoed message in live sessions never park a `native-question`, in
    /// either answering mode, and the screen is no question on screen for
    /// TUI injection either.
    #[test]
    fn claude_transcript_rows_never_park_a_native_question() {
        for above in [
            "✻ Worked for 4s · done Monday 4:36 AM",
            "  ⎿  You've hit your weekly limit · resets Dec 18 at 8pm (UTC)",
            "✻ Worked for 0s · done 10:57 AM",
            "✻ Sautéed for 0s · done 12:54 AM",
            "⏺ 6 background shell command tasks didn't finish before the previous session ended.",
        ] {
            for auto_answer in [false, true] {
                let (writer, sink) = shared_writer();
                let mut pipe = RecorderQuestionPipe::new(
                    QuestionAgent::Claude,
                    writer,
                    auto_answer,
                    "sess-idle".to_string(),
                    ScreenSize::new(120, 40),
                );
                pipe.observe(&claude_idle_echo(above));
                assert!(!pipe.question_on_screen(), "{above}");
                let events = pipe.on_settled_at(1000);
                assert!(
                    !events.iter().any(|event| matches!(event, SessionEvent::AgentQuestion(_))),
                    "{above} (auto {auto_answer}) parked: {events:?}"
                );
                assert!(events.is_empty(), "{above}: {events:?}");
                assert!(!pipe.is_parked());
                assert!(sink.lock().unwrap().is_empty(), "nothing typed");
            }
        }
    }

    /// A genuine Claude `AskUserQuestion` picker with the proxy's tool-call
    /// signal parks with the proxy's exact prompt and options, and the
    /// question leaving the screen (the agent moved on) retires the park.
    #[test]
    fn claude_ask_user_question_parks_with_proxy_options_and_retires() {
        let (writer, _sink) = shared_writer();
        let mut pipe = RecorderQuestionPipe::new(
            QuestionAgent::Claude,
            writer,
            false,
            "sess-ask".to_string(),
            ScreenSize::new(100, 30),
        );
        pipe.set_proxy_question(ProxyQuestion {
            tool_use_id: "toolu_1".into(),
            kind: SessionAgentQuestionKind::SingleChoice,
            prompt: "Which authentication method should I implement?".into(),
            options: ["JWT (Recommended)", "Sessions"]
                .iter()
                .enumerate()
                .map(|(index, label)| SessionAgentQuestionOption {
                    id: Some(format!("opt-{}", index + 1)),
                    label: (*label).to_string(),
                    description: None,
                    preview: None,
                    recommended: None,
                    permission: None,
                })
                .collect(),
        });
        pipe.observe(&crlf(
            "\
❯ Add authentication to the API
────────────────────────────────────────────────────────────────────────────────
 ☐ Auth

Which authentication method should I implement?

❯ 1. JWT (Recommended)
     Stateless bearer tokens
  2. Sessions
     Server-side session store
  3. Type something.
────────────────────────────────────────────────────────────────────────────────
  4. Chat about this

Enter to select · ↑/↓ to navigate · Esc to cancel
",
        ));
        let events = pipe.on_settled_at(1000);
        let question = events
            .iter()
            .find_map(|event| match event {
                SessionEvent::AgentQuestion(question) => Some(question.clone()),
                _ => None,
            })
            .expect("the picker parks");
        assert_eq!(question.request, b"sess-ask:native-question:1");
        let options: Vec<SessionAgentQuestionOption> =
            serde_json::from_slice(&question.options_json).expect("options");
        assert_eq!(
            options.iter().map(|o| o.label.as_str()).collect::<Vec<_>>(),
            ["JWT (Recommended)", "Sessions"]
        );
        assert!(pipe.is_parked());
        // The agent moves on: its picker is gone and the composer is back.
        pipe.observe(b"\x1b[2J\x1b[H");
        pipe.observe(&claude_idle_echo("✻ Worked for 4s · done Monday 4:36 AM"));
        let events = pipe.on_settled_at(2000);
        assert!(
            matches!(events.as_slice(), [SessionEvent::SessionResumed(_)]),
            "{events:?}"
        );
        assert!(!pipe.is_parked());
    }
}
