// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The on-device confirm surface of the always-on listener, in front of the
//! ambient commit gate of [`ah_voice::ambient_commit`].
//!
//! Always-on input is ambient (specs/Voice-Apps.md § "Ambient and explicit
//! input"): anyone in the room, a recording or a television can say the
//! leader phrase. The gate (`AmbientCommitGate`) turns a command into the
//! only value a task may be created from, `ConfirmedAmbientCommit`, and only
//! on a person's input on this device's confirm surface: an
//! `OnDeviceConfirmControl::user_confirmed` with a `ConfirmInputProof` that
//! the gate's own `OnDeviceConfirmSurface` minted for an input whose origin
//! the platform reports as a person's (`InputOrigin::Person`).
//!
//! # Threat model
//!
//! This is the gate's threat model (`ah_voice::ambient_commit`, "Threat
//! model"), applied to the desktop:
//!
//! - **Untrusted:** every audio source; sandboxed processes, among them the
//!   agents this listener starts; remote input; and **Agent Harbor's own
//!   desktop automation** (`ah desktop` in `current_user` mode), which acts
//!   for a sandboxed agent on this very desktop. An agent on the same desktop
//!   is an adversary: its click on "Run task" must never count as the
//!   person's.
//! - **Trusted:** unsandboxed processes of the user that act for the user.
//!   They can already run `ah task create` themselves.
//!
//! # How the module keeps to it
//!
//! - **One module reaches the gate.** [`AmbientRequests`] owns the gate and
//!   its confirm surface; the listener holds an `AmbientRequests` and never
//!   names the gate, its control, its surface or its proofs. The only calls
//!   of `propose`, `take_confirm_surface`, `user_confirmed`,
//!   `attest_confirm_view_input` and `attest_peer_activation` in the crate are
//!   here, pinned by `the_gate_is_reached_only_through_this_module`.
//! - **Input handlers attest, honestly.** The confirm surface is held by
//!   [`ConfirmInputs`], which the presenters reach only through an
//!   [`AnswerRoute`]: the launcher's confirm view calls
//!   [`AnswerRoute::run_from_view`] in the handler of a click on its "Run
//!   task" button, and the notification read-back calls
//!   [`AnswerRoute::run_from_relay`] in the handler of the notification
//!   server's `ActionInvoked`, with the sender `PeerProcess::inspect` found.
//!   What each reports is fixed here, never chosen by a presenter:
//!   - the confirm view as a native Wayland client:
//!     `PlatformInputReport::WaylandUnreported` (a person's, per the gate);
//!   - the confirm view under X11 (Xwayland included), macOS and Windows:
//!     `PlatformInputReport::Unreported`. Slint reports no event's source
//!     device, XTEST or `send_event` flag, posting process, or injected flag,
//!     so XTEST, a posted `CGEvent` and `SendInput` cannot be told from a
//!     person here and nothing confirms. The view is then not even offered
//!     ([`ConfirmViewWindow::may_report_a_person_here`]);
//!   - a relayed activation: `attest_peer_activation` with the display
//!     server of the session, so only an unsandboxed sender on a Wayland
//!     session is a person's.
//! - **Automation suspends every attestation.** While Agent Harbor's desktop
//!   automation drives this desktop, or when that cannot be determined
//!   ([`crate::desktop_automation`]), no input is attested at all. The
//!   confirm view checks at both ends of a click: a press that began while
//!   automation ran does not confirm even when released after it ended
//!   ([`AnswerRoute::press_started`]).
//! - **A click that does not confirm spends nothing.** Injected, unreported
//!   or unverified input, and input while automation runs, leave the
//!   read-back pending and on screen, with a note saying why
//!   ([`Presentation::Shown`]'s `note`), until a person's own click, a
//!   cancel, the deadline or a stop.
//!
//! The listener checks the command first ([`confirmable_command`]): a command
//! holding a character a read-back cannot show faithfully, or wider than a
//! read-back shows in full, is refused, so the text the gate commits is
//! exactly what the person saw. The surface keeps its own deadline of
//! `AMBIENT_COMMIT_TTL` on a clock that counts sleep ([`boot_clock`]), besides
//! the gate's expiry on `Instant`, which stops while the machine is suspended
//! on Linux. The spoken OK is not wired: every read-back is proposed with no
//! operator input (`None`), and the gate's default policy refuses a spoken
//! answer.

use std::{
    collections::HashMap,
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc},
    time::{Duration, Instant},
};

use ah_voice::{
    AMBIENT_COMMIT_TTL, AmbientCommitGate, AmbientCommitRefusal, AmbientDeviceId,
    AmbientProposeError, ConfirmInputProof, ConfirmedAmbientCommit, DisplayServer,
    OnDeviceConfirmControl, OnDeviceConfirmSurface, PeerProcess, PendingAmbientCommit,
    PlatformInputReport,
};
use unicode_bidi::{BidiClass, bidi_class};
use unicode_properties::{GeneralCategory, UnicodeGeneralCategory};
use unicode_width::UnicodeWidthStr;

use crate::desktop_automation::{self, DesktopAutomation};

/// The device id of the listener's ambient commit gate. A read-back confirms
/// only on the device that proposed it; a gate lives as long as its
/// listener, so one id per process is enough.
const ALWAYS_ON_DEVICE: &str = "ah-background-always-on";

/// The widest command a read-back confirms, in display columns (Unicode
/// East Asian Width, https://www.unicode.org/reports/tr11/: a CJK character
/// takes two). The confirmation is only as good as what the person saw: 100
/// columns are meant to wrap to at most three lines of the notification or
/// the confirm view (an open real-session check). A wider command is
/// refused, never truncated.
pub(crate) const MAX_COMMAND_COLUMNS: usize = 100;

/// How often a waiting surface checks for cancellation and expiry.
const WAIT_SLICE: Duration = Duration::from_millis(25);

/// How many answers may wait for the surface at once. A burst of clicks
/// beyond this is dropped (`AnswerOutcome::Busy`); the person clicks again.
const ANSWER_QUEUE: usize = 8;

/// The most combining marks (Mn, Me) allowed in a row: two cover the
/// accents of the languages a read-back serves; a longer stack draws over
/// the lines around it.
const MAX_STACKED_MARKS: usize = 2;

/// The command text an always-on utterance asked for (after its leader
/// phrase), checked before it is proposed to the gate: the read-back must
/// show it in full and as it will be committed. It is refused, not
/// cleaned, when it holds a character the read-back would not show as what
/// it is ([`is_hidden`], or more than [`MAX_STACKED_MARKS`] combining marks
/// in a row). Runs of whitespace (newlines included) become one space.
/// Markup is text: `<`, `&` and `>` stay, and a presenter escapes them for
/// a server that interprets markup.
pub(crate) fn confirmable_command(command: &str) -> Result<String, Refused> {
    if command.chars().any(is_hidden) || has_stacked_marks(command) {
        return Err(Refused::HiddenCharacters);
    }
    let text = command.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.is_empty() {
        return Err(Refused::Empty);
    }
    let columns = text.width();
    if columns > MAX_COMMAND_COLUMNS {
        return Err(Refused::TooLong {
            columns,
            limit: MAX_COMMAND_COLUMNS,
        });
    }
    Ok(text)
}

/// A character the read-back would not show as what it is, or would show
/// reordered:
///
/// - a control character (Cc) that is not whitespace;
/// - any format character (general category Cf: bidirectional controls,
///   zero-width characters, joiners, the byte-order mark, tags, and the
///   number signs and format controls of other scripts), and the other
///   default-ignorable code points of [`is_invisible_format`];
/// - any character of a right-to-left or explicit bidirectional class (R,
///   AL, AN, and the embeddings, overrides and isolates): the read-back is
///   laid out left to right, and mixed-direction text can show its words in
///   another order than they are committed in. Hebrew and Arabic commands
///   are therefore refused here; hold-to-talk and the launcher take them.
///
/// https://www.unicode.org/reports/tr9/, https://www.unicode.org/reports/tr44/
fn is_hidden(c: char) -> bool {
    (c.is_control() && !c.is_whitespace())
        || c.general_category() == GeneralCategory::Format
        || is_invisible_format(c)
        || is_right_to_left_or_explicit(c)
}

fn is_right_to_left_or_explicit(c: char) -> bool {
    matches!(
        bidi_class(c),
        BidiClass::R
            | BidiClass::AL
            | BidiClass::AN
            | BidiClass::LRE
            | BidiClass::RLE
            | BidiClass::LRO
            | BidiClass::RLO
            | BidiClass::PDF
            | BidiClass::LRI
            | BidiClass::RLI
            | BidiClass::FSI
            | BidiClass::PDI
    )
}

/// Whether more than [`MAX_STACKED_MARKS`] combining marks (Mn, Me) follow
/// one another.
fn has_stacked_marks(text: &str) -> bool {
    let mut run = 0;
    for c in text.chars() {
        let mark = matches!(
            c.general_category(),
            GeneralCategory::NonspacingMark | GeneralCategory::EnclosingMark
        );
        run = if mark { run + 1 } else { 0 };
        if run > MAX_STACKED_MARKS {
            return true;
        }
    }
    false
}

/// Default-ignorable code points that render as nothing and are not all in
/// category Cf (Hangul fillers, variation selectors, the combining grapheme
/// joiner), https://www.unicode.org/reports/tr44/#Default_Ignorable_Code_Point.
fn is_invisible_format(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FE00}'..='\u{FE0F}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E0FFF}'
    )
}

/// Why an always-on request created nothing. Every variant means "create
/// nothing".
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Refused {
    /// Nobody confirmed the read-back before it expired.
    Expired,
    /// The listener stopped while the read-back was pending.
    Cancelled,
    /// The person chose "Cancel" or dismissed the read-back.
    Dismissed,
    /// The read-back could not be shown, so nobody could confirm it.
    NotPresented(String),
    /// The command is wider than a read-back shows in full.
    TooLong { columns: usize, limit: usize },
    /// The command holds a character a read-back cannot show faithfully:
    /// invisible, control, right-to-left or stacked marks.
    HiddenCharacters,
    /// The command is empty.
    Empty,
    /// The person chose "Edit" on the read-back of this text: it may go into
    /// an empty launcher composer, unfocused, never sent from there by
    /// itself.
    Edited(String),
    /// No confirm surface of this desktop can report a person's input, so
    /// there is no read-back: hold-to-talk and the launcher remain.
    Unverifiable(String),
    /// The gate made no read-back.
    NoProposal(AmbientProposeError),
    /// The gate closed the read-back (expired, superseded).
    Gate(AmbientCommitRefusal),
}

