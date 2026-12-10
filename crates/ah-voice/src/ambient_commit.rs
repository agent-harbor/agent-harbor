// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The commit gate for ambient voice input: a read-back, then a confirmation.
//!
//! An always-on listener hears everything said near its microphone: the user,
//! a call, a visitor, a video, a recording played back. Its input is
//! **ambient** (`specs/Voice-Apps.md` § Ambient and explicit input): anyone in
//! the room, a recording or a television can produce it. A leader phrase at
//! the start of an utterance ([`crate::strip_leader_phrase`]) only says that
//! the speech was addressed to Agent Harbor, never that the user wants it
//! done. For ambient input this module is the only way from an utterance to a
//! value that a task-creation path may accept:
//!
//! 1. [`AmbientCommitGate::propose`] turns the command text into a
//!    [`PendingAmbientCommit`] and its [`OnDeviceConfirmControl`]: the exact
//!    read-back text, a fresh random [`ReadBackNonce`] and an expiry
//!    ([`AMBIENT_COMMIT_TTL`]). It commits nothing. Whether the operator was
//!    at the device when the wake was heard decides how the read-back may be
//!    answered (`specs/Voice-Apps.md` § The desktop's always-on Manager
//!    wake): present, by a tap or by a spoken OK; otherwise by a tap only, as
//!    a proposal card.
//! 2. The listener keeps the pending item and hands the control to the
//!    confirm surface of the same device, which shows
//!    [`OnDeviceConfirmControl::read_back_text`] verbatim and in full beside a
//!    Confirm control. Where a spoken OK may answer, the listener speaks the
//!    read-back and reports the end of its playback with
//!    [`PendingAmbientCommit::read_back_played`].
//! 3. [`AmbientCommitGate::confirm`] checks one [`AmbientConfirmation`]
//!    against the pending item. It returns a [`ConfirmedAmbientCommit`] or an
//!    [`AmbientCommitRefusal`]. Two kinds of confirmation can succeed, both
//!    before expiry:
//!    - [`AmbientConfirmation::OnDevice`]: the user's action on that device's
//!      confirm surface, which only [`OnDeviceConfirmControl::user_confirmed`]
//!      makes;
//!    - [`AmbientConfirmation::SpokenOk`]: an utterance of confirm words only,
//!      heard on that device after its read-back finished playing, carrying
//!      the pending item's nonce, with the operator present at the device both
//!      when the wake was heard and when the OK was. A spoken OK never stands
//!      in for presence.
//!
//! Each read-back confirms at most once, and only the newest read-back of a
//! gate confirms: a newer proposal supersedes the older one, so one heard OK
//! never commits two. There is deliberately no `auto_submit` and no
//! go-ahead-now path here: both skip the OK, and an ambient utterance never
//! commits without one. To change the text, propose the changed text: a
//! confirmation commits exactly the text that was read back with it.
//!
//! [`ConfirmedAmbientCommit`] has private fields, no public constructor, and
//! no `Clone`, `Default` or deserialisation. A task-creation path that takes
//! it by value can therefore only be reached through a successful
//! [`AmbientCommitGate::confirm`], once per read-back. Nothing else in this
//! crate builds one.
//!
//! # What the gate relies on
//!
//! The gate checks what it is told; it cannot hear or see. It relies on its
//! callers for three things:
//!
//! - [`OnDeviceConfirmControl::user_confirmed`] is called only in the handler
//!   of the user's own action on the device's confirm surface;
//! - an [`AmbientConfirmation::SpokenOk`] reports speech that the device's
//!   microphone heard, tagged with the nonce of the read-back that was pending
//!   when it was heard, and when its speech started. The nonce binds an
//!   answer to one read-back; it does not prove that the answer is live. A
//!   recording heard during a read-back is tagged like the user's voice: the
//!   ordering, presence and tap-only checks are what refuse it;
//! - every time, and the operator's last input, is on one monotonic clock
//!   ([`Instant`]), with the presence as Notification Routing's presence
//!   tracker reports it (`specs/Notification-Routing.md` § Whereabouts).
//!
//! The gate is pure, apart from drawing each nonce from the operating
//! system's random number generator: every time is passed in, so tests drive
//! it with a fake clock.
//!
//! ```
//! use std::time::{Duration, Instant};
//! use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId};
//!
//! let desk = AmbientDeviceId::new("desk").expect("a device name");
//! let mut gate = AmbientCommitGate::new(desk);
//! let t0 = Instant::now();
//!
//! // Nobody had used the desk within the last minute when the wake was heard,
//! // so only a tap can confirm this read-back.
//! let operator_last_input_at = None;
//! let (mut pending, control) = gate
//!     .propose("fix the login test", operator_last_input_at, t0)
//!     .expect("a pending read-back");
//! assert!(!pending.accepts_spoken_ok());
//!
//! // The confirm surface shows the read-back text. Only the handler of its
//! // Confirm control turns the user's click into a confirmation.
//! assert_eq!(control.read_back_text(), "fix the login test");
//! let click = control.user_confirmed();
//! let confirmed = gate
//!     .confirm(&mut pending, &click, t0 + Duration::from_secs(4))
//!     .expect("a confirmed commit");
//! assert_eq!(confirmed.command_text(), "fix the login test");
//!
//! // Single use: the same click again is refused.
//! assert!(gate.confirm(&mut pending, &click, t0 + Duration::from_secs(5)).is_err());
//! ```

