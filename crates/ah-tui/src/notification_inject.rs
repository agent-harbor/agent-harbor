// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! **TUI injection** — the `inject-next-turn` and `inject-mid-turn` delivery
//! tiers of the agent notification channel
//! (`specs/Agent-Notification-Channel.md` § "TUI injection", milestone M6).
//!
//! A session whose model traffic passes no Agent Harbor proxy has no Active
//! Proxy note, and an agent with neither a verified hook nor a verified
//! background stream-watching tool has no reader of its own. For such a
//! session the recorder — this process, `ah agent record`, which owns the
//! agent's PTY — types the session's queued events into the agent's input.
//!
//! ## Why the recorder hosts it
//!
//! Three facts are needed at the moment of typing, and the recorder is the only
//! process that has all of them:
//!
//! - **every byte of input** the agent receives, whoever typed it: the
//!   operator at the recorder's terminal, a follower on the session socket
//!   (`ah attach`, the WebUI terminal), the task manager's `InjectInput`
//!   frames — so it knows whether the operator is mid-composition;
//! - **the agent's turn boundary**: Claude Code's `Stop` / `UserPromptSubmit`
//!   hooks reach the recorder's IPC socket as `Activity`, and the recorder
//!   watches the screen for a rendered question;
//! - **the PTY writer**, so the check that the composer is free and the write
//!   that uses it happen in one step of the recorder's event loop, with no
//!   operator keystroke able to land in between.
//!
//! The recorder also runs outside the agent's sandbox — `ah agent start`'s
//! local-sandbox arm wraps only the agent, and the static posture runs no
//! recorder at all — so it claims through the daemon database directly. A
//! recorder that does run inside a sandbox which an enclosing `ah sandbox
//! --session-id` hosts endpoints for claims through the `tui-inject` drain
//! endpoint handed to it ([`ENV_NOTIFICATION_TUI_DRAIN_SOCKET`]), falling back
//! to the database only when the endpoint is unreachable.
//!
//! ## When it types
//!
//! [`PromptGate`] decides. Nothing is ever claimed while the gate is closed, so
//! events that reach no boundary stay queued. The gate opens only when all
//! hold:
//!
//! - the agent is at a boundary: for [`InjectionBoundary::NextTurn`] its turn
//!   has ended (and nothing was submitted since); for
//!   [`InjectionBoundary::MidTurnSteer`] (Codex) any time, since text submitted
//!   during a turn steers it;
//! - the operator is not composing: no input since the last submit is pending
//!   in the agent's composer ([`ComposerModel`], conservative — an edit it
//!   cannot follow keeps the composer counted as non-empty). Input typed
//!   before the agent reported its first turn boundary may have answered a
//!   startup dialog instead, so once that boundary is reported it holds the
//!   gate only while the screen does not read the composer empty;
//! - the operator has not typed for [`QUIET_AFTER_OPERATOR_INPUT`], and the
//!   boundary is [`SETTLE_AFTER_BOUNDARY`] old;
//! - the agent has bracketed-paste mode on, and no question or approval is on
//!   its screen (keystrokes would answer it).
//!
//! ## How it types
//!
//! As one bracketed paste of the batch's harness elements
//! ([`ah_domain_types::tui_inject::render_injection`]), then, after
//! [`SUBMIT_DELAY`] (TUIs render a paste before they accept the submit key —
//! the same gap the recorder's `--initial-input` uses), a carriage return.
//! Operator input that arrives in that gap is held and written after the
//! carriage return, so it starts the next composition instead of joining the
//! notice. Both writes go to the agent's PTY on the recorder's `InjectInput`
//! path, the one the task manager's `TaskManagerMessage::InjectInput` frames
//! take.
//!
//! ## At most once
//!
//! The batch is peeked, rendered, claimed under [`TUI_INJECT_READER`] by
//! compare-and-set (refused while the session's own `ah agent notifications` is
//! attached, and once it, the Active Proxy note or the hook has delivered past
//! the batch's start), and typed only if the gate is still open at that
//! instant; otherwise the claim is released and the batch stays queued
//! (`ah_notification_routing::agent_injection`).
//!
//! ## Delivered prompts share the gate
//!
//! A message the session's live delivery sends over the terminal arrives as
//! `SendPromptOperation` on the recorder's control connection
//! (`specs/Session-Lifecycle.md` § Unified Delivery). The host holds it in an
//! ordered queue ([`TuiInjectionHost::enqueue_prompt`]) and types it through
//! this same gate, paste and submit, as a turn of its own: never appended to
//! text in the composer, never merged into a notice. A waiting prompt goes
//! before a notice batch. The gate follows the agent's input and boundaries
//! for the whole recording, armed for notices or not, so a session whose
//! notices go elsewhere still takes its prompts at the boundary. Each prompt
//! is answered once ([`PromptAck`]): delivered at its submit, not delivered
//! when it waited [`PROMPT_HOLD`] or the recording ended, ambiguous when its
//! submit key could not follow the paste, and processed when the turn it
//! submitted started.
//!
//! The launch's own prompt takes the same path
//! ([`TuiInjectionHost::enqueue_launch_prompt`]): for an interactive launch of
//! an agent with no system-prompt channel, `ah agent start` hands it over
//! before the agent starts, the agent's first turn carries only the session
//! preamble, and the prompt is typed as a user message of its own at the
//! boundary after that turn (`specs/Configuration.md` § "The launch prompt of
//! an `assembly` launch"). Its answers are logged, not sent to the server,
//! which holds no operation for it.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::notification_notice::AgentNotice;
use ah_domain_types::notification_readers::TUI_INJECT_FLOORS;
use ah_domain_types::tui_inject::{
    INJECTION_ID_PREFIX, InjectionBoundary, MAX_EVENTS_PER_INJECTION, TUI_INJECT_READER,
    TuiInjectDecision, paste_safe, render_injection,
};
use ah_notification_routing::drain_endpoint::{
    ENV_NOTIFICATION_DRAIN_SESSION_ID, ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
};
use ah_notification_routing::{
    InjectionClaim, InjectionClaimer, InjectionReader, InjectionRoute, PeekFailure, PeekedBatch,
};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

use crate::native_tui_question_pipe::ConsentLook;

/// The logging component and operation (`specs/Logging-Guidelines.md`).
const COMPONENT: &str = "ah-tui";
const OPERATION: &str = "tui_inject";

/// How long after the operator's last keystroke the gate stays closed, so an
/// injection never lands as the operator starts typing.
pub const QUIET_AFTER_OPERATOR_INPUT: Duration = Duration::from_millis(1500);

/// How long after the agent reports its turn end the gate stays closed, so
/// the agent has redrawn its prompt.
pub const SETTLE_AFTER_BOUNDARY: Duration = Duration::from_millis(500);

/// The gap between the pasted notice and the submit key.
pub const SUBMIT_DELAY: Duration = Duration::from_millis(500);

/// The shortest interval between two injections into a steering agent, which
/// has no turn end to wait for.
pub const MIN_STEER_INTERVAL: Duration = Duration::from_secs(2);

/// How often the recorder offers the injector a chance to deliver while the
/// gate is open (the queue has no wake-up, so it is polled).
pub const OFFER_INTERVAL: Duration = Duration::from_millis(500);

/// The environment variable naming the organization the launch
/// authenticated (`ah-cli` `session_progress::ENV_TENANT_ID`).
const ENV_TENANT_ID: &str = "AH_TENANT_ID";

/// The bracketed-paste start and end sequences
/// (<https://invisible-island.net/xterm/ctlseqs/ctlseqs.html#h2-Bracketed-Paste-Mode>).
const PASTE_START: &[u8] = b"\x1b[200~";
const PASTE_END: &[u8] = b"\x1b[201~";

/// The submit key as a TUI receives it in raw mode.
const SUBMIT: &[u8] = b"\r";

/// A model of the agent's composer, fed every input byte the agent receives
/// from anyone but the injector: whether the operator may have text in it
/// that they have not submitted.
///
/// Deliberately conservative: it may hold an injection back while the
/// composer is in fact empty, and never lets one through while it may hold
/// operator text. It is **exact** while the operator has only typed printable
/// characters (or pasted text) and erased them with backspace: the cursor is
/// then at the end, so each backspace erases at least one character (a
/// grapheme cluster or a collapsed paste erases more, which only over-counts).
/// Anything else it cannot follow makes it **uncertain** — counted as
/// non-empty — until the next submit:
///
/// - cursor and history keys, Tab, Alt combinations, mouse reports and every
///   other escape sequence or control key: Up recalls an earlier prompt into
///   an empty composer, Tab and → accept a suggestion, Ctrl+Y yanks text back;
/// - a line feed (Ctrl+J, a newline in Claude Code's and Codex's composers; a
///   follower that submits with LF still starts a turn, but the composer stays
///   uncertain), and `\` followed by the submit key (Claude Code's newline);
/// - Ctrl+U and Ctrl+C, which clear the line in some agents and not in others
///   (opencode clears its input on Ctrl+C, and Ctrl+C during a turn
///   interrupts the turn instead);
/// - a lone `ESC` (twice, Claude Code opens its rewind menu).
///
/// Focus reports (`CSI I` / `CSI O`) change nothing. The submit key empties
/// it, except when it may have selected a completion instead of submitting:
/// pressed while the last word starts with `@` (a file mention) or while the
/// composer's first word starts with `/` (a command), it is still a submit
/// for the boundary but leaves the composer uncertain.
#[derive(Debug, Default, Clone)]
pub struct ComposerModel {
    /// Characters typed since the last submit; exact while `!uncertain`.
    pending: usize,
    /// An input since the last submit that the model could not follow.
    uncertain: bool,
    /// The last key was a backslash (`\` + Enter is a newline in Claude Code).
    after_backslash: bool,
    /// The word being typed may have opened a completion menu.
    completion_word: bool,
    /// Something other than a space was typed since the last submit, so the
    /// word being typed is not the composer's first.
    started: bool,
    parser: InputParser,
}

/// Where the input parser is inside the byte stream.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
enum InputParser {
    /// Plain keystrokes.
    #[default]
    Ground,
    /// After `ESC`.
    Escape,
    /// Inside a CSI sequence (`ESC [`), with the parameter bytes so far.
    Csi(Vec<u8>),
    /// After `ESC O` (SS3): one final byte follows.
    Ss3,
    /// Inside a bracketed paste, with a possible end sequence's prefix.
    Paste(Vec<u8>),
}

/// What one chunk of input did to the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ObservedInput {
    /// The chunk submitted the composer at least once.
    pub submitted: bool,
    /// One of those submits had typed or pasted text before it.
    pub submitted_text: bool,
}

impl ComposerModel {
    /// Whether the composer holds no operator text.
    pub fn is_empty(&self) -> bool {
        self.pending == 0 && !self.uncertain && matches!(self.parser, InputParser::Ground)
    }

    /// The composer was submitted: it is empty.
    fn reset(&mut self) {
        self.pending = 0;
        self.uncertain = false;
        self.after_backslash = false;
        self.completion_word = false;
        self.started = false;
    }

    /// An input the model cannot follow.
    fn unfollowable(&mut self) {
        self.uncertain = true;
        self.after_backslash = false;
    }

    /// The submit key: a submit, which empties the composer unless the key
    /// may have inserted a newline or selected a completion instead.
    fn submit_key(&mut self, observed: &mut ObservedInput) {
        observed.submitted = true;
        observed.submitted_text |= self.started;
        if self.after_backslash || self.completion_word {
            self.unfollowable();
        } else {
            self.reset();
        }
    }

    /// Printable text was typed or pasted.
    fn text(&mut self, bytes: &[u8]) {
        self.pending += count_chars(bytes);
        for &byte in bytes {
            if (0x80..=0xbf).contains(&byte) {
                continue;
            }
            self.after_backslash = byte == b'\\';
            match byte {
                b' ' | b'\t' | b'\n' | b'\r' => self.completion_word = false,
                b'@' => self.completion_word = true,
                b'/' if !self.started => self.completion_word = true,
                _ => {}
            }
            if !matches!(byte, b' ' | b'\t' | b'\n' | b'\r') {
                self.started = true;
            }
        }
    }

    /// Feed one chunk of input bytes, in order.
    pub fn observe(&mut self, bytes: &[u8]) -> ObservedInput {
        let mut observed = ObservedInput::default();
        for &byte in bytes {
            let parser = std::mem::take(&mut self.parser);
            self.parser = match parser {
                InputParser::Ground => self.ground(byte, &mut observed),
                InputParser::Escape => match byte {
                    b'[' => InputParser::Csi(Vec::new()),
                    b'O' => InputParser::Ss3,
                    // `ESC ESC`: the first was a lone escape.
                    0x1b => {
                        self.unfollowable();
                        InputParser::Escape
                    }
                    // Alt+key.
                    _ => {
                        self.unfollowable();
                        InputParser::Ground
                    }
                },
                // Application-mode cursor and function keys.
                InputParser::Ss3 => {
                    self.unfollowable();
                    InputParser::Ground
                }
                InputParser::Csi(mut params) => {
                    if (0x40..=0x7e).contains(&byte) {
                        self.csi(&params, byte, &mut observed)
                    } else if params.len() < 32 {
                        params.push(byte);
                        InputParser::Csi(params)
                    } else {
                        // Not a sequence any terminal sends; stop parsing it.
                        self.unfollowable();
                        InputParser::Ground
                    }
                }
                InputParser::Paste(mut tail) => {
                    tail.push(byte);
                    if PASTE_END.starts_with(&tail) {
                        if tail.len() == PASTE_END.len() {
                            InputParser::Ground
                        } else {
                            InputParser::Paste(tail)
                        }
                    } else {
                        // Not the end sequence: what was held is pasted text.
                        self.text(&tail);
                        InputParser::Paste(Vec::new())
                    }
                }
            };
        }
        observed
    }

    fn ground(&mut self, byte: u8, observed: &mut ObservedInput) -> InputParser {
        match byte {
            0x1b => return InputParser::Escape,
            b'\r' => self.submit_key(observed),
            // A line feed. A terminal's Enter key sends CR in raw mode, so
            // this is Ctrl+J, which inserts a newline in Claude Code's and
            // Codex's composers — but a follower that submits with LF is
            // possible, so the turn accounting takes it as a submit while the
            // composer stays uncertain until a plain CR submit. Fail-closed
            // either way: a notice is held, never typed into a draft.
            b'\n' => {
                observed.submitted = true;
                observed.submitted_text |= self.started;
                self.unfollowable();
            }
            // Backspace (DEL, and BS from some terminals).
            0x7f | 0x08 => self.backspace(),
            // Ctrl+U, Ctrl+C and every other control key: see the type's docs.
            0x00..=0x1f => self.unfollowable(),
            _ => self.text(&[byte]),
        }
        InputParser::Ground
    }

    fn backspace(&mut self) {
        self.pending = self.pending.saturating_sub(1);
        self.after_backslash = false;
        if self.pending == 0 {
            // Back at an empty line: the next word is the first again.
            self.completion_word = false;
            self.started = false;
        }
    }

    fn csi(&mut self, params: &[u8], final_byte: u8, observed: &mut ObservedInput) -> InputParser {
        match (params, final_byte) {
            (b"200", b'~') => return InputParser::Paste(Vec::new()),
            // The kitty keyboard protocol's Enter and Backspace
            // (<https://sw.kovidgoyal.net/kitty/keyboard-protocol/>), without
            // modifiers.
            (b"13", b'u') => self.submit_key(observed),
            (b"127", b'u') => self.backspace(),
            // Focus in / out (DEC mode 1004): the terminal reporting that the
            // operator switched windows, not a key.
            (b"", b'I' | b'O') => {}
            _ => self.unfollowable(),
        }
        InputParser::Ground
    }
}

/// `bytes` without the keys that submit the composer, by
/// [`ComposerModel`]'s own rule (a carriage return, a line feed, the kitty
/// keyboard protocol's Enter), and how many were left out. Every other key,
/// an escape sequence whole, and the text of a bracketed paste (whose line
/// breaks submit nothing) are kept in order. An incomplete sequence at the
/// end is kept.
fn without_submit_keys(bytes: &[u8]) -> (Vec<u8>, usize) {
    let mut model = ComposerModel::default();
    let mut kept = Vec::with_capacity(bytes.len());
    // The bytes of the key being read, until the parser is back between keys.
    let mut key = Vec::new();
    let mut dropped = 0;
    for &byte in bytes {
        key.push(byte);
        if model.observe(&[byte]).submitted {
            dropped += 1;
            key.clear();
            continue;
        }
        if matches!(model.parser, InputParser::Ground | InputParser::Paste(_)) {
            kept.append(&mut key);
        }
    }
    kept.append(&mut key);
    (kept, dropped)
}

/// Ctrl+C as a terminal sends it: the control byte, and the encodings of the
/// kitty keyboard protocol
/// (<https://sw.kovidgoyal.net/kitty/keyboard-protocol/>) and of xterm's
/// `modifyOtherKeys`.
const INTERRUPT_KEYS: [&[u8]; 4] = [b"\x03", b"\x1b[99;5u", b"\x1b[99;5:1u", b"\x1b[27;5;99~"];

/// The Ctrl+C keys in `bytes`, in order, and whether anything else was typed:
/// a key, or a bracketed paste, whose text is never a key. The terminal's focus
/// reports are neither.
fn interrupt_keys(bytes: &[u8]) -> (Vec<u8>, bool) {
    let mut model = ComposerModel::default();
    let mut interrupts = Vec::new();
    let mut others = false;
    let mut key = Vec::new();
    for &byte in bytes {
        key.push(byte);
        model.observe(&[byte]);
        if !matches!(model.parser, InputParser::Ground) {
            continue;
        }
        if INTERRUPT_KEYS.contains(&key.as_slice()) {
            interrupts.append(&mut key);
        } else if key != b"\x1b[I" && key != b"\x1b[O" {
            others = true;
        }
        key.clear();
    }
    (interrupts, others || !key.is_empty())
}

/// The characters (UTF-8 start bytes and ASCII) in `bytes`.
fn count_chars(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| !(0x80..=0xbf).contains(*byte)).count()
}

/// Why the gate is closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hold {
    /// The operator's composer holds text they have not submitted.
    Composing,
    /// The operator typed within [`QUIET_AFTER_OPERATOR_INPUT`].
    OperatorTyping,
    /// The agent is not at its prompt boundary (its turn has not ended, or
    /// something was submitted since).
    NoBoundary,
    /// The boundary is younger than [`SETTLE_AFTER_BOUNDARY`].
    Settling,
    /// A steering agent was typed into within [`MIN_STEER_INTERVAL`].
    TooSoon,
    /// The agent has not enabled bracketed-paste mode, so a multi-line
    /// notice would submit at its first line.
    NoBracketedPaste,
    /// A question or approval is on the agent's screen.
    QuestionShown,
    /// An injection's submit key is still pending.
    InFlight,
}

/// What the agent's composer shows on its screen, read by the agent's
/// declaration (`ah_agent_activity::read_draft_undimmed`, the reading a live
/// upgrade's safe checkpoint makes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ComposerOnScreen {
    /// The input line is empty.
    Empty,
    /// The input line holds text.
    Text,
    /// The screen cannot say: no declaration for the agent, a collapsed
    /// paste, or no prompt in view. The composer model alone decides.
    #[default]
    Unknown,
}

