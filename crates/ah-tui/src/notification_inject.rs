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
//!   cannot follow keeps the composer counted as non-empty);
//! - the operator has not typed for [`QUIET_AFTER_OPERATOR_INPUT`], and the
//!   boundary is [`SETTLE_AFTER_BOUNDARY`] old;
//! - the agent has bracketed-paste mode on, and no question or approval is on
//!   its screen (keystrokes would answer it).
//!
//! ## How it types
//!
//! As one bracketed paste of the framed text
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
//! compare-and-set (refused while the session's own `ah agent monitor` is
//! attached, and once it, the Active Proxy note or the hook has delivered past
//! the batch's start), and typed only if the gate is still open at that
//! instant; otherwise the claim is released and the batch stays queued
//! (`ah_notification_routing::agent_injection`).

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use ah_domain_types::notification_readers::TUI_INJECT_FLOORS;
use ah_domain_types::tui_inject::{
    INJECTION_ID_PREFIX, InjectionBoundary, MAX_EVENTS_PER_INJECTION, TUI_INJECT_READER,
    TuiInjectDecision, render_injection,
};
use ah_notification_routing::drain_endpoint::{
    ENV_NOTIFICATION_DRAIN_SESSION_ID, ENV_NOTIFICATION_TUI_DRAIN_SOCKET,
};
use ah_notification_routing::{
    InjectionClaim, InjectionClaimer, InjectionReader, InjectionRoute, PeekFailure, PeekedBatch,
};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, info, warn};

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