use std::fmt;
use std::time::{Duration, Instant};

/// How long a proposed ambient commit can be confirmed, counted from
/// [`AmbientCommitGate::propose`].
///
/// 30 s fits a prompt answer with room to spare, and no more:
///
/// - the read-back's first audible sample is due within 4.0 s of the end of
///   speech at p90 (`specs/Voice-Read-Back.md` § Measurements);
/// - speaking a command of 30 words takes about 10-12 s at a usual TTS rate
///   of 150-180 words a minute;
/// - a spoken answer ends after `end_silence_ms` (1.5 s) and is transcribed
///   in about 0.3 s; a click on the device takes less.
///
/// So a user who answers at once confirms within about 20 s. The window is
/// kept short because, while a read-back is pending, any audio near the
/// microphone is a candidate answer: the window is the attack surface. A
/// missed window costs a repetition, never a wrong commit. It also stays well
/// inside [`AMBIENT_PRESENCE_WINDOW`], so the operator's presence and the
/// read-back belong to the same minute.
pub const AMBIENT_COMMIT_TTL: Duration = Duration::from_secs(30);

/// How recent the operator's input on the device must be for the operator to
/// count as present: the 60 s input window of `specs/Voice-Apps.md` § The
/// desktop's always-on Manager wake ("for this decision the input window is
/// 60 s"). An input exactly this old still counts.
pub const AMBIENT_PRESENCE_WINDOW: Duration = Duration::from_secs(60);

/// How long after the reported end of a read-back's playback its sound may
/// still be heard in the room. A spoken OK must start at least this long
/// after the end.
///
/// The end of playback is reported when the output has taken the last
/// sample, but the output still has to play it: a sound card's buffer adds
/// tens of milliseconds, a Bluetooth headset or speaker typically 100-300 ms.
/// An OK that starts within that tail may be the device hearing the end of
/// its own read-back, for a read-back that ends in a confirm word. 500 ms
/// covers the usual tail with a margin. Such an OK is refused with
/// [`AmbientCommitRefusal::TooSoonAfterReadBack`], which leaves the read-back
/// pending, so a user who answers that quickly is asked again rather than
/// turned away. For an output with a longer latency, the caller reports the
/// end of playback when the output says that its last sample played.
pub const READ_BACK_TAIL_GUARD: Duration = Duration::from_millis(500);

/// The size of a [`ReadBackNonce`]: 32 bytes (256 bits) from the operating
/// system's random number generator. The gate needs at least 128 bits.
pub const READ_BACK_NONCE_BYTES: usize = 32;

// A guessable nonce would let a forged confirmation through.
const _: () = assert!(READ_BACK_NONCE_BYTES * 8 >= 128);

/// The confirm words: the default `[voice.readback] confirm_words` of
/// `specs/Voice-Read-Back.md` § Configuration. A spoken OK is an utterance
/// of these and of polite fillers only.
pub const CONFIRM_WORDS: &[&str] = &["ok", "yes", "correct", "go ahead"];

/// The polite fillers an OK may carry ("yes, please", "OK, thanks"):
/// `specs/Voice-Read-Back.md` § Answering a Read-Back.
const POLITE_FILLERS: &[&str] = &["please", "thanks", "thank you"];

/// The question marks a speech recogniser writes for a rising "OK?": the
/// ASCII one, the full-width one and the inverted one. A question is doubt,
/// and doubt never commits (`specs/Voice-Read-Back.md` § Answering a
/// Read-Back).
const QUESTION_MARKS: [char; 3] = ['?', '\u{FF1F}', '\u{BF}'];

/// Names the device whose microphone heard the wake and which presents the
/// read-back: the desktop that runs the always-on listener, for example.
///
/// The gate only compares ids: a confirmation counts only on the device that
/// its pending item was proposed for.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct AmbientDeviceId(String);