/// What the recorder reads off the agent's terminal for the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenFacts {
    /// The agent enabled bracketed-paste mode (`ESC [ ? 2004 h`).
    pub bracketed_paste: bool,
    /// A question or approval the recognizer knows is on screen.
    pub question_on_screen: bool,
    /// The composer as the screen shows it. Text there closes the gate even
    /// when the composer model saw none (a draft restored after a resume, or
    /// typed before this recorder started): nothing is ever appended to it.
    pub composer: ComposerOnScreen,
}

/// Whether the agent's input is free for an injection right now (module docs,
/// "When it types").
#[derive(Debug, Clone)]
pub struct PromptGate {
    boundary: InjectionBoundary,
    composer: ComposerModel,
    last_operator_input: Option<Instant>,
    /// For a next-turn agent: when its turn ended, while nothing has been
    /// submitted since.
    at_prompt_since: Option<Instant>,
    last_injection: Option<Instant>,
    in_flight: bool,
    /// The agent has reported a turn boundary (a start or an end) at least
    /// once in this recording.
    turn_reported: bool,
    /// The composer model's text was all typed before the agent reported its
    /// first turn boundary. Keys typed then may have answered a startup
    /// dialog (Grok Build's folder-trust `y`, Cursor CLI's `a`) rather than
    /// reached the composer, so the model's count is not trusted alone: the
    /// screen decides ([`Self::check`]).
    startup_input: bool,
    /// A paste whose submit key was withheld may still be in the composer.
    /// Nothing is pasted after it until the screen reads the composer empty or
    /// the agent starts a turn: the next notice would join it, and the same
    /// notice would be there twice.
    paste_left_behind: bool,
    /// Whether the last submit of the operator's had text before it, so it was
    /// more than a key for a dialog.
    submitted_text: bool,
}

impl PromptGate {
    /// A gate for an agent whose injections land at `boundary`.
    pub fn new(boundary: InjectionBoundary) -> Self {
        Self {
            boundary,
            composer: ComposerModel::default(),
            last_operator_input: None,
            at_prompt_since: None,
            last_injection: None,
            in_flight: false,
            turn_reported: false,
            startup_input: false,
            paste_left_behind: false,
            submitted_text: false,
        }
    }

    /// The boundary this gate opens at.
    pub fn boundary(&self) -> InjectionBoundary {
        self.boundary
    }

    /// Input written to the agent by anyone but the injector. Returns
    /// whether it submitted the composer.
    pub fn observe_operator_input(&mut self, bytes: &[u8], now: Instant) -> bool {
        if bytes.is_empty() {
            return false;
        }
        self.last_operator_input = Some(now);
        // Input after the first turn boundary is composition the model
        // counts; once any arrives, the model's count is trusted again.
        self.startup_input = !self.turn_reported;
        let observed = self.composer.observe(bytes);
        let submitted = observed.submitted;
        if submitted {
            self.submitted_text = observed.submitted_text;
            // A submit starts a turn; the next boundary is that turn's end.
            self.at_prompt_since = None;
        }
        submitted
    }

    /// The agent reported its turn end: it is at its prompt.
    pub fn observe_turn_ended(&mut self, now: Instant) {
        self.at_prompt_since = Some(now);
        self.turn_reported = true;
    }

    /// The agent reported a turn start.
    pub fn observe_turn_started(&mut self) {
        self.at_prompt_since = None;
        self.turn_reported = true;
        self.paste_left_behind = false;
    }

    /// Whether the composer model's count is not trusted alone: what it
    /// counts was typed before the agent's first turn boundary, which the
    /// agent has since reported, so a startup dialog may have taken it. Only
    /// the screen can then say whether the composer holds it.
    fn composer_unconfirmed(&self) -> bool {
        self.startup_input && self.turn_reported && !self.composer.is_empty()
    }

    /// Whether the gate is open at `now`; why not when it is closed.
    pub fn check(&self, now: Instant, screen: ScreenFacts) -> Result<(), Hold> {
        self.check_input(now)?;
        if !screen.bracketed_paste {
            return Err(Hold::NoBracketedPaste);
        }
        if screen.question_on_screen {
            return Err(Hold::QuestionShown);
        }
        if screen.composer == ComposerOnScreen::Text {
            return Err(Hold::Composing);
        }
        // Keys typed before the first turn boundary hold the gate unless the
        // screen reads the composer empty: a screen that cannot say (no
        // declaration for the agent, no prompt in view, a dialog still
        // shown) leaves them counted, so nothing is ever typed after text
        // the person left there.
        if (self.composer_unconfirmed() || self.paste_left_behind)
            && screen.composer != ComposerOnScreen::Empty
        {
            return Err(Hold::Composing);
        }
        Ok(())
    }

    /// Whether the agent's turn has ended and settled, whatever boundary
    /// this gate opens at: the launch prompt is typed after the agent's first
    /// turn even into a steering agent, so it is a turn of its own.
    pub fn check_turn_ended(&self, now: Instant) -> Result<(), Hold> {
        match self.at_prompt_since {
            None => Err(Hold::NoBoundary),
            Some(since) if now.saturating_duration_since(since) < SETTLE_AFTER_BOUNDARY => {
                Err(Hold::Settling)
            }
            Some(_) => Ok(()),
        }
    }

    /// The part of [`Self::check`] that needs nothing from the screen, so a
    /// caller can skip reading the screen while it already fails. Text typed
    /// before the agent's first turn boundary passes here and is decided by
    /// the screen in [`Self::check`], which every caller then calls.
    pub fn check_input(&self, now: Instant) -> Result<(), Hold> {
        if self.in_flight {
            return Err(Hold::InFlight);
        }
        if !self.composer.is_empty() && !self.composer_unconfirmed() {
            return Err(Hold::Composing);
        }
        if self
            .last_operator_input
            .is_some_and(|at| now.saturating_duration_since(at) < QUIET_AFTER_OPERATOR_INPUT)
        {
            return Err(Hold::OperatorTyping);
        }
        match self.boundary {
            InjectionBoundary::NextTurn => match self.at_prompt_since {
                None => return Err(Hold::NoBoundary),
                Some(since) if now.saturating_duration_since(since) < SETTLE_AFTER_BOUNDARY => {
                    return Err(Hold::Settling);
                }
                Some(_) => {}
            },
            InjectionBoundary::MidTurnSteer => {
                if self
                    .last_injection
                    .is_some_and(|at| now.saturating_duration_since(at) < MIN_STEER_INTERVAL)
                {
                    return Err(Hold::TooSoon);
                }
            }
        }
        Ok(())
    }

    /// The notice was pasted; its submit key is pending.
    pub fn paste_written(&mut self) {
        self.in_flight = true;
    }

    /// The notice was submitted at `now`: the agent starts a turn (or, when
    /// steering, takes it into the running one).
    pub fn injected(&mut self, now: Instant) {
        self.in_flight = false;
        self.last_injection = Some(now);
        self.at_prompt_since = None;
        self.paste_left_behind = false;
    }

    /// The pasted notice could not be submitted.
    pub fn injection_abandoned(&mut self) {
        self.in_flight = false;
    }

    /// The submit key of the pasted notice was withheld, so the paste may
    /// still be in the composer ([`Self::paste_left_behind`]).
    fn submit_withheld(&mut self) {
        self.in_flight = false;
        self.paste_left_behind = true;
    }
}

/// The queue scope the recorder's injector claims in, resolved from the
/// recorder's own session and environment — never from the decision, which
/// the agent could also send (`TuiInjectDecision`'s docs).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionScope {
    /// The recorder's session.
    pub session_id: String,
    /// The organization of the recorder's environment.
    pub org_id: String,
    /// The daemon database of the recorder's environment, absolute.
    pub database: PathBuf,
    /// A `tui-inject` drain endpoint handed to the recorder for exactly its
    /// session, when one was.
    pub endpoint: Option<PathBuf>,
}

impl InjectionScope {
    /// The scope for `session_id`, read through `variable` (the process
    /// environment in production): `AH_TENANT_ID` or the default tenant, the
    /// daemon database `database` resolved to an absolute path, and the
    /// handed-down endpoint when it is scoped to exactly `session_id`.
    pub fn resolve(
        session_id: &str,
        database: &Path,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Option<Self> {
        let non_empty = |name: &str| {
            variable(name)
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty())
        };
        let database = std::path::absolute(database).ok()?;
        let endpoint = match (
            non_empty(ENV_NOTIFICATION_DRAIN_SESSION_ID),
            non_empty(ENV_NOTIFICATION_TUI_DRAIN_SOCKET).map(PathBuf::from),
        ) {
            (Some(scoped), Some(socket)) if scoped == session_id && socket.is_absolute() => {
                Some(socket)
            }
            _ => None,
        };
        Some(Self {
            session_id: session_id.to_string(),
            org_id: non_empty(ENV_TENANT_ID)
                .unwrap_or_else(|| ah_local_db::DEFAULT_TENANT_ID.to_string()),
            database,
            endpoint,
        })
    }

    fn database_route(&self) -> InjectionRoute {
        InjectionRoute::Database {
            database: self.database.clone(),
            org_id: self.org_id.clone(),
            session_id: self.session_id.clone(),
        }
    }
}

/// The reader the recorder claims for.
pub const TUI_READER: InjectionReader = InjectionReader {
    reader: TUI_INJECT_READER,
    floors: &TUI_INJECT_FLOORS,
    batch: MAX_EVENTS_PER_INJECTION,
    backstop: false,
};

/// The reader the recorder's idle backstop claims for: TUI injection's own
/// position, past what the hook or the Active Proxy note delivered, and not
/// refused by the session's monitor ([`InjectionReader::backstop`]).
pub const TUI_BACKSTOP_READER: InjectionReader = InjectionReader {
    reader: TUI_INJECT_READER,
    floors: &ah_domain_types::notification_readers::TUI_BACKSTOP_FLOORS,
    batch: MAX_EVENTS_PER_INJECTION,
    backstop: true,
};

/// One notice the injector claimed and asks the recorder to type.
#[derive(Debug)]
pub struct Delivery {
    /// The injection id in the notice's markers.
    pub injection_id: String,
    /// The framed text.
    pub text: String,
    /// Answer `true` once the notice is submitted, `false` when it was not
    /// typed (the claim is then released).
    pub reply: oneshot::Sender<bool>,
}

/// What the injector task tells the recorder loop.
#[derive(Debug)]
pub enum InjectorEvent {
    /// Type this notice now, if the gate is still open.
    Deliver(Delivery),
    /// The offer is finished: there is nothing (more) to type for it.
    Finished,
    /// The daemon says the session's queue may have changed (or its wait was
    /// lost): look at it at the next chance ([`crate::injection_wake`]).
    QueueMayHaveChanged,
}

/// The injector's side of one session: its claimers and the boundary its
/// notices land at.
#[derive(Debug)]
pub struct Injector {
    scope: InjectionScope,
    boundary: InjectionBoundary,
    /// The database route, kept so its store is opened once.
    database: InjectionClaimer,
    /// The handed-down endpoint's route, preferred when there is one.
    endpoint: Option<InjectionClaimer>,
    /// Whether a failure was already logged at `warn`: the injector is
    /// offered a chance every [`OFFER_INTERVAL`] while the gate is open, so a
    /// lasting failure is logged once and then at `debug`.
    warned: std::sync::atomic::AtomicBool,
    /// Whether the last offer found the queue empty, so the recorder may stop
    /// offering until the daemon says the queue changed
    /// ([`crate::injection_wake`]).
    idle: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Set when this injector is the idle backstop ([`Injector::backstop`]).
    backstop: Option<std::sync::Arc<BackstopClock>>,
}

/// The kind of a message another session sent (ANC-AREQ7), which the idle
/// backstop waits for.
pub const SESSION_MESSAGED_KIND: &str = "session.messaged";

/// What the idle backstop knows about time (`specs/Agent-Notification-Channel.md`
/// ANC-AREQ7, "Every channel has an idle backstop"): when it first saw each
/// queued event, and when the agent's last turn started. A message is due once
/// it has waited the grace and no turn has started since it was seen; a turn
/// that starts first ends the wait for good (the approved limit: a later turn
/// that did not surface it does not bring it back).
#[derive(Debug)]
pub struct BackstopClock {
    grace: Duration,
    seen: std::sync::Mutex<BackstopSeen>,
}

#[derive(Debug, Default)]
struct BackstopSeen {
    first_seen: std::collections::HashMap<u64, Instant>,
    turn_started: Option<Instant>,
}

impl BackstopClock {
    /// A clock whose messages are due `grace` after they were first seen.
    #[must_use]
    pub fn new(grace: Duration) -> Self {
        Self {
            grace,
            seen: std::sync::Mutex::default(),
        }
    }

    /// The agent started a turn at `now`.
    pub fn turn_started(&self, now: Instant) {
        let mut seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        seen.turn_started = Some(now);
    }

    /// How many of `notices`, from the start, the backstop types at `now`:
    /// through the last `session.messaged` event that is due, so the events
    /// before it in the queue (which the cursor passes) are typed with it.
    /// `0` when no message is due.
    pub fn due_prefix(&self, notices: &[AgentNotice], now: Instant) -> usize {
        let mut seen = self.seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let ids: std::collections::HashSet<u64> = notices.iter().map(|notice| notice.id).collect();
        seen.first_seen.retain(|id, _| ids.contains(id));
        for notice in notices {
            seen.first_seen.entry(notice.id).or_insert(now);
        }
        let turn_started = seen.turn_started;
        notices
            .iter()
            .rposition(|notice| {
                let first = seen.first_seen[&notice.id];
                notice.kind == SESSION_MESSAGED_KIND
                    && now.saturating_duration_since(first) >= self.grace
                    && turn_started.is_none_or(|started| started < first)
            })
            .map_or(0, |index| index + 1)
    }
}

impl Injector {
    /// An injector for `scope` whose notices land at `boundary`.
    pub fn new(scope: InjectionScope, boundary: InjectionBoundary) -> Self {
        // The recorder claims on the daemon database; the daemon that owns it
        // performs the claim (`specs/Agent-Notification-Channel.md` § "The
        // daemon is the single writer").
        let database = InjectionClaimer::new(TUI_READER, scope.database_route()).with_forwarder(
            std::sync::Arc::new(
                ah_server::queue_forwarder::DaemonQueueForwarder::for_database(&scope.database),
            ),
        );
        let endpoint = scope
            .endpoint
            .clone()
            .map(|endpoint| InjectionClaimer::new(TUI_READER, InjectionRoute::Endpoint(endpoint)));
        Self {
            scope,
            boundary,
            database,
            endpoint,
            warned: std::sync::atomic::AtomicBool::new(false),
            idle: std::sync::Arc::default(),
            backstop: None,
        }
    }

    /// The idle backstop for `scope` (ANC-AREQ7): it claims as
    /// [`TUI_BACKSTOP_READER`], on the daemon database only (the drain
    /// endpoint's claim has no backstop form), types only what `clock` says is
    /// due, and gives each element its event's id.
    pub fn backstop(
        scope: InjectionScope,
        boundary: InjectionBoundary,
        clock: std::sync::Arc<BackstopClock>,
    ) -> Self {
        let database = InjectionClaimer::new(TUI_BACKSTOP_READER, scope.database_route())
            .with_forwarder(std::sync::Arc::new(
                ah_server::queue_forwarder::DaemonQueueForwarder::for_database(&scope.database),
            ));
        Self {
            scope,
            boundary,
            database,
            endpoint: None,
            warned: std::sync::atomic::AtomicBool::new(false),
            idle: std::sync::Arc::default(),
            backstop: Some(clock),
        }
    }

    /// The flag [`Self::offer`] sets when it found nothing queued.
    #[must_use]
    pub fn idle_flag(&self) -> std::sync::Arc<std::sync::atomic::AtomicBool> {
        std::sync::Arc::clone(&self.idle)
    }

    /// Answer one offer: peek, render, claim, ask the loop to type, and give
    /// the claim back if the loop did not. Every outcome ends with
    /// [`InjectorEvent::Finished`].
    pub async fn offer(&self, events: &mpsc::UnboundedSender<InjectorEvent>) {
        self.offer_once(events).await;
        let _ = events.send(InjectorEvent::Finished);
    }

    async fn offer_once(&self, events: &mpsc::UnboundedSender<InjectorEvent>) {
        self.idle.store(false, std::sync::atomic::Ordering::Release);
        let database = &self.database;
        let claimer = self.endpoint.as_ref().unwrap_or(database);
        let (claimer, peeked) = match claimer.peek().await {
            Ok(peeked) => (claimer, peeked),
            Err(PeekFailure::Unreachable(reason)) => {
                debug!(
                    component = COMPONENT,
                    operation = OPERATION,
                    session_id = %self.scope.session_id,
                    "the tui-inject drain endpoint is unreachable; trying the database: {reason}"
                );
                match database.peek().await {
                    Ok(peeked) => (database, peeked),
                    Err(PeekFailure::Unreachable(reason) | PeekFailure::Failed(reason)) => {
                        self.warn(format_args!(
                            "cannot read the session's notification queue; nothing typed this \
                             time: {reason}"
                        ));
                        return;
                    }
                }
            }
            Err(PeekFailure::Failed(reason)) => {
                self.warn(format_args!(
                    "cannot read the session's notification queue; nothing typed this time: \
                     {reason}"
                ));
                return;
            }
        };
        let Some(mut batch) = peeked else {
            self.idle.store(true, std::sync::atomic::Ordering::Release);
            return;
        };
        let text = if let Some(clock) = &self.backstop {
            // The idle backstop types only a message that waited its grace
            // with no turn started; until then the queue is not idle, so
            // the recorder keeps offering while the gate is open.
            let due = clock.due_prefix(&batch.notices, Instant::now());
            if due == 0 {
                return;
            }
            batch.remaining += batch.notices.len() - due;
            batch.notices.truncate(due);
            ah_domain_types::tui_inject::render_backstop_injection(&batch.notices)
        } else {
            render_injection(&batch.notices)
        };
        let injection_id = format!("{INJECTION_ID_PREFIX}{}", uuid::Uuid::new_v4().simple());
        let Some(text) = text else {
            return;
        };
        match claimer.claim(&batch).await {
            InjectionClaim::Claimed => {}
            InjectionClaim::Lost => {
                info!(
                    component = COMPONENT,
                    operation = OPERATION,
                    session_id = %self.scope.session_id,
                    "another reader of this session took the batch first; nothing typed"
                );
                return;
            }
            InjectionClaim::MonitorAttached => {
                debug!(
                    component = COMPONENT,
                    operation = OPERATION,
                    session_id = %self.scope.session_id,
                    "the session's own ah agent notifications is attached and delivers its events; \
                     nothing typed"
                );
                return;
            }
            InjectionClaim::NotClaimed(reason) => {
                self.warn(format_args!(
                    "could not claim the session's queued events; they stay queued: {reason}"
                ));
                return;
            }
            InjectionClaim::Unknown(reason) => {
                let released = claimer.release(&batch).await;
                self.warn(format_args!(
                    "the claim's answer was lost (released: {released}); nothing typed: {reason}"
                ));
                return;
            }
        }
        let (reply, typed) = oneshot::channel();
        if events
            .send(InjectorEvent::Deliver(Delivery {
                injection_id: injection_id.clone(),
                text,
                reply,
            }))
            .is_err()
        {
            self.give_back(claimer, &batch, "the recorder loop is gone").await;
            return;
        }
        match typed.await {
            Ok(true) => info!(
                component = COMPONENT,
                operation = OPERATION,
                session_id = %self.scope.session_id,
                injection_id = %injection_id,
                tier = self.boundary.tier_name(),
                route = claimer.route().name(),
                events = batch.notices.len(),
                first_event = batch.notices.first().map(|notice| notice.id),
                last_event = batch.notices.last().map(|notice| notice.id),
                remaining = batch.remaining,
                "typed an Agent Harbor event notice into the agent's input"
            ),
            Ok(false) => {
                self.give_back(claimer, &batch, "the prompt was no longer free").await;
            }
            Err(_) => {
                self.give_back(claimer, &batch, "the recorder stopped before typing it").await;
            }
        }
    }