impl fmt::Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Expired => f.write_str("nobody confirmed the read-back before it expired"),
            Self::Cancelled => f.write_str("listening stopped before the read-back was answered"),
            Self::Dismissed => f.write_str("the read-back was cancelled"),
            Self::NotPresented(reason) => write!(f, "the read-back could not be shown: {reason}"),
            Self::TooLong { columns, limit } => write!(
                f,
                "the request is {columns} columns wide, more than the {limit} a read-back shows \
                 in full; say it again shorter, or use hold-to-talk or the launcher"
            ),
            Self::HiddenCharacters => f.write_str(
                "the request holds characters a read-back cannot show; say it again, or use \
                 hold-to-talk or the launcher",
            ),
            Self::Empty => f.write_str("the request is empty"),
            Self::Edited(_) => f.write_str("you chose Edit"),
            Self::Unverifiable(reason) => write!(
                f,
                "voice requests heard by the always-on listener cannot be confirmed here \
                 ({reason}); use hold-to-talk or the launcher"
            ),
            Self::NoProposal(err) => write!(f, "no read-back could be made: {err}"),
            Self::Gate(refusal) => write!(f, "the read-back gate refused it: {refusal}"),
        }
    }
}

/// Why an input on the confirm surface was not attested at all: the
/// read-back stays pending.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NotAttested {
    /// Agent Harbor's desktop automation drives this desktop: these
    /// sessions.
    AutomationActive(Vec<String>),
    /// Whether it does could not be determined.
    AutomationUnknown(String),
}

impl fmt::Display for NotAttested {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AutomationActive(sessions) => write!(
                f,
                "Agent Harbor desktop automation is running on this desktop ({}), and its \
                 clicks cannot be told from yours. The request is still waiting: end that \
                 session, then choose Run task again.",
                sessions.join(", ")
            ),
            Self::AutomationUnknown(why) => write!(
                f,
                "Agent Harbor could not check whether its desktop automation is running on \
                 this desktop ({why}). The request is still waiting."
            ),
        }
    }
}

/// The note for an answer the gate refused while the read-back stays
/// pending.
fn still_waiting(refusal: AmbientCommitRefusal) -> String {
    let why = match refusal {
        AmbientCommitRefusal::InjectedInput => {
            "That click was reported as injected input, not yours.".to_owned()
        }
        AmbientCommitRefusal::InputOriginUndetermined => {
            "This desktop does not report where that click came from, so it cannot count as \
             yours."
                .to_owned()
        }
        AmbientCommitRefusal::UnverifiedPeer => {
            "That answer was relayed by a sandboxed or unverified program.".to_owned()
        }
        other => format!("The read-back gate did not take that answer: {other}."),
    };
    format!("{why} The request is still waiting.")
}

/// Whether a gate refusal closes the read-back (`AmbientCommitRefusal`
/// lists them); every other refusal leaves it pending.
fn closes_read_back(refusal: AmbientCommitRefusal) -> bool {
    matches!(
        refusal,
        AmbientCommitRefusal::NoLongerPending
            | AmbientCommitRefusal::Expired
            | AmbientCommitRefusal::Superseded
            | AmbientCommitRefusal::PrecedesReadBack
    )
}

/// A read-back as a presenter shows it.
// Only the Linux notification reads the title and the time to live.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadBack {
    /// Unguessable: the route of this read-back's answers, carried in its
    /// action keys. The gate's own nonce never leaves the gate.
    pub(crate) nonce: String,
    pub(crate) title: String,
    /// The gate's read-back text, verbatim: exactly what a confirmation
    /// commits. Plain text; a presenter escapes it for a server that reads
    /// markup.
    pub(crate) body: String,
    /// How long the read-back waits for its answer.
    pub(crate) ttl: Duration,
}

impl ReadBack {
    fn new(nonce: String, read_back_text: &str, ttl: Duration) -> Self {
        Self {
            nonce,
            title: "Run this task? Agent Harbor heard:".to_owned(),
            body: read_back_text.to_owned(),
            ttl,
        }
    }
}

/// An answer to a read-back, as an input handler delivered it.
#[derive(Debug)]
pub(crate) enum ReadBackAnswer {
    /// "Run task", attested by the gate's confirm surface with the origin
    /// the platform reports. Only the gate decides whether it confirms.
    Run(ConfirmInputProof),
    /// "Run task" while nothing may be attested (desktop automation).
    NotAttested(NotAttested),
    /// "Edit": the command may go into an empty launcher composer.
    Edit,
    /// "Cancel", or the notification was dismissed.
    Cancel,
}

/// How a presenter showed a read-back.
pub(crate) enum Presentation {
    /// Shown. `close` removes it from the screen; `note` shows why an answer
    /// did not confirm while the read-back stays pending.
    Shown {
        close: Box<dyn FnOnce() + Send>,
        note: Box<dyn Fn(&str) + Send>,
    },
    /// Not shown: this surface cannot report a person's input here (the
    /// reason says why).
    Unverifiable(&'static str),
}

/// Shows a read-back to the person at this device and routes each answer
/// through the [`AnswerRoute`] it is given. Crate-private; outside tests the
/// only implementations are the desktop presenter here and the launcher's
/// confirm view (`crate::LauncherConfirmPresenter`), pinned by
/// `the_gate_is_reached_only_through_this_module`.
pub(crate) trait ReadBackPresenter: Send + Sync {
    fn present(&self, read_back: &ReadBack, route: AnswerRoute) -> anyhow::Result<Presentation>;
}

/// The production presenter: on a Linux Wayland session, a freedesktop
/// notification with typed actions from an allowlisted server; wherever
/// that is not available, the `fallback`: the launcher's confirm view.
/// Without a fallback there is no read-back there. The shipped allowlist is
/// empty (`notifications::read_back`), so today every read-back takes the
/// fallback.
struct DesktopPresenter {
    fallback: Option<Arc<dyn ReadBackPresenter>>,
}

impl ReadBackPresenter for DesktopPresenter {
    fn present(&self, read_back: &ReadBack, route: AnswerRoute) -> anyhow::Result<Presentation> {
        // On X11 a relayed activation never confirms (`DisplayServer::X11`),
        // and macOS and Windows have no verified notification path, so the
        // notification is offered only on a Wayland session.
        #[cfg(target_os = "linux")]
        let notified = if session_display_server() == DisplayServer::Wayland {
            crate::notifications::read_back::show(read_back, route.clone())
        } else {
            Ok(Presentation::Unverifiable(
                "a click on a notification cannot be shown to be yours on an X11 session",
            ))
        };
        #[cfg(not(target_os = "linux"))]
        let notified = Ok(Presentation::Unverifiable(
            "this desktop cannot verify where a notification answer came from",
        ));
        present_with_fallback(notified, self.fallback.as_deref(), read_back, route)
    }
}

/// The notification's presentation when it was shown; otherwise the
/// fallback's, when there is one; otherwise the notification's refusal.
fn present_with_fallback(
    notified: anyhow::Result<Presentation>,
    fallback: Option<&dyn ReadBackPresenter>,
    read_back: &ReadBack,
    route: AnswerRoute,
) -> anyhow::Result<Presentation> {
    match (notified, fallback) {
        (Ok(Presentation::Shown { close, note }), _) => Ok(Presentation::Shown { close, note }),
        (Ok(Presentation::Unverifiable(_)) | Err(_), Some(fallback)) => {
            fallback.present(read_back, route)
        }
        (notified, None) => notified,
    }
}

/// The display server of this desktop session, as the session reports it:
/// Wayland only when `XDG_SESSION_TYPE` says so, X11 (which confirms no
/// relayed activation) otherwise.
fn session_display_server() -> DisplayServer {
    if std::env::var("XDG_SESSION_TYPE").is_ok_and(|kind| kind == "wayland") {
        DisplayServer::Wayland
    } else {
        DisplayServer::X11
    }
}

/// What kind of window the launcher's confirm view is, read from its own
/// window handle in the click handler. Only [`Self::of`] makes one outside
/// tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ConfirmViewWindow(ViewWindowKind);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ViewWindowKind {
    /// A native Wayland client: the compositor delivers to it only the
    /// person's input and the input of clients it grants an input protocol.
    NativeWayland,
    /// Anything else: X11 or Xwayland, macOS, Windows, or a window whose
    /// handle cannot be read. Nothing Slint reports about a click there says
    /// whether it was injected.
    Other,
}

impl ConfirmViewWindow {
    /// The kind of `window`, from its raw window handle.
    pub(crate) fn of(window: &slint::Window) -> Self {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle();
        let kind = match handle.window_handle().map(|handle| handle.as_raw()) {
            Ok(RawWindowHandle::Wayland(_)) => ViewWindowKind::NativeWayland,
            _ => ViewWindowKind::Other,
        };
        Self(kind)
    }

    /// Whether the confirm view can be offered at all: whether its window
    /// will be a native Wayland client, as winit chooses one (a Wayland
    /// display to connect to). A guess made before the window exists; the
    /// click itself is attested from the real handle ([`Self::of`]).
    pub(crate) fn may_report_a_person_here() -> bool {
        cfg!(target_os = "linux")
            && std::env::var_os("WAYLAND_DISPLAY").is_some()
            && !std::env::var("SLINT_BACKEND").is_ok_and(|backend| backend.contains("x11"))
    }

    /// What the platform reports about a click in this window, per the
    /// gate's contract (`PlatformInputReport`).
    fn input_report(self) -> PlatformInputReport {
        match self.0 {
            ViewWindowKind::NativeWayland => PlatformInputReport::WaylandUnreported,
            ViewWindowKind::Other => PlatformInputReport::Unreported,
        }
    }

    #[cfg(test)]
    pub(crate) fn native_wayland_for_test() -> Self {
        Self(ViewWindowKind::NativeWayland)
    }

    #[cfg(test)]
    pub(crate) fn other_for_test() -> Self {
        Self(ViewWindowKind::Other)
    }
}

/// Reports whether Agent Harbor's desktop automation drives this desktop.
pub(crate) type AutomationProbe = Arc<dyn Fn() -> DesktopAutomation + Send + Sync>;

/// The gate's confirm surface, in the hands of the input handlers: the
/// only maker of `ConfirmInputProof`s in the crate.
pub(crate) struct ConfirmInputs {
    surface: OnDeviceConfirmSurface,
    automation: AutomationProbe,
    display: DisplayServer,
}

impl ConfirmInputs {
    /// A click on the confirm view's "Run task", in its handler: not
    /// attested when automation held the press it completes, or holds now.
    fn attest_view_click(&self, press: RunPress, window: ConfirmViewWindow) -> ReadBackAnswer {
        if let Some(held) = press.held {
            return ReadBackAnswer::NotAttested(held);
        }
        if let Some(held) = self.automation_hold() {
            return ReadBackAnswer::NotAttested(held);
        }
        ReadBackAnswer::Run(self.surface.attest_confirm_view_input(window.input_report()))
    }