impl AmbientDeviceId {
    /// Name a device. Returns `None` for a blank name, which could match
    /// another device's blank name.
    pub fn new(id: impl Into<String>) -> Option<Self> {
        let id = id.into();
        (!id.trim().is_empty()).then_some(Self(id))
    }

    /// The device's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The secret that binds a confirmation to one read-back.
///
/// Every [`AmbientCommitGate::propose`] draws a fresh one: 256 bits from the
/// operating system's random number generator. A confirmation made for an
/// earlier read-back, or captured with one, carries another nonce and is
/// refused. The nonce does not prove that a spoken answer is live: the
/// listener tags what it hears with the nonce of the read-back pending at the
/// time, and would tag a recording heard then as well (see the [module
/// documentation](crate::ambient_commit)).
///
/// It is not meant to leave the process that holds the pending item: it has
/// no public constructor and no serialised form, and its `Debug` output is
/// redacted. Equality is checked in constant time.
#[derive(Clone)]
pub struct ReadBackNonce([u8; READ_BACK_NONCE_BYTES]);

impl ReadBackNonce {
    fn generate() -> Result<Self, getrandom::Error> {
        let mut bytes = [0_u8; READ_BACK_NONCE_BYTES];
        getrandom::fill(&mut bytes)?;
        Ok(Self(bytes))
    }
}

impl PartialEq for ReadBackNonce {
    /// Compares every byte whatever the first difference, so the time taken
    /// says nothing about how much of a guess was right.
    fn eq(&self, other: &Self) -> bool {
        let difference = self.0.iter().zip(other.0.iter()).fold(0_u8, |acc, (a, b)| acc | (a ^ b));
        std::hint::black_box(difference) == 0
    }
}

impl Eq for ReadBackNonce {}

impl fmt::Debug for ReadBackNonce {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ReadBackNonce(<redacted>)")
    }
}

/// The Confirm control of one read-back, for the confirm surface of the
/// device that heard the wake. It is the only maker of an
/// [`AmbientConfirmation::OnDevice`].
///
/// [`AmbientCommitGate::propose`] returns it beside the pending item. Hand it
/// to the confirm surface (the launcher's card, the tray menu, a hardware
/// key's handler) and keep the pending item with the listener: the listener
/// can then report what it hears, but it holds nothing that confirms in the
/// user's place. The control is not `Clone`, and the one confirmation it
/// makes uses it up:
///
/// ```compile_fail,E0599
/// # use std::time::Instant;
/// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId};
/// let mut gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").unwrap());
/// let (_pending, control) = gate.propose("fix the login test", None, Instant::now()).unwrap();
/// let copy = control.clone();
/// ```
#[derive(Debug)]
pub struct OnDeviceConfirmControl {
    read_back_text: String,
    nonce: ReadBackNonce,
    device: AmbientDeviceId,
}

impl OnDeviceConfirmControl {
    /// The read-back text to show beside the control, verbatim and in full:
    /// the text a confirmation commits. Framing such as "New task draft:"
    /// may surround it; nothing may replace or shorten it.
    pub fn read_back_text(&self) -> &str {
        &self.read_back_text
    }

    /// The device whose confirm surface must show the control: the one that
    /// heard the wake.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.device
    }

    /// The user confirmed the read-back on this device.
    ///
    /// Call it only in the handler of the user's own action on the device's
    /// confirm surface: a click or tap on the Confirm control shown with the
    /// read-back text, the tray menu's Confirm item, a hardware key. Never
    /// call it for anything heard, timed or received from another device: the
    /// gate cannot tell, and a confirmation made anywhere else confirms
    /// without the user.
    pub fn user_confirmed(self) -> AmbientConfirmation {
        AmbientConfirmation::OnDevice(OnDeviceAction {
            nonce: self.nonce,
            device: self.device,
        })
    }
}

/// The user's action on the device's confirm surface, as
/// [`OnDeviceConfirmControl::user_confirmed`] reports it.
///
/// It has no public constructor, so nothing else makes one:
///
/// ```compile_fail,E0451
/// use std::time::Instant;
/// use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId, OnDeviceAction};
/// let desk = AmbientDeviceId::new("desk").unwrap();
/// let mut gate = AmbientCommitGate::new(desk.clone());
/// let (pending, _control) = gate.propose("fix the login test", None, Instant::now()).unwrap();
/// let forged = OnDeviceAction { nonce: pending.nonce().clone(), device: desk };
/// ```
#[derive(Debug, Clone)]
pub struct OnDeviceAction {
    nonce: ReadBackNonce,
    device: AmbientDeviceId,
}