    async fn give_back(&self, claimer: &InjectionClaimer, batch: &PeekedBatch, why: &str) {
        // `claimer` is the route the batch was claimed on.
        let released = claimer.release(batch).await;
        info!(
            component = COMPONENT,
            operation = OPERATION,
            session_id = %self.scope.session_id,
            released,
            "did not type the claimed notice ({why}); the claim was given back and the events \
             stay queued"
        );
    }

    fn warn(&self, message: std::fmt::Arguments<'_>) {
        if self.warned.swap(true, std::sync::atomic::Ordering::Relaxed) {
            debug!(
                component = COMPONENT,
                operation = OPERATION,
                session_id = %self.scope.session_id,
                "{message}"
            );
        } else {
            warn!(
                component = COMPONENT,
                operation = OPERATION,
                session_id = %self.scope.session_id,
                "{message}"
            );
        }
    }
}

/// Spawn the injector task: it answers each offer received on the returned
/// sender with events on the returned receiver.
pub fn spawn_injector(
    injector: Injector,
) -> (mpsc::Sender<()>, mpsc::UnboundedReceiver<InjectorEvent>) {
    let (offer_tx, mut offers) = mpsc::channel::<()>(1);
    let (events_tx, events_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while offers.recv().await.is_some() {
            injector.offer(&events_tx).await;
        }
    });
    (offer_tx, events_rx)
}

/// How long the recorder holds a delivered prompt for the agent's prompt
/// boundary before it answers that the prompt was not delivered
/// (`specs/Session-Lifecycle.md` § Unified Delivery).
pub const PROMPT_HOLD: Duration = Duration::from_secs(120);

/// The operation id the recorder holds the launch's own prompt under
/// ([`TuiInjectionHost::enqueue_launch_prompt`]). It names no operation of the
/// server's: its answers are logged, never sent up the control connection
/// (`specs/Configuration.md` § "The launch prompt of an `assembly` launch").
/// A delivered prompt's id is the server's UUID, so it never equals this.
pub const LAUNCH_PROMPT_OPERATION_ID: &str = "ah-launch-prompt";

/// How long after a delivered prompt's submit key the recorder looks at the
/// agent's composer to see that it was submitted, as `fleet-campaign send`
/// does after its Enter.
pub const VERIFY_AFTER_SUBMIT: Duration = Duration::from_secs(1);

/// How many times the submit key is pressed for one delivered prompt whose
/// text stays in the composer before it is answered as not delivered.
pub const SUBMIT_ATTEMPTS: u8 = 3;

/// How many answered prompt operations the recorder remembers, so a repeated
/// operation is answered again rather than typed twice. Far more than one
/// session sends within a recorder's life between two of its own restarts.
const ANSWERED_PROMPTS_KEPT: usize = 1024;

/// What the recorder answers for one delivered prompt operation
/// (`PromptDeliveryAck`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptOutcome {
    /// The carriage return after the paste was written: the agent's submit.
    Delivered,
    /// It was never pasted, for the reason given.
    NotDelivered(String),
    /// It was pasted and its submit is not confirmed: its carriage return
    /// could not be written, or its text stayed in the composer after every
    /// press. Never sent again on its own.
    Ambiguous(String),
    /// The agent started the turn the delivered prompt submitted.
    Processed,
    /// Pasted and its submit key written, and the screen could not show
    /// whether the composer emptied: neither confirmed nor left in it.
    Unconfirmed,
}

/// One answer for the recorder to send up its control connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptAck {
    pub operation_id: String,
    pub outcome: PromptOutcome,
}

/// A delivered prompt waiting for the agent's prompt boundary.
#[derive(Debug)]
struct QueuedPrompt {
    operation_id: String,
    text: String,
    /// When it is answered as not delivered. `None` while its hold has not
    /// started: the launch prompt's starts once the agent has started
    /// ([`TuiInjectionHost::launch_prompt_agent_started`]).
    expires_at: Option<Instant>,
}

/// A delivered prompt whose submit key was written, waiting for the look at
/// the composer that confirms it was submitted.
#[derive(Debug)]
struct Verifying {
    operation_id: String,
    /// Submit keys written so far.
    attempts: u8,
    check_at: tokio::time::Instant,
    /// Operator input that arrived meanwhile, written once the prompt is
    /// confirmed (or given up), so no key of the operator's is ever submitted
    /// by a retried Enter.
    held_operator_input: Vec<u8>,
    /// Since when the looks before the next step are unsure.
    unsure_since: Option<Instant>,
    /// Whether it was submitted at the agent's prompt, between turns. Only
    /// then is the next turn start the turn it submitted; a steering agent
    /// takes one submitted mid-turn into the running turn.
    at_prompt: bool,
}

/// The prompts the recorder was handed, in order, and what it answered.
#[derive(Debug, Default)]
struct BoundaryPrompts {
    queue: std::collections::VecDeque<QueuedPrompt>,
    /// The answer given for each operation, oldest first, bounded.
    answered: std::collections::VecDeque<(String, PromptOutcome)>,
    /// A delivered prompt whose turn start has not been seen yet.
    awaiting_processed: Option<String>,
    /// A second prompt was delivered while one still waited for its turn
    /// start, so the next turn start may be either's: it is credited to
    /// neither.
    turn_start_unattributable: bool,
    /// Answers not yet taken by the recorder loop.
    outbox: Vec<PromptAck>,
    /// Why the gate was last found closed while a prompt waited, for the
    /// reason a prompt that expires is given.
    last_hold: Option<Hold>,
    /// Operator input held during a confirmation that ended outside
    /// [`TuiInjectionHost::verify`] (a turn start), for the loop to write.
    release: Vec<u8>,
}

impl BoundaryPrompts {
    /// Whether a delivered prompt already waits for its turn start.
    fn awaits_turn_start(&self) -> bool {
        self.awaiting_processed.is_some() || self.turn_start_unattributable
    }

    /// `operation_id` was delivered, submitted at the agent's prompt when
    /// `at_prompt`: the next turn start is its turn, unless another delivered
    /// prompt still waits for one too.
    fn delivered(&mut self, operation_id: String, at_prompt: bool) {
        if at_prompt {
            if self.awaits_turn_start() {
                self.awaiting_processed = None;
                self.turn_start_unattributable = true;
            } else {
                self.awaiting_processed = Some(operation_id.clone());
            }
        }
        self.answer(operation_id, PromptOutcome::Delivered);
    }

    fn answer(&mut self, operation_id: String, outcome: PromptOutcome) {
        // A processed answer follows a delivered one: the record keeps the
        // delivered answer for a repeat (the operation was delivered).
        if outcome != PromptOutcome::Processed {
            if self.answered.len() >= ANSWERED_PROMPTS_KEPT {
                self.answered.pop_front();
            }
            self.answered.push_back((operation_id.clone(), outcome.clone()));
        }
        self.outbox.push(PromptAck {
            operation_id,
            outcome,
        });
    }

    fn answered(&self, operation_id: &str) -> Option<&PromptOutcome> {
        self.answered
            .iter()
            .rev()
            .find(|(id, _)| id == operation_id)
            .map(|(_, outcome)| outcome)
    }

    fn holds(&self, operation_id: &str) -> bool {
        self.queue.iter().any(|prompt| prompt.operation_id == operation_id)
    }
}

/// Why a prompt that waited the whole hold was not delivered, by the last
/// reason the gate gave.
fn hold_reason(hold: Option<Hold>) -> String {
    let why = match hold {
        Some(Hold::Composing) => "the agent's composer kept text nobody submitted",
        Some(Hold::OperatorTyping) => "someone kept typing at the agent's terminal",
        Some(Hold::NoBoundary | Hold::Settling) => "the agent did not reach its prompt boundary",
        Some(Hold::TooSoon | Hold::InFlight) => "earlier input kept the agent's prompt busy",
        Some(Hold::NoBracketedPaste) => "the agent never enabled bracketed paste",
        Some(Hold::QuestionShown) => "a question stayed on the agent's screen",
        None => "the agent's prompt never became free",
    };
    format!("not delivered within {}s: {why}", PROMPT_HOLD.as_secs())
}

/// Why a pasted prompt was not submitted when a data-consent dialog or a safety
/// prompt came up (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs).
const SUBMIT_WITHHELD: &str = "pasted, and its submit key was withheld because of a dialog";

/// What the status row says when keys of the operator's were not sent
/// ([`TuiInjectionHost::status_notice`]). It does not quote them.
const KEYS_NOT_SENT_NOTICE: &str = "input typed just before a dialog was not sent; type it again";

/// What the status row says while a paste whose submit key was withheld may
/// still be in the agent's composer.
const PASTE_LEFT_NOTICE: &str = "a pasted message was not submitted because of a dialog; \
     submit or clear it in the agent's input";

/// How long a submit key waits while looks are unsure
/// ([`ConsentLook::is_unsure`]); after that it is withheld.
/// Pages of an onboarding follow each other faster, and the operator's keys wait
/// as long.
const UNSURE_LIMIT: Duration = Duration::from_secs(2);

/// How long after an unsure look the next one is made.
const UNSURE_RETRY: Duration = Duration::from_millis(100);

/// How many characters of a dropped launch prompt its notice quotes.
const NOTICE_PROMPT_CHARS: usize = 60;

/// The notice the session's status row shows for a launch prompt that was
/// not typed (`specs/Configuration.md` § "The launch prompt of an `assembly`
/// launch"): the person who launched the session has to type it again, and
/// the log line alone would leave them waiting for it. The prompt is quoted
/// on one line, cut at [`NOTICE_PROMPT_CHARS`] characters. A prompt whose
/// submit key was withheld from a data-consent dialog has a notice too: the
/// dialog covers the composer, so nothing shows whether the prompt is there.
/// `None` for any other outcome: a typed prompt needs no notice, and one whose
/// submit is not confirmed is in the agent's composer, where they see it.
pub fn launch_prompt_dropped_notice(prompt: &str, outcome: &PromptOutcome) -> Option<String> {
    let what = match outcome {
        PromptOutcome::NotDelivered(reason) => {
            format!("launch prompt not typed ({reason}); type it again")
        }
        PromptOutcome::Ambiguous(reason) if reason == SUBMIT_WITHHELD => format!(
            "launch prompt not submitted ({reason}); submit it, or type it again if the agent's \
             input is empty"
        ),
        _ => return None,
    };
    let one_line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let quoted = if one_line.chars().count() > NOTICE_PROMPT_CHARS {
        let cut: String = one_line.chars().take(NOTICE_PROMPT_CHARS).collect();
        format!("{cut}\u{2026}")
    } else {
        one_line
    };
    Some(format!("{what}: {quoted}"))
}

/// A delivered prompt's text as it is pasted: line endings made line feeds
/// (a carriage return would submit inside the paste), then every other
/// control character replaced ([`paste_safe`]). Not made inert: it is the
/// operator's own text.
pub fn prompt_paste_text(text: &str) -> String {
    paste_safe(&text.replace("\r\n", "\n").replace('\r', "\n"))
}

/// What a pasted injection answers once its submit key is written.
#[derive(Debug)]
enum InFlightAnswer {
    /// A notice: the injector's reply.
    Notice(oneshot::Sender<bool>),
    /// A delivered prompt: its operation id.
    Prompt(String),
}

/// An injection pasted into the agent whose submit key is pending.
#[derive(Debug)]
pub struct InFlight {
    /// When to send the submit key.
    pub submit_at: tokio::time::Instant,
    /// Operator input that arrived meanwhile, written after the submit key.
    pub held_operator_input: Vec<u8>,
    answer: InFlightAnswer,
    injection_id: String,
    /// Since when the looks before the submit key are unsure.
    unsure_since: Option<Instant>,
}

/// The recorder loop's TUI-injection state: the prompt gate, which follows the
/// agent's input and turn boundaries for the whole recording; the one notice
/// decision it accepts and, once armed, the injector's channels; the prompts
/// delivered to the session; and the injection in flight.
#[derive(Debug)]
pub struct TuiInjectionHost {
    gate: PromptGate,
    state: HostState,
    prompts: BoundaryPrompts,
    in_flight: Option<InFlight>,
    verifying: Option<Verifying>,
    /// The idle backstop's clock, when the decision armed the backstop.
    backstop: Option<std::sync::Arc<BackstopClock>>,
    /// Whether this recording already took its launch prompt
    /// ([`Self::enqueue_launch_prompt`]): it takes one.
    launch_prompt_taken: bool,
    /// The launch prompt's text, kept for the notice a dropped one shows.
    launch_prompt_text: Option<String>,
    /// What the session's status row says about a launch prompt that was
    /// not typed ([`launch_prompt_dropped_notice`]), until the person at the
    /// terminal submits something of their own.
    launch_prompt_notice: Option<String>,
    /// Whether that notice is about a withheld submit key: the keys that answer
    /// the dialog do not clear it.
    launch_prompt_withheld: bool,
    /// Whether keys of the operator's were not sent because of a data-consent
    /// dialog, until they submit text or the agent starts a turn.
    keys_not_sent: bool,
}

impl Default for TuiInjectionHost {
    fn default() -> Self {
        Self {
            // A prompt lands at the next turn unless the launch armed notices
            // for a steering agent (`accept`).
            gate: PromptGate::new(InjectionBoundary::NextTurn),
            state: HostState::default(),
            prompts: BoundaryPrompts::default(),
            in_flight: None,
            verifying: None,
            backstop: None,
            launch_prompt_taken: false,
            launch_prompt_text: None,
            launch_prompt_notice: None,
            launch_prompt_withheld: false,
            keys_not_sent: false,
        }
    }
}

#[derive(Debug, Default)]
enum HostState {
    /// No decision yet.
    #[default]
    Undecided,
    /// The launch declined, or the recording cannot host injection.
    Declined,
    /// Injecting.
    Armed(Box<Armed>),
}

#[derive(Debug)]
struct Armed {
    offers: mpsc::Sender<()>,
    events: mpsc::UnboundedReceiver<InjectorEvent>,
    offer_outstanding: bool,
    /// Why the gate was last found closed, so a change is logged once.
    last_hold: Option<Hold>,
    /// The queue may hold something not yet offered: at the start, after the
    /// daemon says it changed, and after an offer that did not find it empty.
    /// Cleared when an offer is dispatched, so a change that lands during
    /// the offer is not lost.
    pending: bool,
    /// Whether the last offer found the queue empty ([`Injector::idle_flag`]).
    idle: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The daemon's wait for the queue, when this session has a route to it.
    wake: Option<crate::injection_wake::WakeWaiter>,
}

impl TuiInjectionHost {
    /// Whether the recorder is injecting.
    pub fn is_armed(&self) -> bool {
        matches!(self.state, HostState::Armed(_))
    }

    /// Take the launch's decision (serialized), once per recording.
    ///
    /// `recorder_session` is this recording's session; a decision for any
    /// other session is refused without consuming the recording's one
    /// decision. `scope` resolves the queue scope for an accepted, armed
    /// decision (production: [`InjectionScope::resolve`] over the process
    /// environment). Returns `Ok(armed)` or why the decision was refused.
    pub fn accept(
        &mut self,
        bytes: &[u8],
        recorder_session: Option<&str>,
        scope: impl FnOnce(&str) -> Option<InjectionScope>,
    ) -> Result<bool, String> {
        if !matches!(self.state, HostState::Undecided) {
            return Err(
                "this recording already took its TUI-injection decision; a later one is refused"
                    .to_string(),
            );
        }
        let decision = TuiInjectDecision::from_bytes(bytes).map_err(|error| error.to_string())?;
        let Some(recorder_session) = recorder_session else {
            self.state = HostState::Declined;
            return Err("this recording has no session, so it hosts no TUI injection".to_string());
        };
        if decision.session_id != recorder_session {
            return Err(format!(
                "the decision is for session {}, and this recording is session {recorder_session}",
                decision.session_id
            ));
        }
        // A session another channel serves gets the idle backstop
        // (ANC-AREQ7) at its verified TUI boundary, when the launch armed it.
        let (boundary, backstop) = match (decision.boundary, decision.idle_backstop) {
            (Some(boundary), _) => (boundary, None),
            (None, Some(backstop)) => (
                backstop.boundary,
                Some(std::sync::Arc::new(BackstopClock::new(
                    Duration::from_millis(backstop.after_ms),
                ))),
            ),
            (None, None) => {
                info!(
                    component = COMPONENT,
                    operation = OPERATION,
                    session_id = %recorder_session,
                    agent = %decision.agent,
                    reason = decision.reason.as_deref().unwrap_or_default(),
                    "the launch declined TUI injection for this session"
                );
                self.state = HostState::Declined;
                return Ok(false);
            }
        };
        let Some(scope) = scope(recorder_session) else {
            self.state = HostState::Declined;
            return Err(
                "the daemon database path could not be resolved, so nothing can be claimed"
                    .to_string(),
            );
        };
        info!(
            component = COMPONENT,
            operation = OPERATION,
            session_id = %scope.session_id,
            agent = %decision.agent,
            agent_version = decision.agent_version.as_deref().unwrap_or_default(),
            tier = boundary.tier_name(),
            database = %scope.database.display(),
            endpoint = scope.endpoint.as_ref().map(|path| path.display().to_string()).unwrap_or_default(),
            backstop_ms = decision.idle_backstop.map(|backstop| backstop.after_ms),
            "TUI injection armed: queued events are typed into the agent at its boundary (as \
             the idle backstop when backstop_ms is set: only a message no turn picked up)"
        );
        let injector = match &backstop {
            Some(clock) => Injector::backstop(scope, boundary, std::sync::Arc::clone(clock)),
            None => Injector::new(scope, boundary),
        };
        self.backstop = backstop;
        let idle = injector.idle_flag();
        let (offers, events) = spawn_injector(injector);
        // What the gate has observed so far (the composer, the boundary) is
        // kept; only the boundary it opens at follows the decision.
        self.gate.boundary = boundary;
        self.state = HostState::Armed(Box::new(Armed {
            offers,
            events,
            offer_outstanding: false,
            last_hold: None,
            pending: true,
            idle,
            wake: crate::injection_wake::WakeWaiter::from_env(),
        }));
        Ok(true)
    }