    /// A "Run task" activation relayed over D-Bus by `sender`, in its
    /// handler.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn attest_relayed(&self, sender: &PeerProcess) -> ReadBackAnswer {
        if let Some(held) = self.automation_hold() {
            return ReadBackAnswer::NotAttested(held);
        }
        ReadBackAnswer::Run(self.surface.attest_peer_activation(sender, self.display))
    }

    /// While desktop automation drives this desktop, or that is unknown,
    /// nothing is attested: the gate's threat model, "Untrusted, though
    /// unsandboxed".
    fn automation_hold(&self) -> Option<NotAttested> {
        match (self.automation)() {
            DesktopAutomation::Inactive => None,
            DesktopAutomation::Active(sessions) => Some(NotAttested::AutomationActive(sessions)),
            DesktopAutomation::Unknown(why) => Some(NotAttested::AutomationUnknown(why)),
        }
    }
}

/// A pointer press on the confirm view's "Run task", as it began: whether
/// desktop automation held attestation at that moment. Only
/// [`AnswerRoute::press_started`] makes one, so the click handler cannot
/// claim a press began unheld.
#[derive(Debug)]
pub(crate) struct RunPress {
    held: Option<NotAttested>,
}

/// How an input handler answers the read-back it shows. Presenters get one
/// per read-back and never see the confirm surface itself.
#[derive(Clone)]
pub(crate) struct AnswerRoute {
    answers: Arc<PendingReadBacks>,
    inputs: Arc<ConfirmInputs>,
}

impl AnswerRoute {
    /// A pointer press began on "Run task" in the launcher's confirm view:
    /// call in the handler of that press. Desktop automation is checked
    /// now, so a press that began while it ran confirms nothing, whenever it
    /// is released.
    pub(crate) fn press_started(&self) -> RunPress {
        RunPress {
            held: self.inputs.automation_hold(),
        }
    }

    /// "Run task" clicked in the launcher's confirm view, completing
    /// `press`: call only in the handler of that click, after the view's
    /// arming delay. Desktop automation is checked again now.
    pub(crate) fn run_from_view(
        &self,
        nonce: &str,
        press: RunPress,
        window: ConfirmViewWindow,
    ) -> AnswerOutcome {
        self.answers.answer(nonce, self.inputs.attest_view_click(press, window))
    }

    /// "Run task" relayed by the notification server `sender`, as
    /// `PeerProcess::inspect` found it for this activation's own message.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn run_from_relay(&self, nonce: &str, sender: &PeerProcess) -> AnswerOutcome {
        self.answers.answer(nonce, self.inputs.attest_relayed(sender))
    }

    /// "Edit".
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    pub(crate) fn edit(&self, nonce: &str) -> AnswerOutcome {
        self.answers.answer(nonce, ReadBackAnswer::Edit)
    }

    /// "Cancel", or a dismissal.
    pub(crate) fn cancel(&self, nonce: &str) -> AnswerOutcome {
        self.answers.answer(nonce, ReadBackAnswer::Cancel)
    }

    /// A route to `answers` with a confirm surface of its own (a fresh
    /// gate's), on a Wayland session, for tests that play an input handler.
    #[cfg(test)]
    pub(crate) fn for_test(answers: Arc<PendingReadBacks>, automation: AutomationProbe) -> Self {
        let device = AmbientDeviceId::new("test-desk").expect("a device name");
        let surface = AmbientCommitGate::new(device)
            .take_confirm_surface()
            .expect("a new gate's confirm surface");
        Self {
            answers,
            inputs: Arc::new(ConfirmInputs {
                surface,
                automation,
                display: DisplayServer::Wayland,
            }),
        }
    }
}

/// How `PendingReadBacks::answer` took an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AnswerOutcome {
    /// Delivered to the waiting surface.
    Taken,
    /// No pending read-back has this nonce: never issued, or over.
    Unknown,
    /// The read-back expired before the answer.
    Expired,
    /// Too many answers are already waiting; nothing was delivered.
    Busy,
}

/// A reading of a clock that keeps counting while the machine sleeps, or
/// `None` when there is none.
type Clock = Arc<dyn Fn() -> Option<Duration> + Send + Sync>;

struct PendingEntry {
    /// A [`Clock`] reading.
    expires_at: Duration,
    answer: mpsc::SyncSender<ReadBackAnswer>,
}

/// The read-backs waiting for their answer, by nonce.
pub(crate) struct PendingReadBacks {
    entries: Mutex<HashMap<String, PendingEntry>>,
    clock: Clock,
}