/// An answer to a pending read-back, as the confirm surface or the listener
/// reports it to [`AmbientCommitGate::confirm`].
#[derive(Debug, Clone)]
pub enum AmbientConfirmation {
    /// The user's action on the confirm surface of the device that presented
    /// the read-back. Only [`OnDeviceConfirmControl::user_confirmed`] makes
    /// one. Nothing heard is one.
    OnDevice(OnDeviceAction),
    /// A spoken answer to the read-back, as the always-on listener heard it.
    ///
    /// Build one only from speech the device's microphone captured while a
    /// read-back was pending, tagged with that read-back's nonce. It counts
    /// only for a read-back that accepts a spoken OK
    /// ([`PendingAmbientCommit::accepts_spoken_ok`]) and that was spoken in
    /// full, its playback reported with
    /// [`PendingAmbientCommit::read_back_played`]. Where a read-back is only
    /// shown and not spoken (`spoken = "auto"` of `specs/Voice-Read-Back.md`
    /// with a screen present), report no playback, and route no spoken
    /// answer to it: only a tap confirms it.
    SpokenOk {
        /// The nonce of the read-back that was pending when the answer was
        /// heard.
        nonce: ReadBackNonce,
        /// The device whose microphone heard the answer.
        device: AmbientDeviceId,
        /// The answer's transcript. Only confirm words ([`CONFIRM_WORDS`])
        /// and polite fillers make an OK: see [`is_confirm_utterance`].
        transcript: String,
        /// When the answer's speech started, on the gate's clock.
        speech_started_at: Instant,
        /// The operator's last keyboard or pointer input on this device when
        /// the answer was heard, as the presence tracker reports it. `None`
        /// when the OS session is locked, when the tracker shows the operator
        /// at the screen on another device, or when no tracker is available.
        operator_last_input_at: Option<Instant>,
    },
}

impl AmbientConfirmation {
    fn nonce(&self) -> &ReadBackNonce {
        match self {
            Self::OnDevice(action) => &action.nonce,
            Self::SpokenOk { nonce, .. } => nonce,
        }
    }

    fn device(&self) -> &AmbientDeviceId {
        match self {
            Self::OnDevice(action) => &action.device,
            Self::SpokenOk { device, .. } => device,
        }
    }
}

/// Which kind of confirmation confirmed an ambient commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmbientConfirmationKind {
    /// [`AmbientConfirmation::OnDevice`].
    OnDevice,
    /// [`AmbientConfirmation::SpokenOk`].
    SpokenOk,
}

/// Why [`AmbientCommitGate::propose`] proposed nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AmbientProposeError {
    /// The command text is empty or only whitespace.
    #[error("there is no command to read back")]
    EmptyCommand,
    /// The operating system's random number generator failed, so no nonce
    /// could be drawn.
    #[error("the operating system's random number generator failed: {0}")]
    Entropy(getrandom::Error),
    /// `now` is so late that the expiry is past the end of the clock.
    #[error("the read-back's expiry is past the end of the clock")]
    ClockOverflow,
}

/// Why [`PendingAmbientCommit::read_back_played`] recorded nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ReadBackPlaybackError {
    /// The read-back's playback was already recorded. Propose the command
    /// again to read it back again.
    #[error("the read-back's playback was already recorded")]
    AlreadyRecorded,
    /// The playback ended before the read-back was proposed.
    #[error("a read-back cannot finish playing before it was proposed")]
    BeforeProposal,
    /// The read-back was already confirmed or closed.
    #[error("the read-back is no longer pending")]
    NoLongerPending,
}