    /// Mark the recording as unable to host injection (a backend without a
    /// composition model), so no later decision arms it.
    pub fn decline(&mut self) {
        if matches!(self.state, HostState::Undecided) {
            self.state = HostState::Declined;
        }
    }

    /// The agent reported its turn end.
    pub fn turn_ended(&mut self, now: Instant) {
        self.gate.observe_turn_ended(now);
        self.start_launch_prompt_hold(now, "the agent reported a turn boundary");
    }

    /// The agent reported a turn start. After a delivered prompt, that is the
    /// turn it submitted: the prompt is processed.
    pub fn turn_started(&mut self) {
        self.turn_started_at(Instant::now());
    }

    /// [`Self::turn_started`] at `now`.
    pub fn turn_started_at(&mut self, now: Instant) {
        self.start_launch_prompt_hold(now, "the agent reported a turn boundary");
        self.gate.observe_turn_started();
        self.keys_not_sent = false;
        if std::mem::take(&mut self.launch_prompt_withheld) {
            self.launch_prompt_notice = None;
        }
        if let Some(clock) = &self.backstop {
            clock.turn_started(Instant::now());
        }
        if self.in_flight.is_some() {
            return;
        }
        // A turn that starts while the submit is being confirmed is the
        // confirmation: the prompt was submitted, and, when it was submitted
        // at the agent's prompt, this is its turn.
        if let Some(verifying) = self.verifying.take() {
            self.prompts.answer(verifying.operation_id.clone(), PromptOutcome::Delivered);
            if verifying.at_prompt && !self.prompts.awaits_turn_start() {
                self.prompts.answer(verifying.operation_id, PromptOutcome::Processed);
            }
            self.prompts.awaiting_processed = None;
            self.prompts.turn_start_unattributable = false;
            self.prompts.release = verifying.held_operator_input;
            return;
        }
        let unattributable = std::mem::take(&mut self.prompts.turn_start_unattributable);
        if let Some(operation_id) = self.prompts.awaiting_processed.take() {
            if unattributable {
                debug!(
                    component = COMPONENT,
                    operation = OPERATION,
                    operation_id = %operation_id,
                    "a turn started that more than one delivered prompt waited for; it is \
                     credited to neither"
                );
            } else {
                self.prompts.answer(operation_id, PromptOutcome::Processed);
            }
        }
    }

    /// Route operator input: `Some(bytes)` to write to the PTY now, or `None`
    /// when an injection's submit key is pending and the input is held until
    /// after it. Every byte written is fed to the composer model.
    pub fn operator_input<'a>(&mut self, bytes: &'a [u8], now: Instant) -> Option<&'a [u8]> {
        if let Some(in_flight) = self.in_flight.as_mut() {
            in_flight.held_operator_input.extend_from_slice(bytes);
            return None;
        }
        if let Some(verifying) = self.verifying.as_mut() {
            verifying.held_operator_input.extend_from_slice(bytes);
            return None;
        }
        self.operator_wrote(bytes, now);
        Some(bytes)
    }

    /// Whether the operator typed text at the agent that they have not
    /// submitted, as far as the composer model follows their keys.
    pub fn operator_draft_pending(&self) -> bool {
        !self.gate.composer.is_empty()
    }

    /// A data-consent dialog came up while the operator's `held` keys waited:
    /// send only their Ctrl+C through `write`, and have the status row say that
    /// the rest was not sent.
    fn keep_keys_from_the_dialog(
        &mut self,
        held: &[u8],
        now: Instant,
        write: &mut impl FnMut(&[u8]) -> bool,
    ) {
        let (interrupts, mut not_sent) = interrupt_keys(held);
        if !interrupts.is_empty() {
            if write(&interrupts) {
                self.operator_wrote(&interrupts, now);
            } else {
                not_sent = true;
            }
        }
        if not_sent {
            self.keys_not_sent = true;
            warn!(
                component = COMPONENT,
                operation = OPERATION,
                bytes = held.len(),
                "a dialog came up; the operator\'s input typed just before it was not sent"
            );
        }
    }

    /// The operator's `bytes` are written to the agent now. A submit of
    /// theirs starts a turn of their own, so a turn start a delivered prompt
    /// still waits for may be theirs: it is credited to no prompt.
    fn operator_wrote(&mut self, bytes: &[u8], now: Instant) {
        let submitted = self.gate.observe_operator_input(bytes, now);
        if submitted && self.prompts.awaits_turn_start() {
            self.prompts.awaiting_processed = None;
            self.prompts.turn_start_unattributable = true;
        }
        // The person typed something of their own (the dropped launch prompt
        // again, or not): the notices have been seen. Those about a
        // data-consent dialog stay while they answer it.
        if submitted && (self.gate.submitted_text || !self.launch_prompt_withheld) {
            self.launch_prompt_notice = None;
            self.launch_prompt_withheld = false;
        }
        if submitted && self.gate.submitted_text {
            self.keys_not_sent = false;
        }
    }

    /// Offer the injector a chance to deliver when the gate is open, no offer
    /// is outstanding and no delivered prompt waits (a prompt goes first).
    pub fn maybe_offer(&mut self, now: Instant, screen: impl FnOnce() -> ScreenFacts) {
        let HostState::Armed(armed) = &mut self.state else {
            return;
        };
        if armed.offer_outstanding || !self.prompts.queue.is_empty() {
            return;
        }
        let verdict = if self.in_flight.is_some() || self.verifying.is_some() {
            Err(Hold::InFlight)
        } else {
            self.gate.check_input(now).and_then(|()| self.gate.check(now, screen()))
        };
        let hold = verdict.err();
        if hold != armed.last_hold {
            debug!(
                component = COMPONENT,
                operation = OPERATION,
                ?hold,
                "the TUI injection gate changed state"
            );
            armed.last_hold = hold;
        }
        if hold.is_none() && armed.offers.try_send(()).is_ok() {
            armed.offer_outstanding = true;
            armed.pending = false;
        }
    }

    /// Whether the recorder must keep offering on its timer: the queue may
    /// hold something not yet offered, or the daemon does not hold a wait
    /// that would say when it changes (the fallback poll). Delivered prompts
    /// waiting for the boundary also need the timer.
    pub fn needs_offer_ticks(&self) -> bool {
        if !self.prompts.queue.is_empty() {
            return true;
        }
        match &self.state {
            HostState::Armed(armed) => {
                armed.pending || !armed.wake.as_ref().is_some_and(|wake| wake.holding())
            }
            _ => false,
        }
    }

    /// The next event from the injector; pending forever when not armed.
    pub async fn next_event(&mut self) -> Option<InjectorEvent> {
        match &mut self.state {
            HostState::Armed(armed) => match armed.wake.as_mut() {
                Some(wake) => tokio::select! {
                    event = armed.events.recv() => event,
                    () = wake.changed() => Some(InjectorEvent::QueueMayHaveChanged),
                },
                None => armed.events.recv().await,
            },
            _ => std::future::pending().await,
        }
    }

    /// Handle an injector event. For a delivery whose gate is still open,
    /// returns the bytes to paste now (the caller writes them to the PTY and
    /// reports the outcome with [`Self::paste_outcome`]); otherwise answers
    /// the injector itself.
    pub fn handle_event(
        &mut self,
        event: InjectorEvent,
        now: Instant,
        screen: impl FnOnce() -> ScreenFacts,
    ) -> Option<(Vec<u8>, PendingPaste)> {
        let HostState::Armed(armed) = &mut self.state else {
            return None;
        };
        match event {
            InjectorEvent::QueueMayHaveChanged => {
                armed.pending = true;
                self.maybe_offer(now, screen);
                None
            }
            InjectorEvent::Finished => {
                armed.offer_outstanding = false;
                // An offer that did not find the queue empty may have left
                // events (a batch beyond the bound, a claim lost, a failed
                // read): look again on the timer until one does.
                if !armed.idle.load(std::sync::atomic::Ordering::Acquire) {
                    armed.pending = true;
                }
                None
            }
            InjectorEvent::Deliver(delivery) => {
                // A delivered prompt that arrived during the claim goes first;
                // the batch's claim is given back and it stays queued.
                let verdict = if !self.prompts.queue.is_empty()
                    || self.in_flight.is_some()
                    || self.verifying.is_some()
                {
                    Err(Hold::InFlight)
                } else {
                    self.gate.check(now, screen())
                };
                match verdict {
                    Ok(()) => Some((paste_bytes(&delivery.text), PendingPaste(delivery))),
                    Err(hold) => {
                        debug!(
                            component = COMPONENT,
                            operation = OPERATION,
                            injection_id = %delivery.injection_id,
                            ?hold,
                            "the prompt closed between the claim and the write; not typing"
                        );
                        let _ = delivery.reply.send(false);
                        None
                    }
                }
            }
        }
    }

    /// Report whether the paste [`Self::handle_event`] returned was written.
    pub fn paste_outcome(
        &mut self,
        pending: PendingPaste,
        written: bool,
        now: tokio::time::Instant,
    ) {
        let PendingPaste(delivery) = pending;
        if !written {
            let _ = delivery.reply.send(false);
            return;
        }
        self.gate.paste_written();
        self.in_flight = Some(InFlight {
            submit_at: now + SUBMIT_DELAY,
            held_operator_input: Vec::new(),
            answer: InFlightAnswer::Notice(delivery.reply),
            injection_id: delivery.injection_id,
            unsure_since: None,
        });
    }

    /// Take a prompt delivered to the session (`SendPromptOperation`) to type
    /// at the agent's prompt boundary. An operation already answered is
    /// answered again, and one already held is not queued twice
    /// (`specs/Session-Lifecycle.md` § Unified Delivery, "At most once").
    pub fn enqueue_prompt(&mut self, operation_id: String, text: String, now: Instant) {
        if let Some(outcome) = self.prompts.answered(&operation_id).cloned() {
            self.prompts.outbox.push(PromptAck {
                operation_id,
                outcome,
            });
            return;
        }
        let in_flight = matches!(
            self.in_flight.as_ref().map(|in_flight| &in_flight.answer),
            Some(InFlightAnswer::Prompt(id)) if *id == operation_id
        );
        let verifying = self
            .verifying
            .as_ref()
            .is_some_and(|verifying| verifying.operation_id == operation_id);
        if in_flight || verifying || self.prompts.holds(&operation_id) {
            return;
        }
        info!(
            component = COMPONENT,
            operation = OPERATION,
            operation_id = %operation_id,
            queued = self.prompts.queue.len(),
            "holding a delivered prompt for the agent's prompt boundary"
        );
        self.prompts.queue.push_back(QueuedPrompt {
            operation_id,
            text,
            expires_at: Some(now + PROMPT_HOLD),
        });
    }

    /// Take the launch's own prompt ([`ah_recorder::ipc::Request::LaunchPrompt`])
    /// to type at the agent's prompt boundary, as a user message of its own
    /// after the agent's first turn (`specs/Configuration.md` § "The launch
    /// prompt of an `assembly` launch"). It goes first in the queue, under
    /// [`LAUNCH_PROMPT_OPERATION_ID`], and is then typed, confirmed and
    /// answered like a delivered prompt.
    ///
    /// Its hold bound ([`PROMPT_HOLD`]) does not start here: it starts once
    /// the agent has started ([`Self::launch_prompt_agent_started`]), so the
    /// time the launch spends before the agent runs does not use it up.
    ///
    /// `ah agent start` sends it before the agent starts, and the IPC socket
    /// is reachable from the agent, so the request must carry `presented`,
    /// the token this recording handed only the launch it records
    /// (`expected`, [`ah_recorder::ipc::LAUNCH_PROMPT_TOKEN_ENV`]): one
    /// without it is refused and does not use up the recording's one launch
    /// prompt. A recording takes one: a second is refused, as is a blank
    /// prompt.
    ///
    /// # Errors
    ///
    /// Why the prompt was refused; the launch then keeps it in the agent's
    /// first turn.
    pub fn enqueue_launch_prompt(
        &mut self,
        expected_token: &str,
        presented_token: &str,
        text: String,
    ) -> Result<(), String> {
        if !ah_recorder::ipc::launch_prompt_token_matches(expected_token, presented_token) {
            return Err("the launch prompt does not carry this recording's token".to_string());
        }
        if self.launch_prompt_taken {
            return Err("this recording already took its launch prompt".to_string());
        }
        if text.trim().is_empty() {
            return Err("the launch prompt is blank".to_string());
        }
        self.launch_prompt_taken = true;
        info!(
            component = COMPONENT,
            operation = OPERATION,
            queued = self.prompts.queue.len(),
            "holding the launch prompt for the agent's prompt boundary after its first turn"
        );
        self.launch_prompt_text = Some(text.clone());
        self.prompts.queue.push_front(QueuedPrompt {
            operation_id: LAUNCH_PROMPT_OPERATION_ID.to_string(),
            text,
            expires_at: None,
        });
        Ok(())
    }

    /// The launch that handed over the launch prompt is starting the agent
    /// (`ah_recorder::ipc::Request::LaunchPromptAgentStarted`, with the
    /// recording's token): the launch prompt's hold bound starts at `now`.
    ///
    /// # Errors
    ///
    /// A report without this recording's token is refused and changes
    /// nothing.
    pub fn launch_prompt_agent_started(
        &mut self,
        expected_token: &str,
        presented_token: &str,
        now: Instant,
    ) -> Result<(), String> {
        if !ah_recorder::ipc::launch_prompt_token_matches(expected_token, presented_token) {
            return Err("the report does not carry this recording's token".to_string());
        }
        self.start_launch_prompt_hold(now, "the launch is starting the agent");
        Ok(())
    }

    /// Start the launch prompt's hold bound at `now`, if the prompt is held
    /// and its hold has not started yet. The launch reports when it starts
    /// the agent; a turn boundary the agent reports is proof it runs, so it
    /// starts the hold too when that report never came.
    fn start_launch_prompt_hold(&mut self, now: Instant, why: &str) {
        let Some(prompt) = self.prompts.queue.iter_mut().find(|prompt| {
            prompt.operation_id == LAUNCH_PROMPT_OPERATION_ID && prompt.expires_at.is_none()
        }) else {
            return;
        };
        prompt.expires_at = Some(now + PROMPT_HOLD);
        info!(
            component = COMPONENT,
            operation = OPERATION,
            hold_secs = PROMPT_HOLD.as_secs(),
            reason = why,
            "the launch prompt's hold starts: the agent has started"
        );
    }

    /// What the session's status row says about the launch prompt: that it
    /// was not typed, until the person at the terminal submits something of
    /// their own. `None` otherwise.
    pub fn launch_prompt_notice(&self) -> Option<&str> {
        self.launch_prompt_notice.as_deref()
    }

    /// Everything the session's status row says about what was not typed:
    /// [`Self::launch_prompt_notice`], keys of the operator's that were not sent,
    /// and a paste that may still be in the agent's composer. The last two come
    /// from a data-consent dialog.
    pub fn status_notice(&self) -> Option<String> {
        let paste_left = self.gate.paste_left_behind && !self.launch_prompt_withheld;
        let notices: Vec<&str> = [
            self.keys_not_sent.then_some(KEYS_NOT_SENT_NOTICE),
            self.launch_prompt_notice(),
            paste_left.then_some(PASTE_LEFT_NOTICE),
        ]
        .into_iter()
        .flatten()
        .collect();
        (!notices.is_empty()).then(|| notices.join(" \u{b7} "))
    }

    /// The next delivered prompt to paste, when the gate is open: the bytes to
    /// write to the PTY now, reported back with [`Self::prompt_paste_outcome`].
    /// A prompt that waited past [`PROMPT_HOLD`] is answered as not delivered
    /// first.
    pub fn next_prompt_paste(
        &mut self,
        now: Instant,
        screen: impl FnOnce() -> ScreenFacts,
    ) -> Option<(Vec<u8>, PendingPrompt)> {
        while self
            .prompts
            .queue
            .front()
            .is_some_and(|prompt| prompt.expires_at.is_some_and(|at| now >= at))
        {
            if let Some(prompt) = self.prompts.queue.pop_front() {
                let reason = hold_reason(self.prompts.last_hold);
                warn!(
                    component = COMPONENT,
                    operation = OPERATION,
                    operation_id = %prompt.operation_id,
                    %reason,
                    "a delivered prompt was not typed"
                );
                self.prompts.answer(prompt.operation_id, PromptOutcome::NotDelivered(reason));
            }
        }
        self.prompts.queue.front()?;
        let launch_prompt = self
            .prompts
            .queue
            .front()
            .is_some_and(|prompt| prompt.operation_id == LAUNCH_PROMPT_OPERATION_ID);
        let verdict = if self.in_flight.is_some() || self.verifying.is_some() {
            Err(Hold::InFlight)
        } else if launch_prompt {
            self.gate
                .check_turn_ended(now)
                .and_then(|()| self.gate.check_input(now))
                .and_then(|()| self.gate.check(now, screen()))
        } else {
            self.gate.check_input(now).and_then(|()| self.gate.check(now, screen()))
        };
        if let Err(hold) = verdict {
            if self.prompts.last_hold != Some(hold) {
                debug!(
                    component = COMPONENT,
                    operation = OPERATION,
                    ?hold,
                    "a delivered prompt waits for the agent's prompt"
                );
            }
            self.prompts.last_hold = Some(hold);
            return None;
        }
        let prompt = self.prompts.queue.pop_front()?;
        self.prompts.last_hold = None;
        Some((
            paste_bytes(&prompt_paste_text(&prompt.text)),
            PendingPrompt(prompt.operation_id),
        ))
    }

    /// Report whether the paste [`Self::next_prompt_paste`] returned was
    /// written.
    pub fn prompt_paste_outcome(
        &mut self,
        pending: PendingPrompt,
        written: bool,
        now: tokio::time::Instant,
    ) {
        let PendingPrompt(operation_id) = pending;
        if !written {
            self.prompts.answer(
                operation_id,
                PromptOutcome::NotDelivered("the agent's terminal refused the paste".to_string()),
            );
            return;
        }
        self.gate.paste_written();
        self.in_flight = Some(InFlight {
            submit_at: now + SUBMIT_DELAY,
            held_operator_input: Vec::new(),
            injection_id: operation_id.clone(),
            answer: InFlightAnswer::Prompt(operation_id),
            unsure_since: None,
        });
    }

    /// The answers for delivered prompts not yet sent, oldest first. A
    /// launch prompt answered as not delivered leaves its notice
    /// ([`Self::launch_prompt_notice`]).
    pub fn take_prompt_acks(&mut self) -> Vec<PromptAck> {
        let acks = std::mem::take(&mut self.prompts.outbox);
        for ack in acks.iter().filter(|ack| ack.operation_id == LAUNCH_PROMPT_OPERATION_ID) {
            if let Some(notice) = self
                .launch_prompt_text
                .as_deref()
                .and_then(|text| launch_prompt_dropped_notice(text, &ack.outcome))
            {
                self.launch_prompt_withheld = matches!(ack.outcome, PromptOutcome::Ambiguous(_));
                self.launch_prompt_notice = Some(notice);
            }
        }
        acks
    }

    /// The recording is ending: every prompt still held is answered as not
    /// delivered, and one whose submit key is pending as ambiguous.
    pub fn abandon_prompts(&mut self) {
        while let Some(prompt) = self.prompts.queue.pop_front() {
            self.prompts.answer(
                prompt.operation_id,
                PromptOutcome::NotDelivered("the recording ended before it was typed".to_string()),
            );
        }
        if let Some(InFlight {
            answer: InFlightAnswer::Prompt(operation_id),
            ..
        }) = self.in_flight.take()
        {
            self.prompts.answer(
                operation_id,
                PromptOutcome::Ambiguous(
                    "the recording ended after the paste, before its submit key".to_string(),
                ),
            );
        }
        if let Some(verifying) = self.verifying.take() {
            self.prompts.answer(
                verifying.operation_id,
                PromptOutcome::Ambiguous(
                    "the recording ended before the submit was confirmed".to_string(),
                ),
            );
        }
    }

    /// When the look at the composer that confirms a delivered prompt's
    /// submit is due; `None` when none is being confirmed.
    pub fn verify_due(&self) -> Option<tokio::time::Instant> {
        self.verifying.as_ref().map(|verifying| verifying.check_at)
    }

    /// Operator input held while a submit was confirmed and released by a
    /// turn start, to write to the agent now.
    pub fn take_released_input(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.prompts.release)
    }

    /// Confirm a delivered prompt's submit by its composer (`composer`, read
    /// now), as `fleet-campaign send` does: an empty composer is a submitted
    /// prompt; text still there gets the submit key again through `write`, up
    /// to [`SUBMIT_ATTEMPTS`] presses, and then the prompt is answered as
    /// ambiguous: it was pasted and is still in the composer, so it must not
    /// be sent again. A composer the screen cannot read leaves the submit
    /// unconfirmed. Operator input held meanwhile is written once the prompt
    /// is settled. When the prompt's text is still in the composer, the
    /// operator's keys join it there, visibly, without their carriage returns
    /// and line feeds, so no Enter of theirs submits the two as one turn.
    ///
    /// While `look` sees a data-consent dialog, the submit key is not pressed
    /// again: the submit is left unconfirmed, and the operator's held keys are
    /// treated as in [`Self::submit`]. An unsure look puts the confirmation off.
    pub fn verify(
        &mut self,
        now: Instant,
        look: ConsentLook,
        composer: ComposerOnScreen,
        mut write: impl FnMut(&[u8]) -> bool,
    ) {
        let Some(mut verifying) = self.verifying.take() else {
            return;
        };
        if put_off(look, &mut verifying.unsure_since, now) {
            verifying.check_at = tokio::time::Instant::now() + UNSURE_RETRY;
            self.verifying = Some(verifying);
            return;
        }
        if !look.is_clear() {
            self.gate.submit_withheld();
            self.prompts.answer(verifying.operation_id, PromptOutcome::Unconfirmed);
            self.keep_keys_from_the_dialog(&verifying.held_operator_input, now, &mut write);
            return;
        }
        verifying.unsure_since = None;
        let mut left_in_composer = false;
        match composer {
            ComposerOnScreen::Empty => {
                info!(
                    component = COMPONENT,
                    operation = OPERATION,
                    operation_id = %verifying.operation_id,
                    attempts = verifying.attempts,
                    "a delivered prompt was submitted"
                );
                self.prompts.delivered(verifying.operation_id, verifying.at_prompt);
            }
            ComposerOnScreen::Unknown => {
                info!(
                    component = COMPONENT,
                    operation = OPERATION,
                    operation_id = %verifying.operation_id,
                    attempts = verifying.attempts,
                    "a delivered prompt's submit key was written; the screen cannot show the \
                     composer, so the submit is unconfirmed"
                );
                self.prompts.answer(verifying.operation_id, PromptOutcome::Unconfirmed);
            }
            ComposerOnScreen::Text if verifying.attempts < SUBMIT_ATTEMPTS => {
                if write(SUBMIT) {
                    verifying.attempts += 1;
                    verifying.check_at = tokio::time::Instant::now() + VERIFY_AFTER_SUBMIT;
                    debug!(
                        component = COMPONENT,
                        operation = OPERATION,
                        operation_id = %verifying.operation_id,
                        attempts = verifying.attempts,
                        "a delivered prompt stayed in the composer; pressed its submit key again"
                    );
                    self.verifying = Some(verifying);
                    return;
                }
                left_in_composer = true;
                self.prompts.answer(
                    verifying.operation_id,
                    PromptOutcome::Ambiguous(
                        "the text stayed in the agent's composer and the submit key could not be \
                         written again"
                            .to_string(),
                    ),
                );
            }
            ComposerOnScreen::Text => {
                warn!(
                    component = COMPONENT,
                    operation = OPERATION,
                    operation_id = %verifying.operation_id,
                    "a delivered prompt stayed in the agent's composer after every submit key"
                );
                left_in_composer = true;
                self.prompts.answer(
                    verifying.operation_id,
                    PromptOutcome::Ambiguous(format!(
                        "the text stayed in the agent's composer after {SUBMIT_ATTEMPTS} presses \
                         of the submit key"
                    )),
                );
            }
        }
        if verifying.held_operator_input.is_empty() {
            return;
        }
        let mut held = verifying.held_operator_input;
        if left_in_composer {
            // The operator's keys join the prompt's text in the composer,
            // where they see both; only their submit keys are left out, so
            // nothing of theirs submits the two as one turn unseen.
            let dropped_submit_keys;
            (held, dropped_submit_keys) = without_submit_keys(&held);
            warn!(
                component = COMPONENT,
                operation = OPERATION,
                dropped_submit_keys,
                "a delivered prompt stayed in the composer; the operator's input typed meanwhile \
                 is written after it without its submit keys"
            );
            if held.is_empty() {
                return;
            }
        }
        self.operator_wrote(&held, now);
        let _ = write(&held);
    }

    /// When the pending submit key is due; `None` when nothing is in flight.
    pub fn submit_due(&self) -> Option<tokio::time::Instant> {
        self.in_flight.as_ref().map(|in_flight| in_flight.submit_at)
    }

    /// Send the pending submit key through `write`, then the operator input
    /// held meanwhile, and answer the injector or the prompt's sender.
    ///
    /// While `look` sees a data-consent dialog, the submit key is withheld: it
    /// would toggle or confirm the dialog. The notice or prompt is reported as
    /// not submitted, and nothing more is pasted until its text has left the
    /// composer. The operator's held keys are not sent either: they were typed
    /// for the composer while the paste and its confirmation were pending (a
    /// few seconds at most), and an Enter among them would confirm the dialog.
    /// The status row tells the operator to type them again
    /// ([`Self::status_notice`]). Their Ctrl+C is sent: it confirms nothing.
    ///
    /// An unsure look puts the submit key off, for [`UNSURE_LIMIT`] at most.
    pub fn submit(
        &mut self,
        now: Instant,
        look: ConsentLook,
        mut write: impl FnMut(&[u8]) -> bool,
    ) {
        let Some(mut in_flight) = self.in_flight.take() else {
            return;
        };
        if put_off(look, &mut in_flight.unsure_since, now) {
            in_flight.submit_at = tokio::time::Instant::now() + UNSURE_RETRY;
            self.in_flight = Some(in_flight);
            return;
        }
        let withhold = !look.is_clear();
        // Read before the submit moves the gate past the boundary.
        let at_prompt = self.gate.at_prompt_since.is_some();
        let submitted = !withhold && write(SUBMIT);
        if submitted {
            self.gate.injected(now);
        } else {
            if withhold {
                self.gate.submit_withheld();
            } else {
                self.gate.injection_abandoned();
            }
            warn!(
                component = COMPONENT,
                operation = OPERATION,
                injection_id = %in_flight.injection_id,
                withheld = withhold,
                "did not send the submit key after the paste"
            );
        }
        match in_flight.answer {
            InFlightAnswer::Notice(reply) => {
                let _ = reply.send(submitted);
            }
            InFlightAnswer::Prompt(operation_id) => {
                if submitted {
                    debug!(
                        component = COMPONENT,
                        operation = OPERATION,
                        operation_id = %operation_id,
                        "typed a delivered prompt and its submit key; confirming the submit"
                    );
                    // The operator's input waits for the confirmation, so a
                    // repeated submit key never sends text of theirs.
                    self.verifying = Some(Verifying {
                        operation_id,
                        attempts: 1,
                        check_at: tokio::time::Instant::now() + VERIFY_AFTER_SUBMIT,
                        held_operator_input: in_flight.held_operator_input,
                        unsure_since: None,
                        at_prompt,
                    });
                    return;
                } else {
                    self.prompts.answer(
                        operation_id,
                        PromptOutcome::Ambiguous(
                            if withhold {
                                SUBMIT_WITHHELD
                            } else {
                                "pasted, and its submit key could not be written"
                            }
                            .to_string(),
                        ),
                    );
                }
            }
        }
        if withhold {
            self.keep_keys_from_the_dialog(&in_flight.held_operator_input, now, &mut write);
        } else if !in_flight.held_operator_input.is_empty() {
            self.operator_wrote(&in_flight.held_operator_input, now);
            let _ = write(&in_flight.held_operator_input);
        }
    }
}