/// What the recorder reads off the agent's terminal for the gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScreenFacts {
    /// The agent enabled bracketed-paste mode (`ESC [ ? 2004 h`).
    pub bracketed_paste: bool,
    /// A question or approval the recognizer knows is on screen.
    pub question_on_screen: bool,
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
        }
    }

    /// The boundary this gate opens at.
    pub fn boundary(&self) -> InjectionBoundary {
        self.boundary
    }

    /// Input written to the agent by anyone but the injector.
    pub fn observe_operator_input(&mut self, bytes: &[u8], now: Instant) {
        if bytes.is_empty() {
            return;
        }
        self.last_operator_input = Some(now);
        if self.composer.observe(bytes).submitted {
            // A submit starts a turn; the next boundary is that turn's end.
            self.at_prompt_since = None;
        }
    }

    /// The agent reported its turn end: it is at its prompt.
    pub fn observe_turn_ended(&mut self, now: Instant) {
        self.at_prompt_since = Some(now);
    }

    /// The agent reported a turn start.
    pub fn observe_turn_started(&mut self) {
        self.at_prompt_since = None;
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
        Ok(())
    }

    /// The part of [`Self::check`] that needs nothing from the screen, so a
    /// caller can skip reading the screen while it already fails.
    pub fn check_input(&self, now: Instant) -> Result<(), Hold> {
        if self.in_flight {
            return Err(Hold::InFlight);
        }
        if !self.composer.is_empty() {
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
    }

    /// The pasted notice could not be submitted.
    pub fn injection_abandoned(&mut self) {
        self.in_flight = false;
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

/// The injector's side of one session: its claimers and how notices are
/// worded.
#[derive(Debug)]
pub struct Injector {
    scope: InjectionScope,
    boundary: InjectionBoundary,
    /// Wrap external content in Codex's `<external_…>` shape.
    codex_external_tag: bool,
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
}

impl Injector {
    /// An injector for `scope` whose notices land at `boundary`, for the agent
    /// whose capability-record key is `agent`.
    pub fn new(scope: InjectionScope, boundary: InjectionBoundary, agent: &str) -> Self {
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
            codex_external_tag: agent == "codex",
            database,
            endpoint,
            warned: std::sync::atomic::AtomicBool::new(false),
            idle: std::sync::Arc::default(),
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
        let Some(batch) = peeked else {
            self.idle.store(true, std::sync::atomic::Ordering::Release);
            return;
        };
        let injection_id = format!("{INJECTION_ID_PREFIX}{}", uuid::Uuid::new_v4().simple());
        let Some(text) = render_injection(
            &injection_id,
            &batch.notices,
            batch.remaining,
            self.boundary,
            self.codex_external_tag,
        ) else {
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
                    "the session's own ah agent monitor is attached and delivers its events; \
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

/// A notice pasted into the agent whose submit key is pending.
#[derive(Debug)]
pub struct InFlight {
    /// When to send the submit key.
    pub submit_at: tokio::time::Instant,
    /// Operator input that arrived meanwhile, written after the submit key.
    pub held_operator_input: Vec<u8>,
    reply: oneshot::Sender<bool>,
    injection_id: String,
}

/// The recorder loop's TUI-injection state: the one decision it accepts, and
/// once armed, the gate, the injector's channels and the notice in flight.
#[derive(Debug, Default)]
pub struct TuiInjectionHost {
    state: HostState,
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
    gate: PromptGate,
    offers: mpsc::Sender<()>,
    events: mpsc::UnboundedReceiver<InjectorEvent>,
    offer_outstanding: bool,
    in_flight: Option<InFlight>,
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
        let Some(boundary) = decision.boundary else {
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
            "TUI injection armed: queued events are typed into the agent at its boundary"
        );
        let injector = Injector::new(scope, boundary, &decision.agent);
        let idle = injector.idle_flag();
        let (offers, events) = spawn_injector(injector);
        self.state = HostState::Armed(Box::new(Armed {
            gate: PromptGate::new(boundary),
            offers,
            events,
            offer_outstanding: false,
            in_flight: None,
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
        if let HostState::Armed(armed) = &mut self.state {
            armed.gate.observe_turn_ended(now);
        }
    }

    /// The agent reported a turn start.
    pub fn turn_started(&mut self) {
        if let HostState::Armed(armed) = &mut self.state {
            armed.gate.observe_turn_started();
        }
    }

    /// Route operator input: `Some(bytes)` to write to the PTY now, or `None`
    /// when a notice's submit key is pending and the input is held until
    /// after it. Every byte written is fed to the composer model.
    pub fn operator_input<'a>(&mut self, bytes: &'a [u8], now: Instant) -> Option<&'a [u8]> {
        let HostState::Armed(armed) = &mut self.state else {
            return Some(bytes);
        };
        if let Some(in_flight) = armed.in_flight.as_mut() {
            in_flight.held_operator_input.extend_from_slice(bytes);
            return None;
        }
        armed.gate.observe_operator_input(bytes, now);
        Some(bytes)
    }

    /// Offer the injector a chance to deliver when the gate is open and no
    /// offer is outstanding.
    pub fn maybe_offer(&mut self, now: Instant, screen: impl FnOnce() -> ScreenFacts) {
        let HostState::Armed(armed) = &mut self.state else {
            return;
        };
        if armed.offer_outstanding {
            return;
        }
        let verdict = armed.gate.check_input(now).and_then(|()| armed.gate.check(now, screen()));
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
    /// that would say when it changes (the fallback poll).
    pub fn needs_offer_ticks(&self) -> bool {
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
            InjectorEvent::Deliver(delivery) => match armed.gate.check(now, screen()) {
                Ok(()) => {
                    let mut paste = Vec::with_capacity(
                        delivery.text.len() + PASTE_START.len() + PASTE_END.len(),
                    );
                    paste.extend_from_slice(PASTE_START);
                    paste.extend_from_slice(delivery.text.as_bytes());
                    paste.extend_from_slice(PASTE_END);
                    Some((paste, PendingPaste(delivery)))
                }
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
            },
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
        let HostState::Armed(armed) = &mut self.state else {
            let _ = delivery.reply.send(false);
            return;
        };
        if !written {
            let _ = delivery.reply.send(false);
            return;
        }
        armed.gate.paste_written();
        armed.in_flight = Some(InFlight {
            submit_at: now + SUBMIT_DELAY,
            held_operator_input: Vec::new(),
            reply: delivery.reply,
            injection_id: delivery.injection_id,
        });
    }

    /// When the pending submit key is due; `None` when nothing is in flight.
    pub fn submit_due(&self) -> Option<tokio::time::Instant> {
        match &self.state {
            HostState::Armed(armed) => {
                armed.in_flight.as_ref().map(|in_flight| in_flight.submit_at)
            }
            _ => None,
        }
    }

    /// Send the pending submit key through `write`, then the operator input
    /// held meanwhile, and answer the injector.
    pub fn submit(&mut self, now: Instant, mut write: impl FnMut(&[u8]) -> bool) {
        let HostState::Armed(armed) = &mut self.state else {
            return;
        };
        let Some(in_flight) = armed.in_flight.take() else {
            return;
        };
        let submitted = write(SUBMIT);
        if submitted {
            armed.gate.injected(now);
        } else {
            armed.gate.injection_abandoned();
            warn!(
                component = COMPONENT,
                operation = OPERATION,
                injection_id = %in_flight.injection_id,
                "could not send the submit key after the pasted notice"
            );
        }
        let _ = in_flight.reply.send(submitted);
        if !in_flight.held_operator_input.is_empty() {
            armed.gate.observe_operator_input(&in_flight.held_operator_input, now);
            let _ = write(&in_flight.held_operator_input);
        }
    }
}

/// A paste [`TuiInjectionHost::handle_event`] asked the caller to write.
#[derive(Debug)]
pub struct PendingPaste(Delivery);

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
    };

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
                    question_on_screen: false
                }
            ),
            Err(Hold::NoBracketedPaste)
        );
        assert_eq!(
            gate.check(
                quiet(later),
                ScreenFacts {
                    bracketed_paste: true,
                    question_on_screen: true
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
        host.submit(quiet(start), |bytes| {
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
        let injector = Injector::new(
            ledger.scope(None),
            InjectionBoundary::NextTurn,
            "claude_code",
        );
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
            "claude_code",
        );

        let refused = offer(&injector, false).await.expect("the database route delivers");
        assert!(refused.contains("builder-02 finished"), "{refused}");
        assert_eq!(ledger.position().await, 0, "the event stays queued");

        let typed = offer(&injector, true).await.expect("offered again");
        assert!(typed.starts_with(ah_domain_types::tui_inject::INJECTION_BEGIN_MARKER));
        assert_eq!(ledger.position().await, event);
        assert_eq!(
            offer(&injector, true).await,
            None,
            "a typed event is not offered again"
        );
    }
}