/// Why [`AmbientCommitGate::confirm`] committed nothing.
///
/// [`Expired`](Self::Expired), [`Superseded`](Self::Superseded) and
/// [`PrecedesReadBack`](Self::PrecedesReadBack) also close the read-back; the
/// other refusals leave it pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AmbientCommitRefusal {
    /// The read-back already confirmed once, or was closed: it expired, a
    /// newer read-back superseded it, or an OK was heard before it finished
    /// playing. It never confirms again.
    #[error("the read-back is no longer pending; nothing was committed")]
    NoLongerPending,
    /// The read-back's window ([`AMBIENT_COMMIT_TTL`]) has passed. Closes the
    /// read-back.
    #[error("the read-back expired before it was confirmed")]
    Expired,
    /// The gate has proposed a newer read-back since this one. Only the
    /// newest read-back confirms, so one heard OK never commits two. Closes
    /// the read-back.
    #[error("a newer read-back superseded this one")]
    Superseded,
    /// The confirmation carries another read-back's nonce: it was made for a
    /// different read-back.
    #[error("the confirmation is not for this read-back")]
    WrongNonce,
    /// The confirmation, the read-back and the gate do not all belong to the
    /// device that heard the wake.
    #[error("the confirmation came from another device than the read-back's")]
    OtherDevice,
    /// The operator was not present at the device when the wake was heard,
    /// so the read-back is a proposal card that only a tap confirms
    /// (`specs/Voice-Apps.md` § Authority levels and escalation).
    #[error("only a tap on the device confirms this read-back")]
    TapOnly,
    /// The spoken answer is not an OK: it has words other than confirm words
    /// and polite fillers ("OK, and add a test", "yeah"), or it is a question
    /// ("OK?"). It may be a correction or a cancel; it is never an OK.
    #[error("the spoken answer is not an OK")]
    NotAnOk,
    /// The spoken OK started before the read-back finished playing, or no
    /// playback of the read-back was reported. An OK already in the air
    /// before the read-back ended is how a recording answers, so this closes
    /// the read-back.
    #[error("the OK was heard before the read-back finished playing")]
    PrecedesReadBack,
    /// The spoken OK started less than [`READ_BACK_TAIL_GUARD`] after the
    /// read-back's playback ended, while the read-back may still have been
    /// heard: it may be the device hearing itself. The read-back stays
    /// pending; ask for the OK again.
    #[error("the OK started while the end of the read-back could still be heard")]
    TooSoonAfterReadBack,
    /// The operator had not used this device within
    /// [`AMBIENT_PRESENCE_WINDOW`] when the spoken OK was heard. A spoken OK
    /// never stands in for presence; a tap on the device still confirms.
    #[error(
        "the operator is not present at the device, and a spoken OK never stands in for presence"
    )]
    OperatorNotPresent,
    /// A time does not fit the gate's clock: `now` is before the proposal, or
    /// the OK's start or the operator's last input is after `now`. The
    /// caller mixed clocks.
    #[error("a time in the confirmation does not fit the gate's clock")]
    InconsistentClock,
}

/// The state of a pending item: open until it confirms once or closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingState {
    Open,
    Confirmed,
    Closed,
}

/// A proposed ambient commit, waiting for its confirmation: the read-back
/// text, its nonce, its expiry and how it may be answered.
///
/// It is not `Clone`, so its single use cannot be sidestepped by confirming
/// a copy:
///
/// ```compile_fail,E0599
/// # use std::time::Instant;
/// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId};
/// let mut gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").unwrap());
/// let (pending, _control) = gate.propose("fix the login test", None, Instant::now()).unwrap();
/// let copy = pending.clone();
/// ```
#[derive(Debug)]
pub struct PendingAmbientCommit {
    read_back_text: String,
    nonce: ReadBackNonce,
    device: AmbientDeviceId,
    proposed_at: Instant,
    expires_at: Instant,
    accepts_spoken_ok: bool,
    read_back_finished_at: Option<Instant>,
    state: PendingState,
}

impl PendingAmbientCommit {
    /// The exact text to read back: the text a confirmation commits. It is
    /// also [`OnDeviceConfirmControl::read_back_text`].
    pub fn read_back_text(&self) -> &str {
        &self.read_back_text
    }

    /// The nonce that the listener tags a spoken answer to this read-back
    /// with, while it is pending.
    pub fn nonce(&self) -> &ReadBackNonce {
        &self.nonce
    }

    /// The device that heard the wake and presents the read-back.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.device
    }

    /// When the read-back was proposed.
    pub fn proposed_at(&self) -> Instant {
        self.proposed_at
    }

    /// The first instant at which the read-back no longer confirms:
    /// [`proposed_at`](Self::proposed_at) plus [`AMBIENT_COMMIT_TTL`].
    pub fn expires_at(&self) -> Instant {
        self.expires_at
    }

    /// Whether a spoken OK may answer this read-back: the operator was
    /// present at the device when the wake was heard. Otherwise the
    /// read-back is a proposal card, and only a tap confirms it.
    pub fn accepts_spoken_ok(&self) -> bool {
        self.accepts_spoken_ok
    }

    /// When the read-back finished playing, once reported.
    pub fn read_back_finished_at(&self) -> Option<Instant> {
        self.read_back_finished_at
    }

    /// Whether a confirmation at `now` could still be accepted, as far as
    /// this item knows: it has neither confirmed nor closed, and has not
    /// expired. A newer proposal on its gate supersedes it all the same.
    pub fn is_pending(&self, now: Instant) -> bool {
        self.state == PendingState::Open && now < self.expires_at
    }

    /// Record that the spoken read-back finished playing at `finished_at`, on
    /// the gate's clock. A spoken OK counts only if its speech started at
    /// least [`READ_BACK_TAIL_GUARD`] after this instant.
    ///
    /// Report the end of a complete playback only; an interrupted one has
    /// not finished. A read-back plays once: to play it again, propose the
    /// command again, which also draws a new nonce.
    pub fn read_back_played(&mut self, finished_at: Instant) -> Result<(), ReadBackPlaybackError> {
        if self.state != PendingState::Open {
            return Err(ReadBackPlaybackError::NoLongerPending);
        }
        if self.read_back_finished_at.is_some() {
            return Err(ReadBackPlaybackError::AlreadyRecorded);
        }
        if finished_at < self.proposed_at {
            return Err(ReadBackPlaybackError::BeforeProposal);
        }
        self.read_back_finished_at = Some(finished_at);
        Ok(())
    }
}