/// Whether a step waits for another look, because `look` is unsure and the
/// looks have not been unsure for [`UNSURE_LIMIT`] yet.
fn put_off(look: ConsentLook, unsure_since: &mut Option<Instant>, now: Instant) -> bool {
    look.is_unsure()
        && now.saturating_duration_since(*unsure_since.get_or_insert(now)) < UNSURE_LIMIT
}

/// `text` as one bracketed paste.
fn paste_bytes(text: &str) -> Vec<u8> {
    let mut paste = Vec::with_capacity(text.len() + PASTE_START.len() + PASTE_END.len());
    paste.extend_from_slice(PASTE_START);
    paste.extend_from_slice(text.as_bytes());
    paste.extend_from_slice(PASTE_END);
    paste
}

/// A paste [`TuiInjectionHost::handle_event`] asked the caller to write.
#[derive(Debug)]
pub struct PendingPaste(Delivery);

/// A delivered prompt's paste [`TuiInjectionHost::next_prompt_paste`] asked
/// the caller to write.
#[derive(Debug)]
pub struct PendingPrompt(String);

/// Log that a recorder backend received a decision it cannot host.
pub fn log_unhosted_decision(backend: &str) {
    info!(
        component = COMPONENT,
        operation = OPERATION,
        backend,
        "this recorder backend hosts no TUI injection; the session's queued events stay queued"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quiet(now: Instant) -> Instant {
        now + QUIET_AFTER_OPERATOR_INPUT + SETTLE_AFTER_BOUNDARY + Duration::from_millis(1)
    }

    const FREE: ScreenFacts = ScreenFacts {
        bracketed_paste: true,
        question_on_screen: false,
        composer: ComposerOnScreen::Empty,
    };

    /// A delivered prompt's answers, as the recorder sends them.
    fn acks(host: &mut TuiInjectionHost) -> Vec<(String, PromptOutcome)> {
        host.take_prompt_acks()
            .into_iter()
            .map(|ack| (ack.operation_id, ack.outcome))
            .collect()
    }

    /// Paste and submit the next delivered prompt, returning every byte
    /// written to the agent in order.
    fn type_next_prompt(host: &mut TuiInjectionHost, now: Instant) -> Option<Vec<Vec<u8>>> {
        let (paste, pending) = host.next_prompt_paste(now, || FREE)?;
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        let mut written = vec![paste];
        host.submit(now, ConsentLook::CLEAR, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        assert!(host.verify_due().is_some(), "the submit is confirmed next");
        host.verify(now, ConsentLook::CLEAR, ComposerOnScreen::Empty, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        Some(written)
    }

    /// The submit is confirmed by the composer, as `fleet-campaign send`
    /// confirms its Enter: nothing is answered at the carriage return; an
    /// empty composer confirms it; text that stays gets the submit key again,
    /// up to three presses, and then the prompt is not delivered.
    /// ANC-AREQ7's idle backstop: a message is due once it has waited the
    /// grace with no turn started since it was seen; it is typed with the
    /// events before it; a turn that starts first ends its wait for good.
    #[test]
    fn the_backstop_types_a_message_no_turn_picked_up_once_its_grace_passed() {
        let notice = |id: u64, kind: &str| AgentNotice {
            id,
            kind: kind.to_string(),
            severity: "info".to_string(),
            source: "session:ses-sender".to_string(),
            summary: "words".to_string(),
            follow_up: None,
            trust: ah_domain_types::notification_notice::NoticeTrust::External,
            retracted: false,
            supersedes: None,
            supersession: None,
        };
        let clock = BackstopClock::new(Duration::from_secs(10));
        let start = Instant::now();
        let queued = [
            notice(1, "session.finished"),
            notice(2, SESSION_MESSAGED_KIND),
        ];
        assert_eq!(clock.due_prefix(&queued, start), 0, "first seen now");
        assert_eq!(clock.due_prefix(&queued, start + Duration::from_secs(9)), 0);
        assert_eq!(
            clock.due_prefix(&queued, start + Duration::from_secs(10)),
            2,
            "the message is due, with the event before it"
        );
        // Only progress, no message: nothing is ever due.
        let progress = BackstopClock::new(Duration::ZERO);
        assert_eq!(
            progress.due_prefix(&[notice(3, "session.finished")], start),
            0
        );
        // A turn that starts before the grace passes ends the wait.
        let turned = BackstopClock::new(Duration::from_secs(10));
        assert_eq!(turned.due_prefix(&queued, start), 0);
        turned.turn_started(start + Duration::from_secs(1));
        assert_eq!(
            turned.due_prefix(&queued, start + Duration::from_secs(60)),
            0
        );
        // A message that arrives after that turn has a wait of its own.
        let later = [
            notice(2, SESSION_MESSAGED_KIND),
            notice(4, SESSION_MESSAGED_KIND),
        ];
        let seen = start + Duration::from_secs(2);
        assert_eq!(turned.due_prefix(&later, seen), 0);
        assert_eq!(turned.due_prefix(&later, seen + Duration::from_secs(10)), 2);
    }

    #[test]
    fn a_prompt_is_delivered_only_once_its_submit_is_confirmed() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "hello".into(), start);
        let (_, pending) = host.next_prompt_paste(quiet(start), || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        let mut written = Vec::new();
        host.submit(quiet(start), ConsentLook::CLEAR, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        assert!(
            acks(&mut host).is_empty(),
            "not delivered at the carriage return"
        );
        // Operator input while it is confirmed waits for it.
        assert_eq!(
            host.operator_input(b"typed\r\x1b[13u\x1b[D", quiet(start)),
            None
        );
        // The text stays: the submit key again, twice more.
        for press in 2..=SUBMIT_ATTEMPTS {
            host.verify(
                quiet(start),
                ConsentLook::CLEAR,
                ComposerOnScreen::Text,
                |bytes| {
                    written.push(bytes.to_vec());
                    true
                },
            );
            assert!(acks(&mut host).is_empty(), "press {press}");
        }
        assert_eq!(
            written,
            vec![b"\r".to_vec(); usize::from(SUBMIT_ATTEMPTS)],
            "three presses of the submit key, and never the operator's input"
        );
        host.verify(
            quiet(start),
            ConsentLook::CLEAR,
            ComposerOnScreen::Text,
            |bytes| {
                written.push(bytes.to_vec());
                true
            },
        );
        // notif-routing's review of step A (2026-12-08, defect 3): the text
        // was pasted and is still in the composer, so it is not "not
        // delivered" (a resend would type it twice). The operator's held keys
        // are written after it, where they see them, but never their Enter,
        // which would submit the two as one turn.
        let answers = acks(&mut host);
        assert!(
            matches!(&answers[..], [(id, PromptOutcome::Ambiguous(why))] if id == "op-1" && why.contains("stayed")),
            "{answers:?}"
        );
        let mut expected = vec![b"\r".to_vec(); usize::from(SUBMIT_ATTEMPTS)];
        // Neither Enter (a carriage return, the kitty protocol's), and the
        // other keys (a cursor key) whole.
        expected.push(b"typed\x1b[D".to_vec());
        assert_eq!(
            written, expected,
            "the held input follows a prompt left in the composer, without its submit key"
        );
        assert_eq!(host.verify_due(), None);
        assert_eq!(host.take_released_input(), Vec::<u8>::new());
    }

    /// notif-routing's review of step A (2026-12-08, item 5): a composer the
    /// screen cannot read does not confirm the submit. The prompt is
    /// answered unconfirmed, which the server records as accepted (never
    /// delivered, and never blocking the session's later prompts), and no
    /// later turn start is taken as its processing. The operator's held
    /// input is written: nothing shows the prompt is still in the composer.
    #[test]
    fn an_unreadable_composer_leaves_the_submit_unconfirmed() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "hello".into(), start);
        let (_, pending) = host.next_prompt_paste(quiet(start), || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        let mut written = Vec::new();
        host.submit(quiet(start), ConsentLook::CLEAR, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        assert_eq!(host.operator_input(b"typed", quiet(start)), None);
        host.verify(
            quiet(start),
            ConsentLook::CLEAR,
            ComposerOnScreen::Unknown,
            |bytes| {
                written.push(bytes.to_vec());
                true
            },
        );
        assert_eq!(
            acks(&mut host),
            vec![("op-1".into(), PromptOutcome::Unconfirmed)]
        );
        assert_eq!(written, vec![b"\r".to_vec(), b"typed".to_vec()]);
        host.turn_started();
        assert_eq!(acks(&mut host), vec![], "no turn is credited to it");
    }

    /// notif-routing's review of step A (2026-12-08, item 4): for a steering
    /// agent a prompt submitted while its turn runs is taken into that turn,
    /// so the next turn start is not its processing. One submitted at the
    /// agent's prompt is: the next turn start is the turn it submitted.
    #[test]
    fn a_turn_start_is_credited_only_to_a_prompt_submitted_at_the_prompt() {
        let type_one = |host: &mut TuiInjectionHost, id: &str, now: Instant| {
            host.enqueue_prompt(id.into(), "hello".into(), now);
            let (_, pending) = host.next_prompt_paste(quiet(now), || FREE).expect("paste");
            host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
            host.submit(quiet(now), ConsentLook::CLEAR, |_| true);
            host.verify(
                quiet(now),
                ConsentLook::CLEAR,
                ComposerOnScreen::Empty,
                |_| true,
            );
        };
        let start = Instant::now();

        // Mid-turn: the agent started a turn and has not ended it.
        let mut steering = TuiInjectionHost {
            gate: PromptGate::new(InjectionBoundary::MidTurnSteer),
            ..TuiInjectionHost::default()
        };
        steering.turn_started();
        type_one(&mut steering, "op-steer", start);
        assert_eq!(
            acks(&mut steering),
            vec![("op-steer".into(), PromptOutcome::Delivered)]
        );
        steering.turn_ended(start);
        steering.turn_started();
        assert_eq!(
            acks(&mut steering),
            vec![],
            "a later turn is not its processing"
        );

        // At the prompt: the next turn start is its turn.
        let mut idle = TuiInjectionHost {
            gate: PromptGate::new(InjectionBoundary::MidTurnSteer),
            ..TuiInjectionHost::default()
        };
        idle.turn_ended(start);
        type_one(&mut idle, "op-idle", start);
        assert_eq!(
            acks(&mut idle),
            vec![("op-idle".into(), PromptOutcome::Delivered)]
        );
        idle.turn_started();
        assert_eq!(
            acks(&mut idle),
            vec![("op-idle".into(), PromptOutcome::Processed)]
        );
    }

    /// The submit keys are left out by the composer model's rule: a pasted
    /// line break submits nothing and stays, as does an incomplete sequence.
    #[test]
    fn only_the_keys_the_composer_model_submits_on_are_left_out() {
        assert_eq!(
            without_submit_keys(b"a\rb\nc\x1b[13ud\x1b[200~x\ry\x1b[201~\x1b[1"),
            (b"abcd\x1b[200~x\ry\x1b[201~\x1b[1".to_vec(), 3)
        );
    }

    /// An operator submit between a delivered prompt and its turn start
    /// starts a turn of the operator's: the turn start that follows may be
    /// either's, so the prompt is not credited with it.
    #[test]
    fn an_operator_submit_before_the_turn_start_takes_the_credit_away() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "hello".into(), start);
        let (_, pending) = host.next_prompt_paste(quiet(start), || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        host.submit(quiet(start), ConsentLook::CLEAR, |_| true);
        host.verify(
            quiet(start),
            ConsentLook::CLEAR,
            ComposerOnScreen::Empty,
            |_| true,
        );
        assert_eq!(
            acks(&mut host),
            vec![("op-1".into(), PromptOutcome::Delivered)]
        );
        assert!(host.operator_input(b"mine\r", quiet(start)).is_some());
        host.turn_started();
        assert_eq!(acks(&mut host), vec![]);
    }

    /// Two delivered prompts that both wait for their turn start: the one
    /// that comes may be either's, so neither is credited with it, and the
    /// first is not silently replaced by the second.
    #[test]
    fn a_turn_start_two_prompts_wait_for_is_credited_to_neither() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        for id in ["op-1", "op-2"] {
            // A turn end with no turn start seen between (a missed hook).
            host.turn_ended(start);
            host.enqueue_prompt(id.into(), "hello".into(), start);
            let (_, pending) = host.next_prompt_paste(quiet(start), || FREE).expect("paste");
            host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
            host.submit(quiet(start), ConsentLook::CLEAR, |_| true);
            host.verify(
                quiet(start),
                ConsentLook::CLEAR,
                ComposerOnScreen::Empty,
                |_| true,
            );
        }
        assert_eq!(
            acks(&mut host),
            vec![
                ("op-1".into(), PromptOutcome::Delivered),
                ("op-2".into(), PromptOutcome::Delivered)
            ]
        );
        host.turn_started();
        assert_eq!(acks(&mut host), vec![]);
    }

    /// A turn that starts while the submit is being confirmed confirms it:
    /// delivered, and processed.
    #[test]
    fn a_turn_start_confirms_the_submit() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "hello".into(), start);
        let (_, pending) = host.next_prompt_paste(quiet(start), || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        host.submit(quiet(start), ConsentLook::CLEAR, |_| true);
        assert_eq!(host.operator_input(b"x", quiet(start)), None, "held");
        host.turn_started();
        assert_eq!(
            acks(&mut host),
            vec![
                ("op-1".into(), PromptOutcome::Delivered),
                ("op-1".into(), PromptOutcome::Processed)
            ]
        );
        assert_eq!(host.take_released_input(), b"x".to_vec());
        assert_eq!(host.verify_due(), None);
    }

    /// Text the screen shows in the composer closes the gate even when the
    /// composer model saw none (a draft restored after a resume): a prompt is
    /// never appended to it.
    #[test]
    fn text_on_the_screen_closes_the_gate_the_model_would_open() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "hello".into(), start);
        let draft_on_screen = ScreenFacts {
            composer: ComposerOnScreen::Text,
            ..FREE
        };
        assert!(host.next_prompt_paste(quiet(start), || draft_on_screen).is_none());
        let unknown = ScreenFacts {
            composer: ComposerOnScreen::Unknown,
            ..FREE
        };
        assert!(
            host.next_prompt_paste(quiet(start), || unknown).is_some(),
            "a screen that cannot say leaves it to the model"
        );
    }

    /// The defect agent-upgrades found (2026-12-08): a prompt to a session
    /// whose composer held an unsent note was typed after the note and never
    /// submitted. A delivered prompt waits while the composer holds text,
    /// and once the person submits (or clears) it, is typed at the next
    /// boundary as a paste of its own followed by the submit key: exactly
    /// one turn, carrying exactly the prompt. Then the turn it started marks
    /// it processed (`specs/Session-Lifecycle.md` § Unified Delivery).
    #[test]
    fn a_prompt_waits_while_the_composer_holds_text_and_is_then_one_turn_of_its_own() {
        let mut host = TuiInjectionHost::default();
        assert!(
            !host.is_armed(),
            "no notice decision: prompts still use the gate"
        );
        let start = Instant::now();
        host.turn_ended(start);
        assert_eq!(
            host.operator_input(b"DRAFT-NOTE", start),
            Some(&b"DRAFT-NOTE"[..])
        );
        host.enqueue_prompt("op-1".into(), "HUB-PROMPT".into(), start);
        assert!(host.needs_offer_ticks(), "a waiting prompt keeps the timer");
        assert!(
            host.next_prompt_paste(quiet(start), || FREE).is_none(),
            "the composer holds the note: nothing is typed"
        );
        assert!(acks(&mut host).is_empty());

        // The person submits the note: its own turn, then the agent's turn end.
        let later = quiet(start);
        host.operator_input(b"\r", later);
        assert!(
            host.next_prompt_paste(quiet(later), || FREE).is_none(),
            "the note's turn is running: no boundary yet"
        );
        let boundary = quiet(later);
        host.turn_ended(boundary);
        let written = type_next_prompt(&mut host, quiet(boundary)).expect("typed at the boundary");
        assert_eq!(
            written,
            vec![b"\x1b[200~HUB-PROMPT\x1b[201~".to_vec(), b"\r".to_vec()],
            "one paste of the prompt alone, then the submit key"
        );
        assert_eq!(
            acks(&mut host),
            vec![("op-1".into(), PromptOutcome::Delivered)]
        );
        assert!(!host.needs_offer_ticks());

        host.turn_started();
        assert_eq!(
            acks(&mut host),
            vec![("op-1".into(), PromptOutcome::Processed)]
        );
        host.turn_started();
        assert!(acks(&mut host).is_empty(), "processed once");
    }

    /// A prompt whose boundary never comes within [`PROMPT_HOLD`] is answered
    /// as not delivered, with the reason the gate last gave, and is never
    /// typed afterwards.
    #[test]
    fn a_prompt_held_past_the_hold_is_not_delivered_and_never_typed() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.operator_input(b"unsent", start);
        host.enqueue_prompt("op-late".into(), "late".into(), start);
        assert!(host.next_prompt_paste(quiet(start), || FREE).is_none());
        let expired = start + PROMPT_HOLD;
        assert!(host.next_prompt_paste(expired, || FREE).is_none());
        let answers = acks(&mut host);
        assert_eq!(answers.len(), 1, "{answers:?}");
        assert_eq!(answers[0].0, "op-late");
        assert!(
            matches!(&answers[0].1, PromptOutcome::NotDelivered(why) if why.contains("composer")),
            "{answers:?}"
        );
        host.operator_input(b"\x15\r", expired);
        host.turn_ended(expired);
        assert!(
            type_next_prompt(&mut host, quiet(expired)).is_none(),
            "an expired prompt is gone"
        );
    }

    /// At most once: an operation the recorder answered is answered again
    /// and not typed, and one it holds is not queued twice.
    #[test]
    fn a_repeated_operation_is_answered_again_and_never_typed_twice() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "once".into(), start);
        host.enqueue_prompt("op-1".into(), "once".into(), start);
        let written = type_next_prompt(&mut host, quiet(start)).expect("typed");
        assert_eq!(written[0], b"\x1b[200~once\x1b[201~".to_vec());
        assert_eq!(
            acks(&mut host),
            vec![("op-1".into(), PromptOutcome::Delivered)]
        );
        host.turn_started();
        let _ = acks(&mut host);
        host.turn_ended(quiet(start));
        host.enqueue_prompt("op-1".into(), "once".into(), quiet(start));
        assert_eq!(
            acks(&mut host),
            vec![("op-1".into(), PromptOutcome::Delivered)],
            "the repeat gets the same answer"
        );
        assert!(
            type_next_prompt(&mut host, quiet(quiet(start))).is_none(),
            "and is not typed again"
        );
    }

    /// Prompts are typed in order, one boundary each: the second waits for
    /// the turn the first started to end.
    #[test]
    fn prompts_are_typed_in_order_one_boundary_each() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-a".into(), "first".into(), start);
        host.enqueue_prompt("op-b".into(), "second".into(), start);
        let first = type_next_prompt(&mut host, quiet(start)).expect("first");
        assert_eq!(first[0], b"\x1b[200~first\x1b[201~".to_vec());
        assert!(
            type_next_prompt(&mut host, quiet(quiet(start))).is_none(),
            "the first prompt's turn runs"
        );
        host.turn_started();
        let boundary = quiet(quiet(start));
        host.turn_ended(boundary);
        let second = type_next_prompt(&mut host, quiet(boundary)).expect("second");
        assert_eq!(second[0], b"\x1b[200~second\x1b[201~".to_vec());
        let ids: Vec<String> = acks(&mut host)
            .into_iter()
            .filter(|(_, outcome)| *outcome == PromptOutcome::Delivered)
            .map(|(id, _)| id)
            .collect();
        assert_eq!(ids, vec!["op-a".to_string(), "op-b".to_string()]);
    }

    /// The launch prompt (`specs/Configuration.md` § "The launch prompt of
    /// an `assembly` launch") is typed after the agent's first turn, as a
    /// user message of its own: never while that turn runs, even into a
    /// steering agent whose gate takes delivered messages mid-turn, and
    /// before a message delivered meanwhile, which waits for the next
    /// boundary. Only a request carrying the recording's token is taken; a
    /// recording takes one, and a blank one is refused. Its
    /// answer carries [`LAUNCH_PROMPT_OPERATION_ID`], which the recorder logs
    /// instead of sending.
    #[test]
    fn the_launch_prompt_is_typed_after_the_first_turn_once_and_first() {
        const TOKEN: &str = "token-1";
        let start = Instant::now();
        for boundary in [InjectionBoundary::NextTurn, InjectionBoundary::MidTurnSteer] {
            let mut host = TuiInjectionHost {
                gate: PromptGate::new(boundary),
                ..TuiInjectionHost::default()
            };
            // Only the launch the recording handed its token to: a request
            // without it (a launch the agent makes of its own, which
            // inherits the socket) is refused and takes nothing.
            for wrong in ["", "token-2", "token-", "token-12"] {
                assert!(
                    host.enqueue_launch_prompt(TOKEN, wrong, "/evil".into()).is_err(),
                    "{boundary:?}: token {wrong:?}"
                );
            }
            assert!(
                host.enqueue_launch_prompt("", "", "/evil".into()).is_err(),
                "{boundary:?}: an empty token never matches"
            );
            assert!(
                host.enqueue_launch_prompt(TOKEN, TOKEN, "  \n".into()).is_err(),
                "blank"
            );
            host.enqueue_launch_prompt(TOKEN, TOKEN, "/review src/lib.rs".into())
                .expect("taken");
            assert!(
                host.enqueue_launch_prompt(TOKEN, TOKEN, "/other".into()).is_err(),
                "{boundary:?}: a recording takes one launch prompt"
            );
            host.enqueue_prompt("op-later".into(), "later".into(), start);

            // The agent's first turn (the session preamble) runs.
            host.turn_started();
            assert!(
                type_next_prompt(&mut host, quiet(start)).is_none(),
                "{boundary:?}: nothing is typed while the first turn runs"
            );
            let ended = quiet(start);
            host.turn_ended(ended);
            let typed = type_next_prompt(&mut host, quiet(ended)).expect("the launch prompt");
            assert_eq!(
                typed,
                vec![
                    b"\x1b[200~/review src/lib.rs\x1b[201~".to_vec(),
                    b"\r".to_vec()
                ],
                "{boundary:?}: the line as the user types it, then its submit"
            );
            assert_eq!(
                acks(&mut host),
                vec![(
                    LAUNCH_PROMPT_OPERATION_ID.to_string(),
                    PromptOutcome::Delivered
                )],
                "{boundary:?}"
            );
            if boundary == InjectionBoundary::NextTurn {
                assert!(
                    type_next_prompt(&mut host, quiet(quiet(ended))).is_none(),
                    "the delivered message waits for the launch prompt's turn to end"
                );
            }
        }
    }

    /// A host holding the launch prompt, with `before_first_turn` written
    /// by the person at the terminal before the agent reports any turn
    /// boundary, and the agent's first turn (the session preamble) run
    /// since: started and ended at the returned instant.
    fn launch_prompt_after_startup_input(before_first_turn: &[u8]) -> (TuiInjectionHost, Instant) {
        const TOKEN: &str = "token-1";
        let start = Instant::now();
        let mut host = TuiInjectionHost::default();
        host.enqueue_launch_prompt(TOKEN, TOKEN, "/review src/lib.rs".into())
            .expect("taken");
        assert!(host.operator_input(before_first_turn, start).is_some());
        let turn = quiet(start);
        host.turn_started_at(turn);
        host.turn_ended(turn);
        (host, turn)
    }

    /// The defect the SAC-M8 Grok run found (2026-12-09,
    /// `issues/2026-12-09-a-key-that-answers-an-agents-startup-dialog-holds-the-typed-launch-prompt.org`):
    /// Grok Build's folder-trust dialog, answered with `y` before the
    /// agent's first turn, held the launch prompt for the whole session,
    /// because the composer model counted the `y` as unsent text. A key
    /// typed before the agent's first turn boundary may have answered a
    /// startup dialog, so it holds the prompt only while the screen does not
    /// read the composer empty (`specs/Agent-Notification-Channel.md`
    /// § TUI injection, "The operator is not composing"). A screen that
    /// cannot say (an agent with no declaration, or a dialog still shown)
    /// or shows text still holds it.
    #[test]
    fn a_key_that_answered_a_startup_dialog_does_not_hold_the_launch_prompt() {
        for answer in [&b"y"[..], b"a", b"\x1b[B"] {
            let (mut host, turn) = launch_prompt_after_startup_input(answer);
            let unknown = ScreenFacts {
                composer: ComposerOnScreen::Unknown,
                ..FREE
            };
            assert!(
                host.next_prompt_paste(quiet(turn), || unknown).is_none(),
                "{answer:?}: a screen that cannot read the composer leaves the key counted"
            );
            assert_eq!(host.prompts.last_hold, Some(Hold::Composing));
            let text = ScreenFacts {
                composer: ComposerOnScreen::Text,
                ..FREE
            };
            assert!(
                host.next_prompt_paste(quiet(turn), || text).is_none(),
                "{answer:?}: the key is in the composer"
            );
            let typed = type_next_prompt(&mut host, quiet(turn))
                .unwrap_or_else(|| panic!("{answer:?}: the composer reads empty: typed"));
            assert_eq!(
                typed,
                vec![
                    b"\x1b[200~/review src/lib.rs\x1b[201~".to_vec(),
                    b"\r".to_vec()
                ],
                "{answer:?}: the launch prompt alone, as its own turn"
            );
        }
    }

    /// What the person types into the composer and leaves unsent still holds
    /// the launch prompt, whatever the screen reads: text typed after the
    /// agent's first turn boundary (during its first turn, or at its prompt
    /// after it), including text typed after a key that answered a startup
    /// dialog. The prompt is typed once they submit it, at the boundary after
    /// their turn.
    #[test]
    fn genuine_unsent_text_still_holds_the_launch_prompt() {
        let at_prompt = |host: &mut TuiInjectionHost, turn: Instant| {
            host.next_prompt_paste(quiet(turn), || FREE).is_none()
                && host.prompts.last_hold == Some(Hold::Composing)
        };

        // Typed during the first turn, after the dialog's `y`.
        let start = Instant::now();
        let mut host = TuiInjectionHost::default();
        host.enqueue_launch_prompt("t", "t", "/review src/lib.rs".into())
            .expect("taken");
        host.operator_input(b"y", start);
        host.turn_started_at(quiet(start));
        host.operator_input(b"half a thought", quiet(start));
        let turn = quiet(quiet(start));
        host.turn_ended(turn);
        assert!(at_prompt(&mut host, turn), "typed during the first turn");

        // Typed at the prompt after the first turn.
        let (mut host, turn) = launch_prompt_after_startup_input(b"y");
        host.operator_input(b"draft", turn);
        assert!(
            at_prompt(&mut host, quiet(turn)),
            "typed after the first turn"
        );
        // Erasing the draft is not enough while the model still counts the
        // `y` and the last input came after the first turn: the model is
        // trusted again, and it fails closed. Erased down to an empty line,
        // nothing holds it.
        let erased = quiet(quiet(turn));
        host.operator_input(b"\x7f\x7f\x7f\x7f\x7f", erased);
        assert!(
            at_prompt(&mut host, erased),
            "the model still counts the `y`"
        );
        host.operator_input(b"\x7f", erased);
        assert!(
            type_next_prompt(&mut host, quiet(erased)).is_some(),
            "erased to an empty line: the composer is empty"
        );

        // Submitted, the prompt waits for the boundary after their turn.
        let (mut host, turn) = launch_prompt_after_startup_input(b"y");
        host.operator_input(b"mine", turn);
        let submitted = quiet(turn);
        host.operator_input(b"\r", submitted);
        assert!(host.next_prompt_paste(quiet(submitted), || FREE).is_none());
        host.turn_ended(quiet(submitted));
        assert!(type_next_prompt(&mut host, quiet(quiet(submitted))).is_some());
    }

    /// The launch prompt's hold bound starts once the agent has started
    /// (operator decision, 2026-12-09; `specs/Configuration.md` § "The
    /// launch prompt of an `assembly` launch"), not at the hand-over: a
    /// launch that spends longer than the hold before it starts the agent
    /// (a consent question on the terminal) still has its prompt typed. The
    /// launch's report that it starts the agent starts the hold, only with
    /// the recording's token; without that report, the agent's first turn
    /// boundary does. A prompt dropped at the end of the hold leaves a
    /// notice on the session's status row naming it, which the person's next
    /// submit clears; a typed one leaves none.
    #[test]
    fn the_launch_prompts_hold_starts_with_the_agent_and_a_dropped_one_leaves_a_notice() {
        const TOKEN: &str = "token-1";
        let handed_over = Instant::now();
        let mut host = TuiInjectionHost::default();
        host.enqueue_launch_prompt(TOKEN, TOKEN, "/review\nsrc/lib.rs".into())
            .expect("taken");
        // Long after a hold counted from the hand-over would have ended, the
        // agent has not started: the prompt is still held.
        let late = handed_over + PROMPT_HOLD * 5;
        assert!(host.next_prompt_paste(late, || FREE).is_none());
        assert!(
            acks(&mut host).is_empty(),
            "not dropped before the agent started"
        );
        assert!(
            host.launch_prompt_agent_started(TOKEN, "token-2", late).is_err(),
            "another token starts nothing"
        );
        assert!(host.next_prompt_paste(late + PROMPT_HOLD, || FREE).is_none());
        assert!(
            acks(&mut host).is_empty(),
            "a refused report started no hold"
        );
        let started = late + PROMPT_HOLD;
        host.launch_prompt_agent_started(TOKEN, TOKEN, started)
            .expect("the agent started");
        assert!(
            host.next_prompt_paste(started + PROMPT_HOLD - Duration::from_secs(1), || FREE)
                .is_none()
        );
        assert!(acks(&mut host).is_empty(), "held for the whole bound");
        assert_eq!(host.launch_prompt_notice(), None);
        assert!(host.next_prompt_paste(started + PROMPT_HOLD, || FREE).is_none());
        let answers = acks(&mut host);
        assert!(
            matches!(
                answers.as_slice(),
                [(id, PromptOutcome::NotDelivered(why))]
                    if id == LAUNCH_PROMPT_OPERATION_ID && why.contains("prompt boundary")
            ),
            "{answers:?}"
        );
        let notice = host.launch_prompt_notice().expect("a dropped prompt leaves a notice");
        assert!(
            notice.contains("launch prompt not typed")
                && notice.contains("type it again: /review src/lib.rs"),
            "{notice}"
        );
        host.operator_input(b"/review src/lib.rs", started + PROMPT_HOLD);
        assert!(
            host.launch_prompt_notice().is_some(),
            "typing alone keeps it"
        );
        host.operator_input(b"\r", started + PROMPT_HOLD);
        assert_eq!(
            host.launch_prompt_notice(),
            None,
            "the person's submit clears it"
        );

        // Without the launch's report, the agent's first turn boundary
        // starts the hold.
        let mut host = TuiInjectionHost::default();
        host.enqueue_launch_prompt(TOKEN, TOKEN, "/review src/lib.rs".into())
            .expect("taken");
        let turn = handed_over + PROMPT_HOLD * 3;
        host.turn_started_at(turn);
        assert!(
            host.next_prompt_paste(turn + PROMPT_HOLD - Duration::from_secs(1), || FREE)
                .is_none()
        );
        assert!(acks(&mut host).is_empty());
        assert!(host.next_prompt_paste(turn + PROMPT_HOLD, || FREE).is_none());
        assert_eq!(acks(&mut host).len(), 1, "dropped at the end of the hold");

        // A typed launch prompt leaves no notice.
        let mut host = TuiInjectionHost::default();
        host.enqueue_launch_prompt(TOKEN, TOKEN, "/review src/lib.rs".into())
            .expect("taken");
        host.launch_prompt_agent_started(TOKEN, TOKEN, handed_over).expect("started");
        host.turn_started_at(handed_over);
        host.turn_ended(handed_over);
        assert!(type_next_prompt(&mut host, quiet(handed_over)).is_some());
        assert_eq!(
            acks(&mut host),
            vec![(
                LAUNCH_PROMPT_OPERATION_ID.to_string(),
                PromptOutcome::Delivered
            )]
        );
        assert_eq!(host.launch_prompt_notice(), None);
    }

    /// The notice of a dropped launch prompt quotes it on one line, cut to
    /// [`NOTICE_PROMPT_CHARS`] characters; any other outcome has none.
    #[test]
    fn a_dropped_launch_prompts_notice_quotes_it_on_one_line() {
        let dropped = PromptOutcome::NotDelivered("the recording ended".into());
        assert_eq!(
            launch_prompt_dropped_notice("/review  src/lib.rs\n", &dropped).as_deref(),
            Some(
                "launch prompt not typed (the recording ended); type it again: /review src/lib.rs"
            )
        );
        let long = "x".repeat(NOTICE_PROMPT_CHARS + 10);
        let notice = launch_prompt_dropped_notice(&long, &dropped).expect("notice");
        assert!(
            notice.ends_with(&format!("{}\u{2026}", "x".repeat(NOTICE_PROMPT_CHARS))),
            "{notice}"
        );
        for outcome in [
            PromptOutcome::Delivered,
            PromptOutcome::Processed,
            PromptOutcome::Unconfirmed,
            PromptOutcome::Ambiguous("pasted".into()),
        ] {
            assert_eq!(
                launch_prompt_dropped_notice("/review", &outcome),
                None,
                "{outcome:?}"
            );
        }
    }

    /// A prompt goes before a notice batch: no offer is made while one
    /// waits, a batch claimed meanwhile is given back, and a prompt that
    /// arrives while a notice's submit key is pending waits for it and for
    /// the next boundary rather than joining the notice.
    #[tokio::test]
    async fn a_prompt_goes_before_a_notice_and_never_into_its_pending_submit() {
        let scope = |session: &str| {
            Some(InjectionScope {
                session_id: session.to_string(),
                org_id: "org".to_string(),
                database: PathBuf::from("/nonexistent/daemon.sqlite"),
                endpoint: None,
            })
        };
        let mut host = TuiInjectionHost::default();
        host.accept(
            &decision("ses-1", Some(InjectionBoundary::NextTurn)),
            Some("ses-1"),
            scope,
        )
        .expect("armed");
        let start = Instant::now();
        host.turn_ended(start);
        // A notice is pasted; its submit key is pending.
        let (reply, typed) = oneshot::channel();
        let (_, pending) = host
            .handle_event(
                InjectorEvent::Deliver(Delivery {
                    injection_id: "ahevent_x".into(),
                    text: "notice".into(),
                    reply,
                }),
                quiet(start),
                || FREE,
            )
            .expect("paste the notice");
        host.paste_outcome(pending, true, tokio::time::Instant::now());
        host.enqueue_prompt("op-1".into(), "prompt".into(), quiet(start));
        assert!(
            host.next_prompt_paste(quiet(start), || FREE).is_none(),
            "never into the notice"
        );
        let mut written = Vec::new();
        host.submit(quiet(start), ConsentLook::CLEAR, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        assert_eq!(written, vec![b"\r".to_vec()], "the notice's submit alone");
        assert_eq!(typed.await, Ok(true));
        assert!(
            host.next_prompt_paste(quiet(quiet(start)), || FREE).is_none(),
            "the notice started a turn"
        );

        // At the next boundary a batch claimed meanwhile is given back.
        let boundary = quiet(quiet(start));
        host.turn_ended(boundary);
        let (reply, typed) = oneshot::channel();
        assert!(
            host.handle_event(
                InjectorEvent::Deliver(Delivery {
                    injection_id: "ahevent_y".into(),
                    text: "another notice".into(),
                    reply,
                }),
                quiet(boundary),
                || FREE,
            )
            .is_none(),
            "the waiting prompt goes first"
        );
        assert_eq!(typed.await, Ok(false), "the batch's claim is given back");
        let written = type_next_prompt(&mut host, quiet(boundary)).expect("the prompt");
        assert_eq!(written[0], b"\x1b[200~prompt\x1b[201~".to_vec());
    }

    /// The prompt is the operator's text: its line endings become line feeds
    /// and no control character survives to end the paste or submit early,
    /// while an `@path` keeps its meaning.
    #[test]
    fn a_prompt_is_pasted_paste_safe_and_not_inert() {
        assert_eq!(
            prompt_paste_text("look at @src/main.rs\r\nthen\rgo\x1b[201~\x03"),
            "look at @src/main.rs\nthen\ngo\u{fffd}[201~\u{fffd}"
        );
    }

    /// A recording that ends answers what it still holds: not delivered for
    /// a prompt never pasted, ambiguous for one whose submit key is pending.
    #[test]
    fn an_ending_recording_answers_every_prompt_it_holds() {
        let mut host = TuiInjectionHost::default();
        let start = Instant::now();
        host.turn_ended(start);
        host.enqueue_prompt("op-pasted".into(), "a".into(), start);
        host.enqueue_prompt("op-queued".into(), "b".into(), start);
        let (_, pending) = host.next_prompt_paste(quiet(start), || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        host.abandon_prompts();
        let answers = acks(&mut host);
        assert!(
            answers.iter().any(|(id, outcome)| id == "op-queued"
                && matches!(outcome, PromptOutcome::NotDelivered(_))),
            "{answers:?}"
        );
        assert!(
            answers
                .iter()
                .any(|(id, outcome)| id == "op-pasted"
                    && matches!(outcome, PromptOutcome::Ambiguous(_))),
            "{answers:?}"
        );
        assert_eq!(host.submit_due(), None);
    }

    #[test]
    fn the_composer_counts_what_the_operator_has_not_submitted() {
        let mut composer = ComposerModel::default();
        assert!(composer.is_empty());
        composer.observe(b"half-typ");
        assert!(!composer.is_empty());
        composer.observe(b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f");
        assert!(
            composer.is_empty(),
            "eight backspaces erase eight characters"
        );
        composer.observe("héllo".as_bytes());
        composer.observe(b"\x7f\x7f\x7f\x7f");
        assert!(!composer.is_empty(), "five characters, four erased");
        composer.observe(b"\x7f");
        assert!(
            composer.is_empty(),
            "a multi-byte character is one character"
        );
        composer.observe(b"abc\x1b[D\x1b[D");
        assert!(!composer.is_empty(), "cursor movement does not empty it");
        assert!(composer.observe(b"\r").submitted);
        assert!(composer.is_empty(), "a submit empties it");
        composer.observe(b"x\x17");
        assert!(
            !composer.is_empty(),
            "an edit it cannot follow keeps it non-empty"
        );
        composer.observe(b"\x1b[13u");
        assert!(composer.is_empty(), "the kitty protocol's Enter submits");
        composer.observe(b"x\x7f\x1b[I\x1b[O");
        assert!(composer.is_empty(), "focus reports are not keys");
        let observed = composer.observe(b"abc\n");
        assert!(
            observed.submitted,
            "a follower that submits with LF starts a turn"
        );
        assert!(
            !composer.is_empty(),
            "but LF is Ctrl+J in the agents' composers, so it is not trusted to have emptied it"
        );
    }

    /// Every input the model cannot follow, from an empty composer or after
    /// erasing what was typed, leaves the composer counted as possibly
    /// holding operator text until the next plain submit — each of them can
    /// put text into a real agent's composer (or leave it there) without a
    /// printable key the model counts.
    ///
    /// Fails if any of them is ignored, as cursor movement, history, Alt
    /// combinations, Ctrl+J, Ctrl+U and Ctrl+C were before: the injector would
    /// paste into a recalled prompt, a yanked word, a second line or a line
    /// the agent did not clear, and submit it with the notice.
    #[test]
    fn what_the_composer_model_cannot_follow_holds_until_a_submit() {
        let cases: &[(&str, &[u8])] = &[
            ("Up recalls the previous prompt", b"\x1b[A"),
            ("application-mode Up", b"\x1bOA"),
            ("Tab accepts a suggestion", b"\t"),
            ("Ctrl+Y yanks text back", b"\x19"),
            ("Alt+Y yanks too", b"\x1by"),
            ("a lone escape", b"\x1b\x1b"),
            ("a mouse click may move the cursor", b"\x1b[<0;10;5M"),
            ("Ctrl+J inserts a newline", b"abc\nd"),
            (
                "Ctrl+U clears only to the line start, or nothing",
                b"abc\x15",
            ),
            ("Ctrl+C clears nothing in a running turn", b"abc\x03"),
            (
                "Left then Ctrl+U leaves text after the cursor",
                b"abc\x1b[D\x7f\x7f\x7f",
            ),
            (
                "Home then backspace erases nothing",
                b"abc\x1b[H\x7f\x7f\x7f",
            ),
            ("\\ + Enter is a newline in Claude Code", b"line one\\\r"),
            ("Enter may select a file mention", b"look at @src/ma\r"),
            ("Enter may select a command", b"/comp\r"),
            ("kitty Shift+Enter", b"abc\x1b[13;2u\x7f\x7f\x7f"),
        ];
        for (what, input) in cases {
            let mut composer = ComposerModel::default();
            composer.observe(input);
            assert!(!composer.is_empty(), "{what}: counted as empty");
            composer.observe(b"\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f\x7f");
            assert!(
                !composer.is_empty(),
                "{what}: backspaces made it exact again"
            );
            assert!(composer.observe(b"x\r").submitted);
            assert!(composer.is_empty(), "{what}: a plain submit empties it");
        }

        // What stays exact: typing, pasting and erasing at the end of the
        // line, and a submit after a mention or a path followed by a space.
        let mut composer = ComposerModel::default();
        composer.observe(b"see @a.rs and src/b.rs ok\r");
        assert!(composer.is_empty(), "the mention was finished by a space");
        composer.observe(b"\x1b[200~two\nlines\x1b[201~");
        composer.observe(&[0x7f; 9]);
        assert!(composer.is_empty(), "a paste erased character by character");
        composer.observe(b"/");
        composer.observe(b"\x7f");
        composer.observe(b"no command\r");
        assert!(
            composer.is_empty(),
            "an erased / no longer starts a command"
        );
    }

    #[test]
    fn a_paste_is_composition_and_its_newlines_do_not_submit() {
        let mut composer = ComposerModel::default();
        let observed = composer.observe(b"\x1b[200~line one\rline two\n\x1b[201~");
        assert!(!observed.submitted, "a newline inside a paste is text");
        assert!(!composer.is_empty());
        composer.observe(b"\r");
        assert!(composer.is_empty());
        // A paste split across chunks, with an ESC inside it that does not end
        // it, is still one paste.
        composer.observe(b"\x1b[200~a\x1b");
        assert!(!composer.is_empty(), "an open paste is composition");
        composer.observe(b"[1mb\x1b[20");
        composer.observe(b"1~");
        assert!(!composer.is_empty());
        composer.observe(b"\r");
        assert!(composer.is_empty());
    }

    #[test]
    fn a_next_turn_gate_opens_only_at_a_quiet_boundary_with_an_empty_composer() {
        let start = Instant::now();
        let mut gate = PromptGate::new(InjectionBoundary::NextTurn);
        assert_eq!(gate.check(quiet(start), FREE), Err(Hold::NoBoundary));
        gate.observe_turn_ended(start);
        assert_eq!(gate.check(start, FREE), Err(Hold::Settling));
        assert_eq!(gate.check(quiet(start), FREE), Ok(()));

        // Mid-composition at the boundary: held until the operator submits.
        gate.observe_operator_input(b"half", start);
        assert_eq!(gate.check(quiet(start), FREE), Err(Hold::Composing));
        gate.observe_operator_input(b" done\r", start);
        assert_eq!(
            gate.check(quiet(start), FREE),
            Err(Hold::NoBoundary),
            "the operator's submit started a turn"
        );
        let later = quiet(start);
        gate.observe_turn_ended(later);
        assert_eq!(gate.check(quiet(later), FREE), Ok(()));
        assert_eq!(
            gate.check(
                quiet(later),
                ScreenFacts {
                    bracketed_paste: false,
                    ..FREE
                }
            ),
            Err(Hold::NoBracketedPaste)
        );
        assert_eq!(
            gate.check(
                quiet(later),
                ScreenFacts {
                    question_on_screen: true,
                    ..FREE
                }
            ),
            Err(Hold::QuestionShown)
        );
        gate.paste_written();
        assert_eq!(gate.check(quiet(later), FREE), Err(Hold::InFlight));
        gate.injected(quiet(later));
        assert_eq!(
            gate.check(quiet(quiet(later)), FREE),
            Err(Hold::NoBoundary),
            "the injected notice starts a turn of its own"
        );
    }

    #[test]
    fn a_steering_gate_opens_mid_turn_but_never_mid_composition() {
        let start = Instant::now();
        let mut gate = PromptGate::new(InjectionBoundary::MidTurnSteer);
        assert_eq!(gate.check(start, FREE), Ok(()), "no turn end needed");
        gate.observe_operator_input(b"x", start);
        assert_eq!(gate.check(quiet(start), FREE), Err(Hold::Composing));
        gate.observe_operator_input(b"\x7f", start);
        assert_eq!(gate.check(start, FREE), Err(Hold::OperatorTyping));
        assert_eq!(gate.check(quiet(start), FREE), Ok(()));
        gate.injected(quiet(start));
        assert_eq!(gate.check(quiet(start), FREE), Err(Hold::TooSoon));
        assert_eq!(gate.check(quiet(start) + MIN_STEER_INTERVAL, FREE), Ok(()));
    }

    #[test]
    fn the_scope_comes_from_the_recorders_environment_and_its_own_session() {
        let variables = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| (*value).to_string())
            }
        };
        let scope = InjectionScope::resolve(
            "ses-1",
            Path::new("/var/lib/ah/daemon.sqlite"),
            variables(&[("AH_TENANT_ID", "org-a")]),
        )
        .expect("scope");
        assert_eq!(scope.org_id, "org-a");
        assert_eq!(scope.endpoint, None);
        let scope = InjectionScope::resolve(
            "ses-1",
            Path::new("/var/lib/ah/daemon.sqlite"),
            variables(&[
                ("AH_NOTIFICATION_TUI_DRAIN_SOCKET", "/run/x/tui.sock"),
                ("AH_NOTIFICATION_DRAIN_SESSION_ID", "ses-1"),
            ]),
        )
        .expect("scope");
        assert_eq!(scope.org_id, ah_local_db::DEFAULT_TENANT_ID);
        assert_eq!(scope.endpoint, Some(PathBuf::from("/run/x/tui.sock")));
        let other = InjectionScope::resolve(
            "ses-2",
            Path::new("/var/lib/ah/daemon.sqlite"),
            variables(&[
                ("AH_NOTIFICATION_TUI_DRAIN_SOCKET", "/run/x/tui.sock"),
                ("AH_NOTIFICATION_DRAIN_SESSION_ID", "ses-1"),
            ]),
        )
        .expect("scope");
        assert_eq!(
            other.endpoint, None,
            "an endpoint for another session is never used"
        );
    }

    fn decision(session: &str, boundary: Option<InjectionBoundary>) -> Vec<u8> {
        TuiInjectDecision {
            protocol: ah_domain_types::tui_inject::DECISION_PROTOCOL,
            session_id: session.to_string(),
            agent: "claude_code".to_string(),
            agent_version: Some("2.1.272".to_string()),
            boundary,
            reason: None,
            idle_backstop: None,
        }
        .to_bytes()
    }

    #[tokio::test]
    async fn a_recording_takes_one_decision_for_its_own_session() {
        let scope = |session: &str| {
            Some(InjectionScope {
                session_id: session.to_string(),
                org_id: "org".to_string(),
                database: PathBuf::from("/nonexistent/daemon.sqlite"),
                endpoint: None,
            })
        };
        let mut host = TuiInjectionHost::default();
        assert!(
            host.accept(b"not json", Some("ses-1"), scope).is_err(),
            "garbage is refused"
        );
        assert!(
            host.accept(
                &decision("ses-other", Some(InjectionBoundary::NextTurn)),
                Some("ses-1"),
                scope
            )
            .is_err(),
            "another session's decision is refused"
        );
        assert!(!host.is_armed());
        assert_eq!(
            host.accept(&decision("ses-1", None), Some("ses-1"), scope),
            Ok(false),
            "a decline is a decision"
        );
        assert!(
            host.accept(
                &decision("ses-1", Some(InjectionBoundary::NextTurn)),
                Some("ses-1"),
                scope
            )
            .is_err(),
            "a later decision — the agent's, say — is refused"
        );
        assert!(!host.is_armed());

        let mut armed = TuiInjectionHost::default();
        assert_eq!(
            armed.accept(
                &decision("ses-1", Some(InjectionBoundary::NextTurn)),
                Some("ses-1"),
                scope
            ),
            Ok(true)
        );
        assert!(armed.is_armed());
    }

    /// RA-M4: the offer timer runs while the daemon holds no wait (the
    /// fallback) or the queue may hold something unoffered, and is idle
    /// otherwise; the daemon's change brings the next look.
    #[tokio::test]
    async fn the_offer_timer_runs_only_while_something_may_be_waiting() {
        use ah_notification_routing::drain_endpoint::DrainResponse;
        let scope = |session: &str| {
            Some(InjectionScope {
                session_id: session.to_string(),
                org_id: "org".to_string(),
                database: PathBuf::from("/nonexistent/daemon.sqlite"),
                endpoint: None,
            })
        };
        let mut host = TuiInjectionHost::default();
        assert!(!host.needs_offer_ticks(), "not armed: nothing to offer");
        host.accept(
            &decision("ses-1", Some(InjectionBoundary::NextTurn)),
            Some("ses-1"),
            scope,
        )
        .expect("armed");
        assert!(host.needs_offer_ticks(), "armed, nothing known yet: look");

        // The daemon holds a wait: first it times out, then the queue changes.
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counted = std::sync::Arc::clone(&calls);
        let waiter = crate::injection_wake::WakeWaiter::spawn_with(move |_| {
            let call = counted.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                match call {
                    0 => Ok(DrainResponse::Waited {
                        changed: false,
                        version: 1,
                    }),
                    1 => {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        Ok(DrainResponse::Waited {
                            changed: true,
                            version: 2,
                        })
                    }
                    _ => std::future::pending().await,
                }
            }
        });
        let HostState::Armed(armed) = &mut host.state else {
            panic!("armed")
        };
        armed.wake = Some(waiter);
        armed.pending = false;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            !host.needs_offer_ticks(),
            "the daemon holds a wait and nothing is pending"
        );

        let event = tokio::time::timeout(Duration::from_secs(2), host.next_event())
            .await
            .expect("the change is reported");
        assert!(matches!(event, Some(InjectorEvent::QueueMayHaveChanged)));
        host.handle_event(InjectorEvent::QueueMayHaveChanged, Instant::now(), || FREE);
        assert!(
            host.needs_offer_ticks(),
            "a change makes the next tick look"
        );

        // An offer that found the queue empty settles; one that did not keeps
        // looking.
        let HostState::Armed(armed) = &mut host.state else {
            panic!("armed")
        };
        armed.pending = false;
        armed.idle.store(true, std::sync::atomic::Ordering::Release);
        host.handle_event(InjectorEvent::Finished, Instant::now(), || FREE);
        assert!(!host.needs_offer_ticks());
        let HostState::Armed(armed) = &mut host.state else {
            panic!("armed")
        };
        armed.idle.store(false, std::sync::atomic::Ordering::Release);
        host.handle_event(InjectorEvent::Finished, Instant::now(), || FREE);
        assert!(host.needs_offer_ticks(), "events may remain");
    }

    #[tokio::test]
    async fn operator_input_during_a_pending_submit_is_held_until_after_it() {
        let scope = |session: &str| {
            Some(InjectionScope {
                session_id: session.to_string(),
                org_id: "org".to_string(),
                database: PathBuf::from("/nonexistent/daemon.sqlite"),
                endpoint: None,
            })
        };
        let mut host = TuiInjectionHost::default();
        host.accept(
            &decision("ses-1", Some(InjectionBoundary::NextTurn)),
            Some("ses-1"),
            scope,
        )
        .expect("armed");
        let start = Instant::now();
        host.turn_ended(start);
        let (reply, typed) = oneshot::channel();
        let event = InjectorEvent::Deliver(Delivery {
            injection_id: "ahevent_x".into(),
            text: "notice".into(),
            reply,
        });
        let (paste, pending) = host.handle_event(event, quiet(start), || FREE).expect("paste");
        assert_eq!(paste, b"\x1b[200~notice\x1b[201~");
        host.paste_outcome(pending, true, tokio::time::Instant::now());
        assert!(host.submit_due().is_some());
        assert_eq!(host.operator_input(b"typed", quiet(start)), None, "held");
        let mut written = Vec::new();
        host.submit(quiet(start), ConsentLook::CLEAR, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        assert_eq!(written, vec![b"\r".to_vec(), b"typed".to_vec()]);
        assert_eq!(typed.await, Ok(true));
        assert_eq!(
            host.operator_input(b"more", quiet(start)),
            Some(&b"more"[..])
        );

        // A delivery that finds the composer taken is refused and answered.
        let (reply, typed) = oneshot::channel();
        let later = quiet(quiet(start));
        host.turn_ended(later);
        let event = InjectorEvent::Deliver(Delivery {
            injection_id: "ahevent_y".into(),
            text: "notice".into(),
            reply,
        });
        assert!(host.handle_event(event, quiet(later), || FREE).is_none());
        assert_eq!(typed.await, Ok(false), "the composer held operator text");
    }

    /// A notice whose submit key was withheld from a data-consent dialog is
    /// given back and not pasted a second time while the first may still be in
    /// the composer: a screen that cannot say holds it, until the composer reads
    /// empty or the agent starts a turn. The operator's Enter, held since before
    /// the dialog, is not written into it.
    #[tokio::test]
    async fn a_withheld_notice_is_not_pasted_twice() {
        let mut host = TuiInjectionHost::default();
        host.accept(
            &decision("ses-1", Some(InjectionBoundary::NextTurn)),
            Some("ses-1"),
            |session| {
                Some(InjectionScope {
                    session_id: session.to_string(),
                    org_id: "org".to_string(),
                    database: PathBuf::from("/nonexistent/daemon.sqlite"),
                    endpoint: None,
                })
            },
        )
        .expect("armed");
        let deliver = |host: &mut TuiInjectionHost, now: Instant, composer: ComposerOnScreen| {
            let (reply, typed) = oneshot::channel();
            let event = InjectorEvent::Deliver(Delivery {
                injection_id: "ahevent_x".into(),
                text: "notice".into(),
                reply,
            });
            let screen = ScreenFacts { composer, ..FREE };
            (host.handle_event(event, now, || screen), typed)
        };
        let start = Instant::now();
        host.turn_ended(start);
        let now = quiet(start);
        let (paste, typed) = deliver(&mut host, now, ComposerOnScreen::Unknown);
        let (_, pending) = paste.expect("the gate is open");
        host.paste_outcome(pending, true, tokio::time::Instant::now());
        assert_eq!(host.operator_input(b"y\r", now), None, "held");
        let mut written = Vec::new();
        host.submit(now, ConsentLook::DIALOG, |bytes| {
            written.push(bytes.to_vec());
            true
        });
        assert!(written.is_empty(), "nothing into the dialog: {written:?}");
        assert_eq!(typed.await, Ok(false), "the claim is given back");
        let said = host.status_notice().expect("the operator is told");
        assert!(said.contains(KEYS_NOT_SENT_NOTICE), "{said}");
        assert!(said.contains(PASTE_LEFT_NOTICE), "{said}");
        assert_eq!(
            host.operator_input(b"\r", now),
            Some(&b"\r"[..]),
            "the operator answers the dialog"
        );
        assert_eq!(
            host.status_notice(),
            Some(said),
            "the answer to the dialog clears nothing"
        );

        // The dialog is answered and the agent is at its prompt again.
        host.turn_ended(now);
        let later = quiet(now);
        let (again, _) = deliver(&mut host, later, ComposerOnScreen::Unknown);
        assert!(again.is_none(), "the first paste may still be there");
        let (again, _) = deliver(&mut host, later, ComposerOnScreen::Empty);
        assert!(again.is_some(), "the composer reads empty");
        // A turn that started took what was in the composer.
        host.turn_started_at(later);
        assert_eq!(host.status_notice(), None, "said until a turn starts");
        host.turn_ended(later);
        let (again, _) = deliver(&mut host, quiet(later), ComposerOnScreen::Unknown);
        assert!(again.is_some(), "after a turn start");
    }

    /// A launch prompt whose submit key was withheld says so on the status row:
    /// the dialog covers the composer it was pasted into.
    #[test]
    fn a_withheld_launch_prompt_leaves_a_notice() {
        const TOKEN: &str = "token-1";
        let start = Instant::now();
        let mut host = TuiInjectionHost::default();
        host.enqueue_launch_prompt(TOKEN, TOKEN, "/review src/lib.rs".into())
            .expect("taken");
        host.launch_prompt_agent_started(TOKEN, TOKEN, start).expect("started");
        host.turn_started_at(start);
        host.turn_ended(start);
        let now = quiet(start);
        let (_, pending) = host.next_prompt_paste(now, || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        host.submit(now, ConsentLook::DIALOG, |_| panic!("nothing is written"));
        assert!(matches!(
            acks(&mut host).as_slice(),
            [(_, PromptOutcome::Ambiguous(_))]
        ));
        let notice = host.launch_prompt_notice().expect("a notice");
        assert!(
            notice.starts_with("launch prompt not submitted")
                && notice.ends_with("/review src/lib.rs"),
            "{notice}"
        );
        host.operator_input(b"\r", now);
        assert!(
            host.launch_prompt_notice().is_some(),
            "the answer to the dialog keeps it"
        );
        host.operator_input(b"/review src/lib.rs\r", now);
        assert_eq!(host.launch_prompt_notice(), None, "typed again");
    }

    /// A Ctrl+C held with other keys goes through, in each encoding a terminal
    /// sends, and the rest is named on the status row; one in a paste is text.
    /// Text the operator then submits clears the notice.
    #[test]
    fn a_held_interrupt_is_sent_and_the_other_keys_are_named() {
        for (held, sent, told) in [
            (&b"\x03"[..], &b"\x03"[..], false),
            (b"\x1b[99;5u", b"\x1b[99;5u", false),
            (b"\x1b[27;5;99~", b"\x1b[27;5;99~", false),
            (b"no\r\x03\x03\r", b"\x03\x03", true),
            (b"\x1b[200~a\x03b\x1b[201~", b"", true),
            (b"\x1b[I", b"", false),
            (b"y\r", b"", true),
        ] {
            let start = Instant::now();
            let mut host = TuiInjectionHost::default();
            host.turn_ended(start);
            host.enqueue_prompt("op-1".into(), "hello".into(), start);
            let now = quiet(start);
            let (_, pending) = host.next_prompt_paste(now, || FREE).expect("paste");
            host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
            assert_eq!(host.operator_input(held, now), None, "held");
            let mut written = Vec::new();
            host.submit(now, ConsentLook::DIALOG, |bytes| {
                written.extend_from_slice(bytes);
                true
            });
            assert_eq!(written, sent, "{held:?}");
            let names_keys = |host: &TuiInjectionHost| {
                host.status_notice().is_some_and(|said| said.contains(KEYS_NOT_SENT_NOTICE))
            };
            assert_eq!(names_keys(&host), told, "{held:?}");
            host.operator_input(b"typed again\r", now);
            assert!(!names_keys(&host), "{held:?}: typed again");
        }
    }

    /// An unsure look puts the submit key and its confirmation off, and a clear
    /// one lets them through; looks that stay unsure withhold the key.
    #[test]
    fn an_unsure_look_puts_the_submit_key_off() {
        for step in ["submit", "confirm"] {
            for clears in [true, false] {
                let start = Instant::now();
                let mut host = TuiInjectionHost::default();
                host.turn_ended(start);
                host.enqueue_prompt("op-1".into(), "hello".into(), start);
                let now = quiet(start);
                let (_, pending) = host.next_prompt_paste(now, || FREE).expect("paste");
                host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
                let written = std::cell::RefCell::new(Vec::new());
                let write = |bytes: &[u8]| {
                    written.borrow_mut().extend_from_slice(bytes);
                    true
                };
                if step == "confirm" {
                    host.submit(now, ConsentLook::CLEAR, write);
                    written.borrow_mut().clear();
                }
                let press = |host: &mut TuiInjectionHost, at: Instant, look: ConsentLook| {
                    if step == "confirm" {
                        host.verify(at, look, ComposerOnScreen::Text, write);
                    } else {
                        host.submit(at, look, write);
                    }
                };
                press(&mut host, now, ConsentLook::UNSURE);
                press(
                    &mut host,
                    now + UNSURE_LIMIT - Duration::from_millis(1),
                    ConsentLook::UNSURE,
                );
                assert!(written.borrow().is_empty(), "{step}: put off");
                assert!(acks(&mut host).is_empty(), "{step}: not given up");
                let look = if clears {
                    ConsentLook::CLEAR
                } else {
                    ConsentLook::UNSURE
                };
                press(&mut host, now + UNSURE_LIMIT, look);
                let expected: &[u8] = if clears { b"\r" } else { b"" };
                assert_eq!(written.borrow().as_slice(), expected, "{step}, {clears}");
                assert_eq!(
                    acks(&mut host).len(),
                    usize::from(!clears),
                    "{step}, {clears}"
                );
            }
        }
    }

    /// A delivered prompt whose confirmation finds a data-consent dialog is
    /// answered unconfirmed; no submit key is pressed again and the operator's
    /// held keys are not written.
    #[test]
    fn a_confirmation_that_finds_a_consent_dialog_writes_nothing() {
        let start = Instant::now();
        let mut host = TuiInjectionHost::default();
        host.turn_ended(start);
        host.enqueue_prompt("op-1".into(), "hello".into(), start);
        let now = quiet(start);
        let (_, pending) = host.next_prompt_paste(now, || FREE).expect("paste");
        host.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        host.submit(now, ConsentLook::CLEAR, |_| true);
        assert_eq!(host.operator_input(b"y\r", now), None, "held");
        host.verify(now, ConsentLook::DIALOG, ComposerOnScreen::Text, |bytes| {
            panic!("written into the dialog: {bytes:?}")
        });
        assert_eq!(
            acks(&mut host),
            vec![("op-1".to_string(), PromptOutcome::Unconfirmed)]
        );
        assert!(host.verify_due().is_none(), "settled");
        let said = host.status_notice().expect("the operator is told");
        assert!(said.contains(KEYS_NOT_SENT_NOTICE), "{said}");
    }

    /// A queue in a real, migrated daemon database, for the injector.
    struct Ledger {
        _directory: tempfile::TempDir,
        database: PathBuf,
        queue: ah_notification_routing::AgentEventQueue,
    }

    const ORG: &str = "org-m6";
    const SESSION: &str = "ses-m6-injector";

    impl Ledger {
        async fn new() -> Self {
            use ah_notification_routing::{
                AdmissionAllowlist, AdmissionClass, AgentEventQueue, EventKind, NotificationStore,
            };
            let directory = tempfile::tempdir().expect("tempdir");
            let database = directory.path().join("daemon.sqlite");
            let url = format!("sqlite:{}", database.display());
            drop(
                ah_local_db::Database::open(&url, &Default::default())
                    .await
                    .expect("migrate the local database"),
            );
            let store = NotificationStore::open_at_url(&url).await.expect("migrate notifications");
            sqlx::query(
                "INSERT INTO sessions (id, status, started_at, org_id) VALUES (?, ?, ?, ?)",
            )
            .bind(SESSION)
            .bind("running")
            .bind("2026-10-17T00:00:00Z")
            .bind(ORG)
            .execute(store.pool())
            .await
            .expect("record the session");
            let mut allowlist = AdmissionAllowlist::new();
            allowlist.register(
                EventKind::new("session.finished").expect("kind"),
                AdmissionClass::SpawnedSessionProgress,
            );
            Self {
                _directory: directory,
                database,
                queue: AgentEventQueue::new(store.pool().clone(), allowlist),
            }
        }

        async fn append(&self, summary: &str) -> u64 {
            use ah_notification_routing::{EventKind, EventSeverity, NewEvent};
            self.queue
                .append(
                    ORG,
                    SESSION,
                    NewEvent::substrate(
                        EventKind::new("session.finished").expect("kind"),
                        EventSeverity::Info,
                        "executor:a",
                        summary,
                    ),
                )
                .await
                .expect("append")
                .id
        }

        async fn position(&self) -> u64 {
            self.queue
                .reader_position(ORG, SESSION, TUI_INJECT_READER)
                .await
                .expect("position")
        }

        fn scope(&self, endpoint: Option<PathBuf>) -> InjectionScope {
            InjectionScope {
                session_id: SESSION.to_string(),
                org_id: ORG.to_string(),
                database: self.database.clone(),
                endpoint,
            }
        }
    }

    /// One offer, answered by `typed`: the notice it asked to type, if any.
    async fn offer(injector: &Injector, typed: bool) -> Option<String> {
        let (events, mut received) = mpsc::unbounded_channel();
        let offering = injector.offer(&events);
        let answering = async {
            let mut text = None;
            while let Some(event) = received.recv().await {
                match event {
                    InjectorEvent::Deliver(delivery) => {
                        text = Some(delivery.text.clone());
                        let _ = delivery.reply.send(typed);
                    }
                    InjectorEvent::Finished => break,
                    InjectorEvent::QueueMayHaveChanged => {}
                }
            }
            text
        };
        let ((), text) = tokio::join!(offering, answering);
        text
    }

    /// The injector's database route claims through the daemon, not by writing
    /// the file itself.
    ///
    /// Fails if `Injector::new` stops handing the claimer the daemon forwarder.
    #[tokio::test]
    async fn the_injectors_database_route_claims_through_the_daemon() {
        let ledger = Ledger::new().await;
        let injector = Injector::new(ledger.scope(None), InjectionBoundary::NextTurn);
        assert!(
            injector.database.has_forwarder(),
            "a recorder that claims on the database itself would hold the write lock the \
             daemon is meant to be the only holder of"
        );
    }

    /// The injector claims a batch, asks for it to be typed and keeps the
    /// claim only when it was: a notice the loop did not type is released and
    /// stays queued, a typed one is not offered again. A handed-down endpoint
    /// that is unreachable sends it to the database (a recorder in a sandbox
    /// whose endpoint is gone), as the hook and the note fall back.
    ///
    /// Fails if a claim the loop refused is not given back ("the event stays
    /// queued"), or if an unreachable endpoint ends the offer ("the database
    /// route delivers").
    #[tokio::test]
    async fn the_injector_keeps_only_what_was_typed_and_falls_back_to_the_database() {
        let ledger = Ledger::new().await;
        let event = ledger.append("builder-02 finished").await;
        let injector = Injector::new(
            ledger.scope(Some(PathBuf::from("/nonexistent/ah-tui-inject/drain.sock"))),
            InjectionBoundary::NextTurn,
        );

        let refused = offer(&injector, false).await.expect("the database route delivers");
        assert!(refused.contains("builder-02 finished"), "{refused}");
        assert_eq!(ledger.position().await, 0, "the event stays queued");

        let typed = offer(&injector, true).await.expect("offered again");
        assert_eq!(
            typed, "<harness-info>session.finished: builder-02 finished</harness-info>",
            "one harness element per event (ANC-AREQ5)"
        );
        assert_eq!(ledger.position().await, event);
        assert_eq!(
            offer(&injector, true).await,
            None,
            "a typed event is not offered again"
        );
    }
}