impl PendingReadBacks {
    pub(crate) fn new(clock: Clock) -> Self {
        Self {
            entries: Mutex::new(HashMap::new()),
            clock,
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, PendingEntry>> {
        // The map stays consistent across a panic in another holder (every
        // update is a single insert or remove), so a poisoned lock is safe
        // to keep using.
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Option<Duration> {
        (self.clock)()
    }

    /// Whether a deadline has passed. A clock that cannot be read counts as
    /// expired.
    fn expired(&self, expires_at: Duration) -> bool {
        self.now().is_none_or(|now| now >= expires_at)
    }

    fn insert(&self, nonce: String, entry: PendingEntry) {
        self.entries().insert(nonce, entry);
    }

    /// Remove a read-back; no answer can reach it afterwards.
    fn withdraw(&self, nonce: &str) {
        self.entries().remove(nonce);
    }

    /// A pending read-back with this nonce that never expires, and the
    /// channel its answers arrive on.
    #[cfg(test)]
    pub(crate) fn expect_answer(&self, nonce: &str) -> mpsc::Receiver<ReadBackAnswer> {
        let (answer, answers) = mpsc::sync_channel(ANSWER_QUEUE);
        let expires_at = Duration::MAX;
        self.insert(nonce.to_owned(), PendingEntry { expires_at, answer });
        answers
    }

    /// Deliver an answer to the read-back with this nonce while it is
    /// pending. The read-back stays pending until its surface ends it, so an
    /// answer that does not confirm spends nothing; a nonce stops taking
    /// answers once the surface withdraws it.
    fn answer(&self, nonce: &str, answer: ReadBackAnswer) -> AnswerOutcome {
        let mut entries = self.entries();
        let Some(entry) = entries.get(nonce) else {
            return AnswerOutcome::Unknown;
        };
        if self.expired(entry.expires_at) {
            entries.remove(nonce);
            return AnswerOutcome::Expired;
        }
        // Sent under the lock, before the deadline: the waiting surface finds
        // it even when it decides at the same moment that time is up.
        match entry.answer.try_send(answer) {
            Ok(()) => AnswerOutcome::Taken,
            Err(mpsc::TrySendError::Full(_)) => AnswerOutcome::Busy,
            Err(mpsc::TrySendError::Disconnected(_)) => {
                entries.remove(nonce);
                AnswerOutcome::Unknown
            }
        }
    }
}

/// The confirm surface of this device for the gate's read-backs: shows the
/// read-back and waits for a person's confirmation.
pub(crate) struct ReadBackSurface {
    pending: Arc<PendingReadBacks>,
    presenter: Arc<dyn ReadBackPresenter>,
    ttl: Duration,
    automation: AutomationProbe,
    display: DisplayServer,
}

impl ReadBackSurface {
    /// The desktop surface, the only constructor outside tests: the desktop
    /// presenter with its `fallback` (the launcher's confirm view, where the
    /// launcher runs), the automation registry, `boot_clock` and the gate's
    /// `AMBIENT_COMMIT_TTL`.
    pub(crate) fn desktop(fallback: Option<Arc<dyn ReadBackPresenter>>) -> Self {
        Self {
            pending: Arc::new(PendingReadBacks::new(Arc::new(boot_clock))),
            presenter: Arc::new(DesktopPresenter { fallback }),
            ttl: AMBIENT_COMMIT_TTL,
            automation: Arc::new(desktop_automation::this_desktop),
            display: session_display_server(),
        }
    }

    /// A surface with a test presenter (the screen and the person), a test
    /// automation probe, and a Wayland session.
    #[cfg(test)]
    pub(crate) fn with_presenter(
        pending: Arc<PendingReadBacks>,
        presenter: Arc<dyn ReadBackPresenter>,
        ttl: Duration,
        automation: AutomationProbe,
    ) -> Self {
        Self {
            pending,
            presenter,
            ttl,
            automation,
            display: DisplayServer::Wayland,
        }
    }

    /// A surface that shows nothing and refuses every read-back, for tests
    /// whose listener never confirms.
    #[cfg(test)]
    pub(crate) fn refusing() -> Self {
        Self::with_presenter(
            Arc::new(PendingReadBacks::new(Arc::new(|| Some(Duration::ZERO)))),
            Arc::new(tests::Refusing),
            AMBIENT_COMMIT_TTL,
            Arc::new(|| DesktopAutomation::Inactive),
        )
    }

    /// Show the read-back of `control` and wait until a person's input
    /// confirms it through `gate`, the person cancels, the deadline passes or
    /// the listener stops (`cancelled`). An answer that the gate refuses
    /// without closing the read-back, and one that was not attested at all,
    /// leave it pending and on screen, with a note saying why.
    fn ask(
        &self,
        gate: &AmbientCommitGate,
        pending: &mut PendingAmbientCommit,
        control: OnDeviceConfirmControl,
        inputs: &Arc<ConfirmInputs>,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<ConfirmedAmbientCommit, Refused> {
        let Some(now) = self.pending.now() else {
            return Err(Refused::Unverifiable(
                "this platform has no clock that counts sleep".to_owned(),
            ));
        };
        let expires_at = now.saturating_add(self.ttl);
        let nonce = new_nonce();
        let (answer, answers) = mpsc::sync_channel(ANSWER_QUEUE);
        self.pending.insert(nonce.clone(), PendingEntry { expires_at, answer });
        let read_back = ReadBack::new(nonce.clone(), control.read_back_text(), self.ttl);
        let route = AnswerRoute {
            answers: Arc::clone(&self.pending),
            inputs: Arc::clone(inputs),
        };
        let (close, note) = match self.presenter.present(&read_back, route) {
            Ok(Presentation::Shown { close, note }) => (close, note),
            Ok(Presentation::Unverifiable(reason)) => {
                self.pending.withdraw(&nonce);
                return Err(Refused::Unverifiable(reason.to_owned()));
            }
            Err(err) => {
                self.pending.withdraw(&nonce);
                return Err(Refused::NotPresented(format!("{err:#}")));
            }
        };
        let outcome = loop {
            let answer = match self.wait(expires_at, &answers, cancelled) {
                Ok(answer) => answer,
                Err(refused) => break Err(refused),
            };
            match answer {
                ReadBackAnswer::Run(proof) => {
                    let confirmation = control.user_confirmed(proof);
                    match gate.confirm(pending, &confirmation, Instant::now()) {
                        Ok(commit) => break Ok(commit),
                        Err(refusal) if closes_read_back(refusal) => {
                            break Err(Refused::Gate(refusal));
                        }
                        // Injected, unreported or unverified input: the
                        // read-back stays pending for the person's own.
                        Err(refusal) => note(still_waiting(refusal).as_str()),
                    }
                }
                ReadBackAnswer::NotAttested(held) => note(held.to_string().as_str()),
                ReadBackAnswer::Edit => {
                    break Err(Refused::Edited(control.read_back_text().to_owned()));
                }
                ReadBackAnswer::Cancel => break Err(Refused::Dismissed),
            }
        };
        // Whatever the outcome, the read-back is over: no later answer
        // reaches it, and it leaves the screen.
        self.pending.withdraw(&nonce);
        close();
        outcome
    }

    /// Wait for the next answer until the deadline or a stop.
    fn wait(
        &self,
        expires_at: Duration,
        answers: &mpsc::Receiver<ReadBackAnswer>,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<ReadBackAnswer, Refused> {
        loop {
            if cancelled() {
                return Err(Refused::Cancelled);
            }
            if self.pending.expired(expires_at) {
                // `answer` takes nothing after the deadline, so whatever is
                // in the channel now was given in time.
                return answers.try_recv().map_err(|_| Refused::Expired);
            }
            match answers.recv_timeout(WAIT_SLICE) {
                Ok(answer) => return Ok(answer),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Refused::Expired),
            }
        }
    }
}

/// The always-on listener's requests: its ambient commit gate and the
/// gate's confirm surface. The listener holds one for as long as it runs
/// and reaches the gate only through [`Self::request`].
pub(crate) struct AmbientRequests {
    gate: AmbientCommitGate,
    inputs: Arc<ConfirmInputs>,
}

impl AmbientRequests {
    /// A fresh gate, with the default policy (only a confirm on this device
    /// commits), whose confirm surface goes to the input handlers of
    /// `surface`'s presenters, and to nothing else.
    pub(crate) fn new(surface: &ReadBackSurface) -> Self {
        let device = AmbientDeviceId::new(ALWAYS_ON_DEVICE).expect("a non-blank device name");
        let mut gate = AmbientCommitGate::new(device);
        let confirm_surface = gate.take_confirm_surface().expect("a new gate's confirm surface");
        let inputs = Arc::new(ConfirmInputs {
            surface: confirm_surface,
            automation: Arc::clone(&surface.automation),
            display: surface.display,
        });
        Self { gate, inputs }
    }

    /// Read `command` back on `surface` and return the commit a person
    /// confirmed on this device, or why there is none. Nothing here creates
    /// anything. The proposal names no operator input, so the read-back is
    /// a proposal card that only a tap on this device confirms.
    pub(crate) fn request(
        &mut self,
        command: &str,
        surface: &ReadBackSurface,
        cancelled: &(dyn Fn() -> bool + Send + Sync),
    ) -> Result<ConfirmedAmbientCommit, Refused> {
        let command = confirmable_command(command)?;
        let operator_last_input_at = None;
        let (mut pending, control) = self
            .gate
            .propose(&command, operator_last_input_at, Instant::now())
            .map_err(Refused::NoProposal)?;
        surface.ask(&self.gate, &mut pending, control, &self.inputs, cancelled)
    }
}

/// The time since boot, counting the time the machine slept: Linux
/// `CLOCK_BOOTTIME`; on macOS `CLOCK_MONOTONIC`, which keeps counting while
/// asleep (std's `Instant` does not count sleep on either: it reads
/// `CLOCK_MONOTONIC` on Linux and `CLOCK_UPTIME_RAW` on macOS). `None`
/// elsewhere or when the clock cannot be read, which refuses every
/// read-back there (Windows: no read-back, so always-on requests there are
/// refused before any surface shows).
///
/// https://man7.org/linux/man-pages/man2/clock_gettime.2.html,
/// https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man3/clock_gettime.3.html,
/// https://doc.rust-lang.org/std/time/struct.Instant.html#underlying-system-calls
pub(crate) fn boot_clock() -> Option<Duration> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        let mut reading = std::mem::MaybeUninit::<libc::timespec>::uninit();
        // SAFETY: `reading` is a writable timespec, which clock_gettime
        // fills when it returns 0.
        if unsafe { libc::clock_gettime(BOOT_CLOCK, reading.as_mut_ptr()) } != 0 {
            return None;
        }
        // SAFETY: clock_gettime returned 0, so it initialised `reading`.
        let reading = unsafe { reading.assume_init() };
        let secs = u64::try_from(reading.tv_sec).ok()?;
        let nanos = u32::try_from(reading.tv_nsec).ok()?;
        Some(Duration::new(secs, nanos))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// The clock `boot_clock` reads.
#[cfg(target_os = "linux")]
const BOOT_CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
/// The clock `boot_clock` reads.
#[cfg(target_os = "macos")]
const BOOT_CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;

/// A fresh read-back nonce: a v4 UUID, 122 bits from the OS random source.
fn new_nonce() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use ah_voice::{AmbientConfirmation, InputOrigin, PersonInputSource, SpeakerVerdict};
    use std::fs::{self, File};
    use std::io::Write;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// Each test's log; its path is printed when the test fails.
    pub(crate) struct TestLog {
        file: File,
        path: PathBuf,
    }

    impl TestLog {
        pub(crate) fn new(test_name: &str) -> Self {
            let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-background-readback");
            fs::create_dir_all(&dir).expect("create read-back test log directory");
            let timestamp =
                SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
            let path = dir.join(format!("{test_name}-{timestamp}.log"));
            let mut file = File::create(&path).expect("create read-back test log");
            writeln!(file, "test={test_name}").expect("write read-back test log header");
            Self { file, path }
        }

        pub(crate) fn write(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write read-back test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let size = self.file.metadata().map(|metadata| metadata.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log: {} ({size} bytes)",
                    self.path.display()
                );
            }
        }
    }

    /// A clock the test moves by hand, in milliseconds.
    #[derive(Clone, Default)]
    pub(crate) struct ManualClock(Arc<AtomicU64>);

    impl ManualClock {
        pub(crate) fn clock(&self) -> Clock {
            let now = Arc::clone(&self.0);
            Arc::new(move || Some(Duration::from_millis(now.load(Ordering::SeqCst))))
        }

        pub(crate) fn advance(&self, by: Duration) {
            let millis = u64::try_from(by.as_millis()).unwrap_or(u64::MAX);
            self.0.fetch_add(millis, Ordering::SeqCst);
        }
    }

    /// An automation probe the test switches.
    #[derive(Clone, Default)]
    pub(crate) struct AutomationSwitch(Arc<AtomicBool>);

    impl AutomationSwitch {
        pub(crate) fn probe(&self) -> AutomationProbe {
            let on = Arc::clone(&self.0);
            Arc::new(move || {
                if on.load(Ordering::SeqCst) {
                    DesktopAutomation::Active(vec!["agent-desktop-1".to_owned()])
                } else {
                    DesktopAutomation::Inactive
                }
            })
        }

        pub(crate) fn set(&self, on: bool) {
            self.0.store(on, Ordering::SeqCst);
        }
    }

    /// A probe that reports no automation.
    pub(crate) fn no_automation() -> AutomationProbe {
        Arc::new(|| DesktopAutomation::Inactive)
    }

    /// What the screen shows of one read-back: the read-back, the route its
    /// input handlers answer through, and the notes the surface left.
    pub(crate) struct Shown {
        pub(crate) read_back: ReadBack,
        pub(crate) route: AnswerRoute,
        pub(crate) notes: mpsc::Receiver<String>,
        pub(crate) closed: Arc<AtomicBool>,
    }

    impl Shown {
        /// A click on the confirm view's "Run task" in a window of `window`'s
        /// kind: a press and its release, at once.
        pub(crate) fn click_run(&self, window: ConfirmViewWindow) -> AnswerOutcome {
            let press = self.press_run();
            self.release_run(press, window)
        }

        /// A press on "Run task", released later with [`Self::release_run`].
        pub(crate) fn press_run(&self) -> RunPress {
            self.route.press_started()
        }

        /// The release over "Run task" that completes `press`.
        pub(crate) fn release_run(
            &self,
            press: RunPress,
            window: ConfirmViewWindow,
        ) -> AnswerOutcome {
            self.route.run_from_view(&self.read_back.nonce, press, window)
        }

        /// The next note, waiting for it.
        pub(crate) fn next_note(&self) -> String {
            self.notes
                .recv_timeout(Duration::from_secs(30))
                .expect("a note on the read-back")
        }
    }

    /// Shows nothing; hands each read-back, its route and its notes to the
    /// test, which plays the person and the input handlers.
    pub(crate) struct Screen(pub(crate) mpsc::Sender<Shown>);

    impl ReadBackPresenter for Screen {
        fn present(
            &self,
            read_back: &ReadBack,
            route: AnswerRoute,
        ) -> anyhow::Result<Presentation> {
            let (note_tx, notes) = mpsc::channel();
            let closed = Arc::new(AtomicBool::new(false));
            self.0
                .send(Shown {
                    read_back: read_back.clone(),
                    route,
                    notes,
                    closed: Arc::clone(&closed),
                })
                .map_err(|_| anyhow::anyhow!("the test screen is gone"))?;
            Ok(Presentation::Shown {
                close: Box::new(move || closed.store(true, Ordering::SeqCst)),
                note: Box::new(move |note| {
                    let _ = note_tx.send(note.to_owned());
                }),
            })
        }
    }

    /// Shows nothing and refuses every read-back.
    pub(crate) struct Refusing;

    impl ReadBackPresenter for Refusing {
        fn present(
            &self,
            _read_back: &ReadBack,
            _route: AnswerRoute,
        ) -> anyhow::Result<Presentation> {
            Ok(Presentation::Unverifiable("a test surface that refuses"))
        }
    }

    struct FailingPresenter;

    impl ReadBackPresenter for FailingPresenter {
        fn present(
            &self,
            _read_back: &ReadBack,
            _route: AnswerRoute,
        ) -> anyhow::Result<Presentation> {
            anyhow::bail!("no notification service")
        }
    }

    fn never_cancelled() -> bool {
        false
    }

    /// A surface on a test screen, with its pending read-backs and clock.
    struct Harness {
        surface: Arc<ReadBackSurface>,
        shown: mpsc::Receiver<Shown>,
        clock: ManualClock,
        automation: AutomationSwitch,
    }

    fn harness() -> Harness {
        let clock = ManualClock::default();
        let automation = AutomationSwitch::default();
        let pending = Arc::new(PendingReadBacks::new(clock.clock()));
        let (shown_tx, shown) = mpsc::channel();
        let surface = Arc::new(ReadBackSurface::with_presenter(
            pending,
            Arc::new(Screen(shown_tx)),
            AMBIENT_COMMIT_TTL,
            automation.probe(),
        ));
        Harness {
            surface,
            shown,
            clock,
            automation,
        }
    }

    impl Harness {
        /// Request `command` on a thread; returns the thread and what the
        /// screen shows.
        fn request(
            &self,
            command: &str,
        ) -> (std::thread::JoinHandle<Result<String, Refused>>, Shown) {
            let surface = Arc::clone(&self.surface);
            let command = command.to_owned();
            let worker = std::thread::spawn(move || {
                let mut requests = AmbientRequests::new(&surface);
                requests
                    .request(&command, &surface, &never_cancelled)
                    .map(ConfirmedAmbientCommit::into_command_text)
            });
            let shown = self.shown.recv_timeout(Duration::from_secs(30)).expect("shown");
            (worker, shown)
        }
    }

    /// A person's click in a native Wayland confirm view confirms, and the
    /// commit is exactly the text shown; the read-back then leaves the
    /// screen and takes no further answer.
    /// Falsifying mutations: report the native Wayland view as
    /// `PlatformInputReport::Unreported` in `ConfirmViewWindow::input_report`
    /// (nothing confirms), or show anything but `control.read_back_text()`.
    #[test]
    fn a_click_in_a_native_wayland_view_confirms_the_text_shown() {
        let mut log = TestLog::new("a_click_in_a_native_wayland_view_confirms_the_text_shown");
        let harness = harness();
        let (worker, shown) = harness.request("run  the tests");
        let clicked = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let outcome = worker.join().expect("the request thread joins");
        let late = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        log.write(format!(
            "body={:?} clicked={clicked:?} outcome={outcome:?} late={late:?}",
            shown.read_back.body
        ));
        assert_eq!(shown.read_back.body, "run the tests");
        assert_eq!(clicked, AnswerOutcome::Taken);
        assert_eq!(outcome, Ok("run the tests".to_owned()));
        assert!(shown.closed.load(Ordering::SeqCst));
        assert_eq!(late, AnswerOutcome::Unknown);
    }

    /// A click that the platform cannot report as a person's (the view
    /// under X11, macOS or Windows: `Unreported`) does not confirm and
    /// spends nothing: the same read-back stays pending, says why, and a
    /// person's click then confirms it.
    /// Falsifying mutations: report `ViewWindowKind::Other` as
    /// `PlatformInputReport::Hardware`, or break out of the wait in
    /// `ReadBackSurface::ask` on any gate refusal (the read-back then closes
    /// on the first click and the second is `Unknown`).
    #[test]
    fn an_unreported_click_leaves_the_read_back_pending() {
        let mut log = TestLog::new("an_unreported_click_leaves_the_read_back_pending");
        let harness = harness();
        let (worker, shown) = harness.request("run the tests");
        let first = shown.click_run(ConfirmViewWindow::other_for_test());
        let note = shown.next_note();
        let still_pending = !worker.is_finished();
        let second = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let outcome = worker.join().expect("the request thread joins");
        log.write(format!(
            "first={first:?} note={note:?} still_pending={still_pending} second={second:?} \
             outcome={outcome:?}"
        ));
        assert_eq!(first, AnswerOutcome::Taken);
        assert!(
            note.contains("does not report where that click came from"),
            "{note}"
        );
        assert!(still_pending);
        assert_eq!(second, AnswerOutcome::Taken);
        assert_eq!(outcome, Ok("run the tests".to_owned()));
    }

    /// A click released while Agent Harbor's desktop automation drives
    /// this desktop is not attested: the read-back stays pending with a note
    /// naming the automation, even for a native Wayland view whose click
    /// would otherwise confirm; once the automation ends, the person's click
    /// on the same read-back confirms it. The first press begins before the
    /// automation does, so only the check at release holds it.
    /// Falsifying mutations: drop the release-time `automation_hold` check
    /// from `ConfirmInputs::attest_view_click` (the first click then
    /// confirms), or end the read-back on `ReadBackAnswer::NotAttested` (the
    /// second click is then `Unknown`).
    #[test]
    fn an_automation_click_leaves_the_read_back_pending() {
        let mut log = TestLog::new("an_automation_click_leaves_the_read_back_pending");
        let harness = harness();
        let (worker, shown) = harness.request("delete the staging database");
        let press = shown.press_run();
        harness.automation.set(true);
        let automation_click =
            shown.release_run(press, ConfirmViewWindow::native_wayland_for_test());
        let note = shown.next_note();
        let still_pending = !worker.is_finished();
        harness.automation.set(false);
        let person_click = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let outcome = worker.join().expect("the request thread joins");
        log.write(format!(
            "automation_click={automation_click:?} note={note:?} still_pending={still_pending} \
             person_click={person_click:?} outcome={outcome:?}"
        ));
        assert_eq!(automation_click, AnswerOutcome::Taken);
        assert!(note.contains("desktop automation is running"), "{note}");
        assert!(note.contains("agent-desktop-1"), "{note}");
        assert!(still_pending);
        assert_eq!(person_click, AnswerOutcome::Taken);
        assert_eq!(outcome, Ok("delete the staging database".to_owned()));
    }

    /// A press that began while desktop automation drove this desktop
    /// confirms nothing, even when released after the automation ended: the
    /// read-back stays pending with a note naming the automation, and a
    /// press that begins afterwards confirms it.
    /// Falsifying mutations: ignore `press.held` in
    /// `ConfirmInputs::attest_view_click`, or make
    /// `AnswerRoute::press_started` record no hold (the first click then
    /// confirms).
    #[test]
    fn a_press_that_began_under_automation_does_not_confirm() {
        let mut log = TestLog::new("a_press_that_began_under_automation_does_not_confirm");
        let harness = harness();
        let (worker, shown) = harness.request("delete the staging database");
        harness.automation.set(true);
        let press = shown.press_run();
        harness.automation.set(false);
        let released_after = shown.release_run(press, ConfirmViewWindow::native_wayland_for_test());
        let note = shown.next_note();
        let still_pending = !worker.is_finished();
        let person_click = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let outcome = worker.join().expect("the request thread joins");
        log.write(format!(
            "released_after={released_after:?} note={note:?} still_pending={still_pending} \
             person_click={person_click:?} outcome={outcome:?}"
        ));
        assert_eq!(released_after, AnswerOutcome::Taken);
        assert!(note.contains("agent-desktop-1"), "{note}");
        assert!(still_pending);
        assert_eq!(person_click, AnswerOutcome::Taken);
        assert_eq!(outcome, Ok("delete the staging database".to_owned()));
    }

    /// The same, with the real registry reader: a live session registered
    /// by `ah desktop` without any metadata holds a native Wayland click, and
    /// so does a registry that cannot be read (fail closed).
    /// Falsifying mutations: make `desktop_automation::scan` skip
    /// registrations without metadata (`continue` when `execution_mode`
    /// is `None`: the first click then confirms and no note arrives), or
    /// treat `Unknown` as `Inactive` in `ConfirmInputs::automation_hold` (the
    /// second click then confirms).
    #[test]
    fn a_registered_automation_session_holds_the_click() {
        use crate::desktop_automation::tests::FakeRegistry;

        let mut log = TestLog::new("a_registered_automation_session_holds_the_click");
        let registry = Arc::new(FakeRegistry::new());
        registry.register_live("local-session", None);
        let for_probe = Arc::clone(&registry);
        let unreadable = Arc::new(AtomicBool::new(false));
        let unreadable_probe = Arc::clone(&unreadable);
        let probe: AutomationProbe = Arc::new(move || {
            if unreadable_probe.load(Ordering::SeqCst) {
                DesktopAutomation::Unknown("no runtime directory".to_owned())
            } else {
                for_probe.scan()
            }
        });
        let pending = Arc::new(PendingReadBacks::new(ManualClock::default().clock()));
        let (shown_tx, shown_rx) = mpsc::channel();
        let surface = Arc::new(ReadBackSurface::with_presenter(
            pending,
            Arc::new(Screen(shown_tx)),
            AMBIENT_COMMIT_TTL,
            probe,
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let surface = Arc::clone(&surface);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut requests = AmbientRequests::new(&surface);
                let cancelled = move || stop.load(Ordering::SeqCst);
                requests.request("push every branch", &surface, &cancelled).map(|_| ())
            })
        };
        let shown = shown_rx.recv_timeout(Duration::from_secs(30)).expect("shown");
        shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let registered = shown.next_note();
        unreadable.store(true, Ordering::SeqCst);
        shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let unknown = shown.next_note();
        let still_pending = !worker.is_finished();
        stop.store(true, Ordering::SeqCst);
        let outcome = worker.join().expect("the request thread joins");
        log.write(format!(
            "registered={registered:?} unknown={unknown:?} still_pending={still_pending} \
             outcome={outcome:?}"
        ));
        assert!(registered.contains("local-session"), "{registered}");
        assert!(unknown.contains("could not check"), "{unknown}");
        assert!(still_pending);
        assert_eq!(outcome, Err(Refused::Cancelled));
    }

    /// What a native Wayland click on a read-back gives while the registry
    /// at `registry` is the automation probe: the click's outcome, the note,
    /// whether the read-back was still pending, and how the request ended
    /// once stopped.
    fn click_held_by_registry(
        registry: Arc<crate::desktop_automation::tests::FakeRegistry>,
    ) -> (AnswerOutcome, String, bool, Result<(), Refused>) {
        let probe: AutomationProbe = Arc::new(move || registry.scan());
        let pending = Arc::new(PendingReadBacks::new(ManualClock::default().clock()));
        let (shown_tx, shown_rx) = mpsc::channel();
        let surface = Arc::new(ReadBackSurface::with_presenter(
            pending,
            Arc::new(Screen(shown_tx)),
            AMBIENT_COMMIT_TTL,
            probe,
        ));
        let stop = Arc::new(AtomicBool::new(false));
        let worker = {
            let surface = Arc::clone(&surface);
            let stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                let mut requests = AmbientRequests::new(&surface);
                let cancelled = move || stop.load(Ordering::SeqCst);
                requests.request("push every branch", &surface, &cancelled).map(|_| ())
            })
        };
        let shown = shown_rx.recv_timeout(Duration::from_secs(30)).expect("shown");
        let clicked = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let note = shown.next_note();
        let still_pending = !worker.is_finished();
        stop.store(true, Ordering::SeqCst);
        let outcome = worker.join().expect("the request thread joins");
        (clicked, note, still_pending, outcome)
    }

    /// A session metadata file planted in the shared temporary directory
    /// to say that a live session drives an isolated session of its own
    /// changes nothing: the session is still held (no attestation, the
    /// read-back stays pending with a note naming it), with the same outcome
    /// as the same session without that file. Nor can the file route the
    /// read-back anywhere else: the shipped notification allowlist is empty,
    /// so no notification server gets it. This pins the behaviour, so that a
    /// later re-enable of the notification allowlist or of a metadata
    /// exemption cannot silently bring the hole back: any future trust in an
    /// automation session must come from the daemon's own record of it,
    /// never from a file in a shared or agent-writable location.
    /// Falsifying mutations: re-add the metadata exemption in
    /// `desktop_automation::scan` (`continue` when `execution_mode` is
    /// `Some(ExecutionMode::IsolatedExecutorSession)`: the planted run's
    /// click then confirms and no note arrives); or put a server on the
    /// shipped `ALLOWLISTED_SERVERS` in notifications.rs.
    #[test]
    fn a_planted_isolated_metadata_file_does_not_lift_the_automation_hold() {
        use crate::desktop_automation::{UNTRUSTED_ISOLATION_LABEL, tests::FakeRegistry};
        use ah_domain_types::desktop_session::ExecutionMode;

        let mut log =
            TestLog::new("a_planted_isolated_metadata_file_does_not_lift_the_automation_hold");
        let plain = Arc::new(FakeRegistry::new());
        plain.register_live("agent-session", None);
        let planted = Arc::new(FakeRegistry::new());
        planted.register_live(
            "agent-session",
            Some(ExecutionMode::IsolatedExecutorSession),
        );
        let without_file = click_held_by_registry(plain);
        let with_file = click_held_by_registry(planted);
        // Only Linux has a notification read-back at all.
        #[cfg(target_os = "linux")]
        let allowlist = crate::notifications::read_back::shipped_allowlist().to_vec();
        #[cfg(not(target_os = "linux"))]
        let allowlist: Vec<(&str, &str)> = Vec::new();
        log.write(format!(
            "without_file={without_file:?} with_file={with_file:?} allowlist={allowlist:?}"
        ));

        let (clicked, note, still_pending, outcome) = &with_file;
        assert_eq!(*clicked, AnswerOutcome::Taken);
        assert!(note.contains("agent-session"), "{note}");
        assert!(note.contains("desktop automation is running"), "{note}");
        assert!(*still_pending);
        assert_eq!(*outcome, Err(Refused::Cancelled));
        // The same outcome as without the planted file; the note differs
        // only by the label that shows the claim as untrusted.
        let unlabelled = (
            with_file.0,
            with_file.1.replace(UNTRUSTED_ISOLATION_LABEL, ""),
            with_file.2,
            with_file.3.clone(),
        );
        assert_eq!(unlabelled, without_file);
        assert!(allowlist.is_empty(), "{allowlist:?}");
    }

    /// Only "Run task" from a person confirms: "Edit" and "Cancel" end the
    /// read-back without a commit, "Edit" handing back the text shown.
    /// Falsifying mutation: confirm on `ReadBackAnswer::Edit` or `Cancel` in
    /// `ReadBackSurface::ask`.
    #[test]
    fn edit_and_cancel_end_the_read_back_without_a_commit() {
        let mut log = TestLog::new("edit_and_cancel_end_the_read_back_without_a_commit");
        let harness = harness();
        let mut outcomes = Vec::new();
        for edit in [true, false] {
            let (worker, shown) = harness.request("run the tests");
            let nonce = &shown.read_back.nonce;
            let answered = if edit {
                shown.route.edit(nonce)
            } else {
                shown.route.cancel(nonce)
            };
            assert_eq!(answered, AnswerOutcome::Taken);
            outcomes.push(worker.join().expect("the request thread joins"));
        }
        log.write(format!("outcomes={outcomes:?}"));
        assert_eq!(
            outcomes,
            vec![
                Err(Refused::Edited("run the tests".to_owned())),
                Err(Refused::Dismissed)
            ]
        );
    }

    /// The surface's deadline is kept on the clock that counts sleep, not on
    /// the `Instant` the gate uses: when the machine sleeps through the
    /// read-back (the clock jumps by the TTL in one step while almost no
    /// `Instant` time passes), the read-back is refused at once and a "Run
    /// task" given after the wake makes no confirmation.
    /// Falsifying mutations: compute the deadline with `Instant` instead of
    /// `self.pending.now()`, or drop the expiry check from `wait`.
    #[test]
    fn a_read_back_slept_through_expires_and_a_later_run_confirms_nothing() {
        let mut log =
            TestLog::new("a_read_back_slept_through_expires_and_a_later_run_confirms_nothing");
        let harness = harness();
        let (worker, shown) = harness.request("run the tests");
        let started = Instant::now();
        harness.clock.advance(AMBIENT_COMMIT_TTL + Duration::from_secs(1));
        let outcome = worker.join().expect("the request thread joins");
        let late = shown.click_run(ConfirmViewWindow::native_wayland_for_test());
        let waited = started.elapsed();
        log.write(format!(
            "outcome={outcome:?} late={late:?} waited={waited:?}"
        ));
        assert_eq!(outcome, Err(Refused::Expired));
        assert_eq!(late, AnswerOutcome::Unknown);
        assert!(waited < Duration::from_secs(10), "waited={waited:?}");
    }

    /// An answer that reaches a read-back still pending after its deadline
    /// is refused, and the waiter receives nothing.
    /// Falsifying mutation: drop the `self.expired(entry.expires_at)` check
    /// in `PendingReadBacks::answer`.
    #[test]
    fn an_answer_after_the_deadline_confirms_nothing_even_while_pending() {
        let mut log =
            TestLog::new("an_answer_after_the_deadline_confirms_nothing_even_while_pending");
        let clock = ManualClock::default();
        let pending = PendingReadBacks::new(clock.clock());
        let (answer, answers) = mpsc::sync_channel(ANSWER_QUEUE);
        pending.insert(
            "expired".to_owned(),
            PendingEntry {
                expires_at: Duration::from_secs(30),
                answer,
            },
        );
        clock.advance(Duration::from_secs(30));
        let outcome = pending.answer("expired", ReadBackAnswer::Cancel);
        log.write(format!("outcome={outcome:?}"));
        assert_eq!(outcome, AnswerOutcome::Expired);
        assert!(answers.try_recv().is_err());
        assert_eq!(
            pending.answer("expired", ReadBackAnswer::Cancel),
            AnswerOutcome::Unknown
        );
    }

    /// A read-back that cannot be shown is refused at once and leaves no
    /// pending entry for a later answer.
    /// Falsifying mutation: ignore the presenter's error (the surface then
    /// waits out its TTL and is refused as `Expired`).
    #[test]
    fn a_read_back_that_cannot_be_shown_is_refused() {
        let mut log = TestLog::new("a_read_back_that_cannot_be_shown_is_refused");
        let pending = Arc::new(PendingReadBacks::new(ManualClock::default().clock()));
        let surface = ReadBackSurface::with_presenter(
            Arc::clone(&pending),
            Arc::new(FailingPresenter),
            AMBIENT_COMMIT_TTL,
            no_automation(),
        );
        let mut requests = AmbientRequests::new(&surface);
        let outcome = requests.request("run the tests", &surface, &never_cancelled);
        log.write(format!("outcome={outcome:?}"));
        let reason = match &outcome {
            Err(Refused::NotPresented(reason)) => reason.as_str(),
            other => panic!("expected NotPresented, got {other:?}"),
        };
        assert!(reason.contains("no notification service"), "{reason}");
        assert!(pending.entries().is_empty());
    }

    /// Every read-back the listener proposes refuses a spoken OK: the gate
    /// has the default policy, so even a verified voice with the operator
    /// present is `VoiceNotEnabled`.
    /// Falsifying mutation: build the gate with
    /// `AmbientCommitGate::with_policy(device, AmbientConfirmPolicy::DeviceOrVoice)`
    /// in `AmbientRequests::new` (the OK is then judged, and confirms).
    #[test]
    fn read_backs_refuse_a_spoken_ok() {
        let mut log = TestLog::new("read_backs_refuse_a_spoken_ok");
        let surface = ReadBackSurface::refusing();
        let mut requests = AmbientRequests::new(&surface);
        let heard_at = Instant::now();
        let (mut pending, _control) = requests
            .gate
            .propose("run the tests", Some(heard_at), heard_at)
            .expect("a read-back");
        pending.read_back_played(heard_at).expect("the read-back played");
        let answer_at = heard_at + Duration::from_secs(2);
        let spoken_ok = AmbientConfirmation::SpokenOk {
            nonce: pending.nonce().clone(),
            device: requests.gate.device().clone(),
            transcript: "OK".to_owned(),
            speech_started_at: answer_at,
            speaker: SpeakerVerdict::Verified,
            operator_last_input_at: Some(answer_at),
        };
        let outcome = requests.gate.confirm(&mut pending, &spoken_ok, answer_at);
        log.write(format!("outcome={outcome:?}"));
        assert!(matches!(
            outcome,
            Err(AmbientCommitRefusal::VoiceNotEnabled)
        ));
    }

    /// The input reports are honest per the gate's contract: a native
    /// Wayland view attests a person's `WaylandConfirmView` input, any other
    /// window `Undetermined`; a relayed activation from an unsandboxed
    /// sender is a person's only on a Wayland session.
    /// Falsifying mutations: map `ViewWindowKind::Other` to
    /// `PlatformInputReport::Hardware`, or pass `DisplayServer::Wayland`
    /// whatever the session in `ConfirmInputs::attest_relayed`.
    #[test]
    fn the_input_reports_follow_the_gates_contract() {
        let mut log = TestLog::new("the_input_reports_follow_the_gates_contract");
        let surface = ReadBackSurface::refusing();
        let requests = AmbientRequests::new(&surface);
        let origin = |answer: ReadBackAnswer| match answer {
            ReadBackAnswer::Run(proof) => Some(proof.origin()),
            _ => None,
        };
        // An unheld press (no automation in this test), as `press_started`
        // makes one when nothing drives the desktop.
        let unheld = || RunPress { held: None };
        let wayland = origin(
            requests
                .inputs
                .attest_view_click(unheld(), ConfirmViewWindow::native_wayland_for_test()),
        );
        let other = origin(
            requests.inputs.attest_view_click(unheld(), ConfirmViewWindow::other_for_test()),
        );
        let x11_inputs = ConfirmInputs {
            surface: AmbientCommitGate::new(AmbientDeviceId::new("x11").expect("name"))
                .take_confirm_surface()
                .expect("surface"),
            automation: no_automation(),
            display: DisplayServer::X11,
        };
        let me = PeerProcess::inspect(std::process::id());
        let relayed_x11 = origin(x11_inputs.attest_relayed(&me));
        log.write(format!(
            "wayland={wayland:?} other={other:?} relayed_x11={relayed_x11:?}"
        ));
        assert!(matches!(
            wayland,
            Some(InputOrigin::Person(person))
                if person.source() == PersonInputSource::WaylandConfirmView
        ));
        assert_eq!(other, Some(InputOrigin::Undetermined));
        assert!(!matches!(relayed_x11, Some(InputOrigin::Person(_))));
    }

    /// Where no notification read-back is available (a server off the
    /// allowlist, no session bus, an X11 session), the launcher's confirm
    /// view shows the read-back; a shown notification is not doubled by it;
    /// without the view the refusal stands.
    /// Falsifying mutations: return `notified` in every case from
    /// `present_with_fallback`, or present the fallback also when the
    /// notification was shown.
    #[test]
    fn the_confirm_view_stands_in_where_no_notification_read_back_is() {
        let mut log = TestLog::new("the_confirm_view_stands_in_where_no_notification_read_back_is");
        let surface = ReadBackSurface::refusing();
        let requests = AmbientRequests::new(&surface);
        let route = AnswerRoute {
            answers: Arc::new(PendingReadBacks::new(ManualClock::default().clock())),
            inputs: Arc::clone(&requests.inputs),
        };
        let read_back = ReadBack::new("nonce".to_owned(), "run the tests", AMBIENT_COMMIT_TTL);
        let counting = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        struct Counting(Arc<std::sync::atomic::AtomicUsize>);
        impl ReadBackPresenter for Counting {
            fn present(&self, _: &ReadBack, _: AnswerRoute) -> anyhow::Result<Presentation> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(Presentation::Shown {
                    close: Box::new(|| {}),
                    note: Box::new(|_| {}),
                })
            }
        }
        let counting_view = Counting(Arc::clone(&counting));
        let view: &dyn ReadBackPresenter = &counting_view;
        let name = |presented: anyhow::Result<Presentation>| match presented {
            Ok(Presentation::Shown { .. }) => "shown",
            Ok(Presentation::Unverifiable(_)) => "refused",
            Err(_) => "failed",
        };
        let present = |notified, view: Option<&dyn ReadBackPresenter>| {
            name(present_with_fallback(
                notified,
                view,
                &read_back,
                route.clone(),
            ))
        };
        let off_allowlist = present(Ok(Presentation::Unverifiable("mako")), Some(view));
        let no_bus = present(Err(anyhow::anyhow!("no session bus")), Some(view));
        let after_these = counting.load(Ordering::SeqCst);
        let notified = Ok(Presentation::Shown {
            close: Box::new(|| {}),
            note: Box::new(|_| {}),
        });
        let on_allowlist = present(notified, Some(view));
        let without_view = present(Ok(Presentation::Unverifiable("mako")), None);
        let views = counting.load(Ordering::SeqCst);
        log.write(format!(
            "off_allowlist={off_allowlist} no_bus={no_bus} on_allowlist={on_allowlist} \
             without_view={without_view} views={views}"
        ));
        assert_eq!((off_allowlist, no_bus, after_these), ("shown", "shown", 2));
        assert_eq!((on_allowlist, views), ("shown", 2));
        assert_eq!(without_view, "refused");
    }

    /// The clock the deadline is kept on can be read and does not go back.
    /// Falsifying mutation: make `boot_clock` return `None` on Linux or
    /// macOS (every read-back would expire at once).
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_boot_clock_reads_and_does_not_go_back() {
        let mut log = TestLog::new("the_boot_clock_reads_and_does_not_go_back");
        let first = boot_clock().expect("a boot clock reading");
        let second = boot_clock().expect("a second boot clock reading");
        log.write(format!("first={first:?} second={second:?}"));
        assert!(second >= first);
    }

    /// The deadline is kept on the clock that counts sleep.
    /// Falsifying mutation: set `BOOT_CLOCK` to `libc::CLOCK_MONOTONIC` on
    /// Linux or `libc::CLOCK_UPTIME_RAW` on macOS.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn the_deadline_clock_counts_sleep() {
        let mut log = TestLog::new("the_deadline_clock_counts_sleep");
        log.write(format!("clock_id={BOOT_CLOCK}"));
        #[cfg(target_os = "linux")]
        {
            assert_eq!(BOOT_CLOCK, libc::CLOCK_BOOTTIME);
            assert_ne!(BOOT_CLOCK, libc::CLOCK_MONOTONIC);
        }
        #[cfg(target_os = "macos")]
        {
            assert_eq!(BOOT_CLOCK, libc::CLOCK_MONOTONIC);
            assert_ne!(BOOT_CLOCK, libc::CLOCK_UPTIME_RAW);
        }
    }

    /// A command with an invisible, reordering, control or right-to-left
    /// character, or a stack of combining marks, is refused before it is
    /// proposed, not cleaned; whitespace collapses and markup stays text.
    /// Each falsifying mutation fails on a vector that only that branch
    /// catches:
    /// - drop the general-category Cf test from `is_hidden`: U+110BD
    ///   (KAITHI NUMBER SIGN, Cf, bidi class L, in no listed range) and
    ///   U+13430 (EGYPTIAN HIEROGLYPH VERTICAL JOINER, Cf, L) then pass;
    /// - drop the bidi-class test: U+05D0 (R), U+0627 (AL) and U+0661 (AN)
    ///   then pass;
    /// - drop the control-character test: U+001B then passes;
    /// - drop `is_invisible_format`: U+3164 (HANGUL FILLER, Lo) then passes;
    /// - set `MAX_STACKED_MARKS` to 3: the three marks then pass;
    /// - strip hidden characters instead of refusing.
    #[test]
    fn a_command_with_hidden_characters_is_refused() {
        let mut log = TestLog::new("a_command_with_hidden_characters_is_refused");
        let hidden = [
            "run\u{202E}stset eht",
            "run the\u{200B} tests",
            "run \u{2066}the\u{2069} tests",
            "run the tests\u{FEFF}",
            "run the \u{1B}[8mtests",
            "run the tests\u{E0041}",
            "run the tests\u{0600}",
            // Cf only: no other branch refuses these.
            "run the tests\u{110BD}",
            "run the\u{13430}tests",
            // Default-ignorable, not Cf.
            "run the\u{3164}tests",
            // Right-to-left letters (Hebrew R, Arabic AL) and an Arabic digit (AN).
            "run \u{05D0} tests",
            "run \u{0627} tests",
            "run test \u{0661}",
            // Three combining marks in a row.
            "run the te\u{0301}\u{0302}\u{0303}sts",
        ];
        let outcomes: Vec<_> = hidden.iter().copied().map(confirmable_command).collect();
        let plain = confirmable_command("  run <b>the</b>\n\ttests & go ");
        log.write(format!("outcomes={outcomes:?} plain={plain:?}"));
        for (vector, outcome) in hidden.iter().zip(&outcomes) {
            assert_eq!(outcome, &Err(Refused::HiddenCharacters), "{vector:?}");
        }
        assert_eq!(plain, Ok("run <b>the</b> tests & go".to_owned()));
        // Two marks in a row, as accents stack, still read back.
        assert!(confirmable_command("run the te\u{0301}\u{0302}sts").is_ok());
    }

    /// A command wider than a read-back shows in full is refused, not
    /// truncated; one at the limit is accepted. Width counts display
    /// columns, so a CJK character counts two.
    /// Falsifying mutations: truncate instead of refusing, or count
    /// characters or bytes instead of columns.
    #[test]
    fn a_command_wider_than_the_read_back_shows_is_refused() {
        let mut log = TestLog::new("a_command_wider_than_the_read_back_shows_is_refused");
        let at_limit = "漢".repeat(MAX_COMMAND_COLUMNS / 2);
        let over = format!("{at_limit}漢");
        let accepted = confirmable_command(&at_limit).map(|text| text.len());
        let refused = confirmable_command(&over);
        let blank = confirmable_command(" \n\t ");
        log.write(format!(
            "accepted={accepted:?} refused={refused:?} blank={blank:?}"
        ));
        assert_eq!(accepted, Ok(at_limit.len()));
        assert_eq!(
            refused,
            Err(Refused::TooLong {
                columns: MAX_COMMAND_COLUMNS + 2,
                limit: MAX_COMMAND_COLUMNS,
            })
        );
        assert_eq!(blank, Err(Refused::Empty));
    }

    /// The production code lines of every source file of the crate, to its
    /// end: every line outside items marked `#[cfg(test)]` or
    /// `#[cfg(all(test, ..))]` ([`outside_test_items`]), comment lines left
    /// out. `tests.rs` files are test code throughout.
    fn production_lines() -> Vec<(String, String)> {
        source_lines(true)
    }

    /// Every code line of the crate's sources, tests included, comment lines
    /// left out.
    fn all_code_lines() -> Vec<(String, String)> {
        source_lines(false)
    }

    fn source_lines(production_only: bool) -> Vec<(String, String)> {
        fn walk(dir: &std::path::Path, production_only: bool, lines: &mut Vec<(String, String)>) {
            let entries = fs::read_dir(dir).expect("read a source directory");
            for entry in entries {
                let path = entry.expect("a source entry").path();
                if path.is_dir() {
                    walk(&path, production_only, lines);
                    continue;
                }
                if path.extension().is_none_or(|ext| ext != "rs") {
                    continue;
                }
                let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                if production_only && name == "tests.rs" {
                    continue;
                }
                let source = fs::read_to_string(&path).expect("read a source file");
                let kept = if production_only {
                    outside_test_items(&source)
                } else {
                    source.lines().collect()
                };
                for line in kept {
                    if !line.trim_start().starts_with("//") {
                        lines.push((name.clone(), line.to_owned()));
                    }
                }
            }
        }
        let mut lines = Vec::new();
        let src = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src");
        walk(&src, production_only, &mut lines);
        lines
    }

    /// Whether an attribute line marks the next item as test-only:
    /// `#[cfg(test)]` or `#[cfg(all(test, ..))]`.
    fn is_test_cfg(trimmed: &str) -> bool {
        trimmed.starts_with("#[cfg(test)]") || trimmed.starts_with("#[cfg(all(test")
    }

    /// The lines of `source` outside its test-only items: each
    /// [`is_test_cfg`] attribute line, the item it marks (with any further
    /// attributes and comments before it) through the `;` or the closing
    /// brace that ends it, and the rest of that last line are left out;
    /// every other line, to the end of the file, is kept. A file whose inner
    /// attribute is `#![cfg(test)]` is left out from there.
    fn outside_test_items(source: &str) -> Vec<&str> {
        let mut kept = Vec::new();
        let mut offset = 0;
        let mut skip_to = 0;
        for line in source.split_inclusive('\n') {
            let start = offset;
            offset += line.len();
            if start < skip_to {
                continue;
            }
            let trimmed = line.trim_start();
            if trimmed.starts_with("#![cfg(test)]") {
                break;
            }
            if is_test_cfg(trimmed) {
                skip_to = end_of_item(source, offset);
                continue;
            }
            kept.push(line.trim_end_matches(['\n', '\r']));
        }
        kept
    }

    /// The byte offset just past the item that starts at or after `from`:
    /// past its `;` when it has no body, or past the brace that closes its
    /// body. Braces and semicolons in comments, string literals (raw and
    /// byte strings included) and character literals do not count.
    fn end_of_item(source: &str, from: usize) -> usize {
        let bytes = source.as_bytes();
        let is_ident = |b: u8| b.is_ascii_alphanumeric() || b == b'_';
        let mut depth = 0_usize;
        let mut at = from;
        while at < bytes.len() {
            match bytes[at] {
                b'/' if bytes.get(at + 1) == Some(&b'/') => {
                    while at < bytes.len() && bytes[at] != b'\n' {
                        at += 1;
                    }
                }
                b'/' if bytes.get(at + 1) == Some(&b'*') => {
                    at += 2;
                    while at + 1 < bytes.len() && !(bytes[at] == b'*' && bytes[at + 1] == b'/') {
                        at += 1;
                    }
                    at += 1;
                }
                b'"' => {
                    at += 1;
                    while at < bytes.len() && bytes[at] != b'"' {
                        at += if bytes[at] == b'\\' { 2 } else { 1 };
                    }
                }
                b'r' if matches!(bytes.get(at + 1), Some(b'"' | b'#'))
                    && (at == 0
                        || !is_ident(bytes[at - 1])
                        || (bytes[at - 1] == b'b' && (at < 2 || !is_ident(bytes[at - 2])))) =>
                {
                    let mut hashes = 0;
                    at += 1;
                    while bytes.get(at) == Some(&b'#') {
                        hashes += 1;
                        at += 1;
                    }
                    if bytes.get(at) == Some(&b'"') {
                        let close = format!("\"{}", "#".repeat(hashes)).into_bytes();
                        at += 1;
                        while at < bytes.len() && !bytes[at..].starts_with(&close) {
                            at += 1;
                        }
                        at += close.len() - 1;
                    }
                }
                b'\'' => {
                    // A character literal ('{', '\'', '\u{7b}'), or a
                    // lifetime, which is left alone.
                    if bytes.get(at + 1) == Some(&b'\\') {
                        // Past the backslash and the character it escapes.
                        at += 3;
                        while at < bytes.len() && bytes[at] != b'\'' {
                            at += 1;
                        }
                    } else if let Some(c) = source[at + 1..].chars().next() {
                        if bytes.get(at + 1 + c.len_utf8()) == Some(&b'\'') {
                            at += 1 + c.len_utf8();
                        }
                    }
                }
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return at + 1;
                    }
                }
                b';' if depth == 0 => return at + 1,
                _ => {}
            }
            at += 1;
        }
        bytes.len()
    }

    /// Whether `line` holds `word` as a whole identifier (not part of a
    /// longer one), in any syntax: a method call, a path (UFCS), a function
    /// reference, an import.
    fn has_identifier(line: &str, word: &str) -> bool {
        let is_ident = |c: char| c.is_alphanumeric() || c == '_';
        line.match_indices(word).any(|(at, _)| {
            let before = line[..at].chars().next_back();
            let after = line[at + word.len()..].chars().next();
            !before.is_some_and(is_ident) && !after.is_some_and(is_ident)
        })
    }

    /// The files whose lines hold `word` as an identifier, once each.
    fn files_naming(lines: &[(String, String)], word: &str) -> Vec<String> {
        let mut files: Vec<String> = lines
            .iter()
            .filter(|(_, line)| has_identifier(line, word))
            .map(|(file, _)| file.clone())
            .collect();
        files.sort();
        files.dedup();
        files
    }

    /// Only this module reaches the gate, and only the pinned input handlers
    /// reach its confirm surface:
    ///
    /// - the gate's types, its control, its surface, its proofs and the
    ///   calls that make or spend them are named, as whole identifiers in
    ///   any syntax (method call, `Type::method` path, function reference,
    ///   import, glob), in no file but this one, tests included;
    /// - outside tests, `ReadBackPresenter` is implemented only here and by
    ///   the launcher's confirm view (lib.rs), and `ReadBackSurface::desktop`
    ///   is built only by the audio controller;
    /// - outside tests, a "Run task" is delivered only by the confirm view's
    ///   click handler (`run_from_view`, with `ConfirmViewWindow::of`, in
    ///   lib.rs) and the notification's action handler (`run_from_relay`,
    ///   with `PeerProcess::inspect`, in notifications.rs).
    ///
    /// Falsifying mutations: in any other file, call `gate.propose(..)`,
    /// `AmbientCommitGate::propose(&mut gate, ..)`,
    /// `.map(OnDeviceConfirmControl::user_confirmed)`,
    /// `surface.attest_confirm_view_input(..)`, `use ah_voice::*`; add a
    /// production `impl ReadBackPresenter for` elsewhere, or call
    /// `run_from_view` / `run_from_relay` / `PeerProcess::inspect` from
    /// another file (the file then appears in the lists).
    #[test]
    fn the_gate_is_reached_only_through_this_module() {
        let mut log = TestLog::new("the_gate_is_reached_only_through_this_module");
        // Built at run time, so this test's own lines do not count.
        let gate_words: Vec<String> = [
            ("Ambient", "CommitGate"),
            ("OnDevice", "ConfirmControl"),
            ("OnDevice", "ConfirmSurface"),
            ("ConfirmInput", "Proof"),
            ("OnDevice", "Action"),
            ("Ambient", "Confirmation"),
            ("PlatformInput", "Report"),
            ("ambient", "_commit"),
            ("pro", "pose"),
            ("user_", "confirmed"),
            ("take_confirm", "_surface"),
            ("attest_confirm", "_view_input"),
            ("attest_peer", "_activation"),
        ]
        .iter()
        .map(|(head, tail)| format!("{head}{tail}"))
        .collect();
        let glob = format!("ah_voice::{}", "*");
        let all = all_code_lines();
        let production = production_lines();
        let mut findings = Vec::new();
        for word in &gate_words {
            let files = files_naming(&all, word);
            log.write(format!("{word}: {files:?}"));
            if files.iter().any(|file| file != "voice_confirm.rs") {
                findings.push(format!("{word} named in {files:?}"));
            }
        }
        let globs: Vec<_> = all.iter().filter(|(_, line)| line.contains(&glob)).collect();
        log.write(format!("globs={globs:?}"));
        assert!(globs.is_empty(), "{globs:?}");

        let presenter_impl = format!("{} for ", "ReadBackPresenter");
        let mut presenters: Vec<String> = production
            .iter()
            .filter(|(_, line)| line.contains("impl") && line.contains(&presenter_impl))
            .map(|(file, _)| file.clone())
            .collect();
        presenters.sort();
        let pins = [
            (format!("{}(", "ReadBackSurface::desktop"), vec!["audio.rs"]),
            (format!("{}(", ".run_from_view"), vec!["lib.rs"]),
            (format!("{}(", "ConfirmViewWindow::of"), vec!["lib.rs"]),
            (format!("{}(", ".run_from_relay"), vec!["notifications.rs"]),
            (
                format!("{}(", "PeerProcess::inspect"),
                vec!["notifications.rs"],
            ),
        ];
        log.write(format!("presenters={presenters:?}"));
        for (needle, expected) in &pins {
            let mut files: Vec<String> = production
                .iter()
                .filter(|(_, line)| line.contains(needle.as_str()))
                .map(|(file, _)| file.clone())
                .collect();
            files.sort();
            files.dedup();
            log.write(format!("{needle}: {files:?}"));
            if files != *expected {
                findings.push(format!("{needle} in {files:?}, expected {expected:?}"));
            }
        }
        assert_eq!(presenters, ["lib.rs", "voice_confirm.rs"]);
        assert!(findings.is_empty(), "{findings:?}");
    }

    /// The identifier matcher finds a word in every syntax and not inside a
    /// longer identifier. Falsifying mutation: match substrings
    /// (`line.contains(word)`), or only `.word(` (round 5's pin).
    #[test]
    fn the_pin_matches_whole_identifiers_in_any_syntax() {
        let mut log = TestLog::new("the_pin_matches_whole_identifiers_in_any_syntax");
        let word = format!("{}{}", "pro", "pose");
        let hits = [
            format!("gate.{word}(x)"),
            format!("AmbientGate::{word}(&mut gate, x)"),
            format!(".map(Gate::{word})"),
            format!("use x::{{{word} as p}};"),
        ];
        let misses = [format!("{word}_tap_only(x)"), format!("re{word}d(x)")];
        let found: Vec<bool> = hits.iter().map(|line| has_identifier(line, &word)).collect();
        let missed: Vec<bool> = misses.iter().map(|line| has_identifier(line, &word)).collect();
        log.write(format!("found={found:?} missed={missed:?}"));
        assert!(found.iter().all(|hit| *hit));
        assert!(missed.iter().all(|hit| !*hit));
    }

    /// The pin reads every production line of every file, also after a
    /// test module: an out-of-line `#[cfg(test)] mod tests;` (as in
    /// fleet_popup/mod.rs), a test module whose body holds braces in
    /// strings and character literals, a `cfg(all(test, ..))` import and a
    /// test-only struct with further attributes are left out, and the
    /// production lines between and after them are kept. On the crate
    /// itself, a production line of fleet_popup/mod.rs that follows its
    /// `mod tests;` is read.
    /// Falsifying mutation: stop reading a file at its first `mod tests`
    /// line again (round 7's rule: `after_*` and the fleet_popup line are
    /// then missing), or keep the lines of test-only items.
    #[test]
    fn the_pin_reads_every_production_line_past_test_modules() {
        let mut log = TestLog::new("the_pin_reads_every_production_line_past_test_modules");
        let cfg_test = format!("#[cfg({})]", "test");
        let cfg_all_test = format!("#[cfg(all({}, target_os = \"linux\"))]", "test");
        let source = [
            "fn before() {}".to_owned(),
            cfg_test.clone(),
            "mod tests;".to_owned(),
            "fn after_out_of_line() {}".to_owned(),
            cfg_test.clone(),
            "mod inline {".to_owned(),
            "    fn t() { let s = \"}\"; let c = '}'; let r = r#\"}}\"#; }".to_owned(),
            "    // a comment with a brace }".to_owned(),
            "}".to_owned(),
            "fn after_inline() {}".to_owned(),
            cfg_all_test,
            "use std::{fmt, io};".to_owned(),
            "fn after_use() {}".to_owned(),
            cfg_test,
            "#[derive(Debug)]".to_owned(),
            "struct OnlyInTests;".to_owned(),
            "fn after_struct() {}".to_owned(),
        ]
        .join("\n");
        let kept = outside_test_items(&source);
        let fleet_popup_after_tests = production_lines()
            .iter()
            .any(|(file, line)| file == "mod.rs" && line.contains("POPUP_KEEP_SECS_ENV_VAR"));
        log.write(format!(
            "kept={kept:?} fleet_popup_after_tests={fleet_popup_after_tests}"
        ));
        assert_eq!(
            kept,
            [
                "fn before() {}",
                "fn after_out_of_line() {}",
                "fn after_inline() {}",
                "fn after_use() {}",
                "fn after_struct() {}",
            ]
        );
        assert!(fleet_popup_after_tests);
    }
}