/// A confirmed ambient commit: the only value a task-creation path may
/// accept for ambient voice input.
///
/// Only a successful [`AmbientCommitGate::confirm`] makes one, once per
/// read-back. Its fields are private, and it has no public constructor and no
/// `Clone`, `Default` or deserialisation, so code outside this module cannot
/// make or copy one:
///
/// ```compile_fail,E0451
/// use std::time::Instant;
/// use ah_voice::ambient_commit::{
///     AmbientConfirmationKind, AmbientDeviceId, ConfirmedAmbientCommit,
/// };
/// let forged = ConfirmedAmbientCommit {
///     command_text: "push the release to production".to_owned(),
///     device: AmbientDeviceId::new("desk").unwrap(),
///     confirmed_by: AmbientConfirmationKind::OnDevice,
///     confirmed_at: Instant::now(),
/// };
/// ```
///
/// ```compile_fail,E0599
/// # use std::time::Instant;
/// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId};
/// let mut gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").unwrap());
/// let now = Instant::now();
/// let (mut pending, control) = gate.propose("fix the login test", None, now).unwrap();
/// let confirmed = gate.confirm(&mut pending, &control.user_confirmed(), now).unwrap();
/// let copy = confirmed.clone();
/// ```
#[derive(Debug)]
#[must_use = "a confirmed ambient commit does nothing until a task-creation path consumes it"]
pub struct ConfirmedAmbientCommit {
    command_text: String,
    device: AmbientDeviceId,
    confirmed_by: AmbientConfirmationKind,
    confirmed_at: Instant,
}

impl ConfirmedAmbientCommit {
    /// The confirmed text: exactly the read-back text that was confirmed.
    pub fn command_text(&self) -> &str {
        &self.command_text
    }

    /// Consume the confirmed commit for its text, as the task-creation path
    /// does.
    pub fn into_command_text(self) -> String {
        self.command_text
    }

    /// The device that heard the wake and the confirmation.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.device
    }

    /// Which kind of confirmation confirmed it.
    pub fn confirmed_by(&self) -> AmbientConfirmationKind {
        self.confirmed_by
    }

    /// When it was confirmed, on the gate's clock.
    pub fn confirmed_at(&self) -> Instant {
        self.confirmed_at
    }
}

/// The commit gate for the ambient voice input of one device.
///
/// Keep one gate per device for as long as its listener runs: a read-back
/// confirms only through the gate that proposed it, and only while it is
/// that gate's newest. The gate is not `Clone` for that reason. See the
/// [module documentation](crate::ambient_commit) for the flow.
#[derive(Debug)]
pub struct AmbientCommitGate {
    device: AmbientDeviceId,
    /// The nonce of the newest read-back this gate proposed: the only one
    /// that may still confirm.
    newest: Option<ReadBackNonce>,
}

impl AmbientCommitGate {
    /// A gate for the ambient input heard by `device`.
    pub fn new(device: AmbientDeviceId) -> Self {
        Self {
            device,
            newest: None,
        }
    }

    /// The device whose ambient input this gate confirms.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.device
    }

    /// Propose `command_text`, the command an ambient utterance asked for
    /// (after its leader phrase), heard at `now`.
    ///
    /// `operator_last_input_at` is the operator's last keyboard or pointer
    /// input on this device when the wake was heard, as the presence tracker
    /// reports it: `None` when the OS session is locked, when the tracker
    /// shows the operator at the screen on another device, or when no
    /// tracker is available. With an input within [`AMBIENT_PRESENCE_WINDOW`]
    /// the read-back may be answered by a spoken OK as well as by a tap;
    /// otherwise only by a tap. An input time later than `now` counts as
    /// absence.
    ///
    /// Returns the pending read-back, for the listener, and its Confirm
    /// control, for the device's confirm surface. The read-back supersedes
    /// any earlier one of this gate. Commits nothing.
    pub fn propose(
        &mut self,
        command_text: &str,
        operator_last_input_at: Option<Instant>,
        now: Instant,
    ) -> Result<(PendingAmbientCommit, OnDeviceConfirmControl), AmbientProposeError> {
        if command_text.trim().is_empty() {
            return Err(AmbientProposeError::EmptyCommand);
        }
        let expires_at =
            now.checked_add(AMBIENT_COMMIT_TTL).ok_or(AmbientProposeError::ClockOverflow)?;
        let nonce = ReadBackNonce::generate().map_err(AmbientProposeError::Entropy)?;

        // Presence at the wake decides how the read-back may be answered
        // (Voice-Apps.md § The desktop's always-on Manager wake).
        let accepts_spoken_ok = operator_at_device(operator_last_input_at, now);

        self.newest = Some(nonce.clone());
        let control = OnDeviceConfirmControl {
            read_back_text: command_text.to_owned(),
            nonce: nonce.clone(),
            device: self.device.clone(),
        };
        let pending = PendingAmbientCommit {
            read_back_text: command_text.to_owned(),
            nonce,
            device: self.device.clone(),
            proposed_at: now,
            expires_at,
            accepts_spoken_ok,
            read_back_finished_at: None,
            state: PendingState::Open,
        };
        Ok((pending, control))
    }

    /// Check `confirmation` against `pending` at `now`.
    ///
    /// Returns the confirmed commit, the only value a task-creation path may
    /// accept, when every check passes. The pending item then confirms
    /// nothing more. Otherwise it returns why it refused; the refusals that
    /// close the read-back are listed on [`AmbientCommitRefusal`].
    pub fn confirm(
        &self,
        pending: &mut PendingAmbientCommit,
        confirmation: &AmbientConfirmation,
        now: Instant,
    ) -> Result<ConfirmedAmbientCommit, AmbientCommitRefusal> {
        // Single use: once confirmed or closed, a read-back stays that way.
        if pending.state != PendingState::Open {
            return Err(AmbientCommitRefusal::NoLongerPending);
        }

        // Nothing confirms a read-back before it was proposed.
        if now < pending.proposed_at {
            return Err(AmbientCommitRefusal::InconsistentClock);
        }

        // Expiry: nothing confirms a read-back once its window has passed,
        // and the window does not reopen.
        if now >= pending.expires_at {
            pending.state = PendingState::Closed;
            return Err(AmbientCommitRefusal::Expired);
        }

        // The device that heard the wake: this gate's.
        if pending.device != self.device {
            return Err(AmbientCommitRefusal::OtherDevice);
        }

        // Newest only: one heard OK never commits two read-backs.
        if self.newest.as_ref() != Some(&pending.nonce) {
            pending.state = PendingState::Closed;
            return Err(AmbientCommitRefusal::Superseded);
        }

        // Binding: the confirmation must carry this read-back's nonce. A
        // confirmation made for another read-back carries another.
        if *confirmation.nonce() != pending.nonce {
            return Err(AmbientCommitRefusal::WrongNonce);
        }

        // Same device: the confirmation too comes from the device that heard
        // the wake.
        if *confirmation.device() != pending.device {
            return Err(AmbientCommitRefusal::OtherDevice);
        }

        let confirmed_by = match confirmation {
            AmbientConfirmation::OnDevice(_) => AmbientConfirmationKind::OnDevice,
            AmbientConfirmation::SpokenOk {
                transcript,
                speech_started_at,
                operator_last_input_at,
                ..
            } => {
                // A wake heard without the operator at the device became a
                // proposal card: only a tap escalates it.
                if !pending.accepts_spoken_ok {
                    return Err(AmbientCommitRefusal::TapOnly);
                }

                // Only confirm words and polite fillers make an OK.
                if !is_confirm_utterance(transcript) {
                    return Err(AmbientCommitRefusal::NotAnOk);
                }

                if *speech_started_at > now
                    || operator_last_input_at.is_some_and(|input_at| input_at > now)
                {
                    return Err(AmbientCommitRefusal::InconsistentClock);
                }

                // Ordering: the OK must start after the read-back finished
                // playing, and once its tail can no longer be heard. A
                // recording's OK, and the device hearing its own read-back,
                // start earlier.
                let heard_after = pending
                    .read_back_finished_at
                    .and_then(|finished_at| speech_started_at.checked_duration_since(finished_at));
                let Some(heard_after) = heard_after else {
                    pending.state = PendingState::Closed;
                    return Err(AmbientCommitRefusal::PrecedesReadBack);
                };
                if heard_after < READ_BACK_TAIL_GUARD {
                    return Err(AmbientCommitRefusal::TooSoonAfterReadBack);
                }

                // Presence when the OK was heard: a spoken OK never stands
                // in for the operator at the device.
                if !operator_at_device(*operator_last_input_at, now) {
                    return Err(AmbientCommitRefusal::OperatorNotPresent);
                }

                AmbientConfirmationKind::SpokenOk
            }
        };

        // Consume: this read-back confirms nothing more.
        pending.state = PendingState::Confirmed;
        Ok(ConfirmedAmbientCommit {
            command_text: pending.read_back_text.clone(),
            device: pending.device.clone(),
            confirmed_by,
            confirmed_at: now,
        })
    }
}

/// Whether the operator counts as present at the device at `now`: their last
/// input on it is at most [`AMBIENT_PRESENCE_WINDOW`] old. No input, or an
/// input time later than `now`, is not presence.
fn operator_at_device(operator_last_input_at: Option<Instant>, now: Instant) -> bool {
    operator_last_input_at
        .and_then(|input_at| now.checked_duration_since(input_at))
        .is_some_and(|idle| idle <= AMBIENT_PRESENCE_WINDOW)
}

/// Whether `transcript` is an OK: one or more confirm words
/// ([`CONFIRM_WORDS`]) and nothing else but polite fillers ("please",
/// "thanks", "thank you"), as `specs/Voice-Read-Back.md` § Answering a
/// Read-Back defines it.
///
/// Words compare case-insensitively with punctuation ignored, and "okay" is
/// read as "ok", the spelling speech recognisers usually write. Anything else
/// makes the utterance something other than an OK: "OK, and add a test" (an
/// addition), "yeah" (not a confirm word), "thanks" (no confirm word). A
/// question ("OK?") is doubt, and doubt never commits.
pub fn is_confirm_utterance(transcript: &str) -> bool {
    if transcript.chars().any(|ch| QUESTION_MARKS.contains(&ch)) {
        return false;
    }
    let words: Vec<String> = transcript
        .split(|ch: char| !(ch.is_alphanumeric() || ch == '\''))
        .filter(|word| !word.is_empty())
        .map(|word| match word.to_lowercase().as_str() {
            "okay" => "ok".to_owned(),
            other => other.to_owned(),
        })
        .collect();
    let mut rest = words.as_slice();
    let mut has_confirm_word = false;
    while !rest.is_empty() {
        if let Some(matched) = leading_phrase_len(rest, CONFIRM_WORDS) {
            has_confirm_word = true;
            rest = &rest[matched..];
        } else if let Some(matched) = leading_phrase_len(rest, POLITE_FILLERS) {
            rest = &rest[matched..];
        } else {
            return false;
        }
    }
    has_confirm_word
}

/// The number of words of the longest phrase in `phrases` that `words`
/// starts with.
fn leading_phrase_len(words: &[String], phrases: &[&str]) -> Option<usize> {
    phrases
        .iter()
        .filter_map(|phrase| {
            let phrase_words: Vec<&str> = phrase.split_whitespace().collect();
            let matches = words.len() >= phrase_words.len()
                && words.iter().zip(&phrase_words).all(|(word, want)| word == want);
            matches.then_some(phrase_words.len())
        })
        .max()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{File, create_dir_all};
    use std::io::Write;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn test_log(test_name: &str) -> (std::path::PathBuf, File) {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-ambient-commit");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        (path, file)
    }

    /// A nonce must be unguessable, not merely unique: a counter or a clock
    /// would pass a uniqueness check. Two independent uniform nonces share a
    /// byte position with probability 1/256 each, so eight shared positions
    /// out of 32 (or eight zero bytes in one nonce) come up with probability
    /// below 1e-12 per check.
    #[test]
    fn ambient_commit_nonces_differ_in_almost_every_byte() {
        let (path, mut log) = test_log("ambient_commit_nonces_differ_in_almost_every_byte");
        let nonces: Vec<ReadBackNonce> =
            (0..16).map(|_| ReadBackNonce::generate().expect("entropy")).collect();
        for (index, pair) in nonces.windows(2).enumerate() {
            let shared = pair[0].0.iter().zip(pair[1].0.iter()).filter(|(a, b)| a == b).count();
            writeln!(log, "pair {index}: {shared} shared byte positions").expect("write test log");
            assert!(
                shared < 8,
                "consecutive nonces share {shared} of {READ_BACK_NONCE_BYTES} byte positions; log={}",
                path.display()
            );
        }
        for (index, nonce) in nonces.iter().enumerate() {
            let zeros = nonce.0.iter().filter(|byte| **byte == 0).count();
            writeln!(log, "nonce {index}: {zeros} zero bytes").expect("write test log");
            assert!(
                zeros < 8,
                "nonce {index} has {zeros} zero bytes of {READ_BACK_NONCE_BYTES}; log={}",
                path.display()
            );
        }
    }
}
