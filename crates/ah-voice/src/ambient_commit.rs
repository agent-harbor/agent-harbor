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
//! done, and voice input is committed only after the user confirms its
//! read-back (`specs/Voice-Read-Back.md`). For ambient input this module is the
//! only way from an utterance to a value that a task-creation path may accept:
//!
//! 1. [`AmbientCommitGate::propose`] turns the command text into a
//!    [`PendingAmbientCommit`]: the exact read-back text, a fresh random
//!    [`ReadBackNonce`] and an expiry ([`AMBIENT_COMMIT_TTL`]). It commits
//!    nothing.
//! 2. The caller presents the read-back on the device that heard the wake: it
//!    shows [`PendingAmbientCommit::read_back_text`], verbatim and in full,
//!    beside an on-device Confirm control. To offer the spoken path too, it
//!    speaks the read-back and reports the end of playback with
//!    [`PendingAmbientCommit::read_back_played`].
//! 3. [`AmbientCommitGate::confirm`] checks one [`AmbientConfirmation`]
//!    against the pending item. It returns a [`ConfirmedAmbientCommit`] or an
//!    [`AmbientCommitRefusal`]. Two kinds of confirmation can succeed:
//!    - [`AmbientConfirmation::OnDevice`]: a deliberate UI or physical action
//!      on that device, carrying the pending item's nonce, before expiry;
//!    - [`AmbientConfirmation::SpokenOk`]: an utterance of confirm words only,
//!      heard on that device after the read-back finished playing, carrying
//!      the pending item's nonce, before expiry, while the operator is present
//!      at the device. A spoken OK never stands in for presence
//!      (`specs/Voice-Apps.md` § The desktop's always-on Manager wake).
//!
//! Each pending item confirms at most once. There is deliberately no
//! `auto_submit` and no go-ahead-now path here: both skip the OK, and an
//! ambient utterance never commits without one. To change the text, propose
//! the changed text: a confirmation commits exactly the text that was read
//! back with it.
//!
//! [`ConfirmedAmbientCommit`] has private fields, no public constructor, and
//! no `Clone`, `Default` or deserialisation. A task-creation path that takes
//! it by value can therefore only be reached through a successful
//! [`AmbientCommitGate::confirm`], once per read-back. Nothing else in this
//! crate builds one.
//!
//! The gate is pure, apart from drawing each nonce from the operating
//! system's random number generator. Every time is passed in: `now`, and the
//! timestamps a confirmation carries, all on one monotonic clock
//! ([`Instant`]). Tests drive it with a fake clock.
//!
//! ```
//! use std::time::{Duration, Instant};
//! use ah_voice::ambient_commit::{AmbientCommitGate, AmbientConfirmation, AmbientDeviceId};
//!
//! let desk = AmbientDeviceId::new("desk").expect("a device name");
//! let gate = AmbientCommitGate::new(desk.clone());
//! let t0 = Instant::now();
//! let mut pending = gate.propose("fix the login test", t0).expect("a pending read-back");
//!
//! // The confirm surface shows `pending.read_back_text()`; a click on its
//! // Confirm control carries the nonce it was shown with.
//! let click = AmbientConfirmation::OnDevice { nonce: pending.nonce().clone(), device: desk };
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

/// How recent the operator's input on the device must be for a spoken OK to
/// count: the 60 s input window of `specs/Voice-Apps.md` § The desktop's
/// always-on Manager wake ("for this decision the input window is 60 s").
pub const AMBIENT_PRESENCE_WINDOW: Duration = Duration::from_secs(60);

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
/// operating system's random number generator. A recording, or a
/// confirmation captured for an earlier read-back, cannot carry the nonce of
/// a live one. The confirm surface and the listener copy it from
/// [`PendingAmbientCommit::nonce`] into the confirmations they report.
///
/// It is not meant to leave the process that holds the pending item: it has
/// no serialised form, and its `Debug` output is redacted. Equality is
/// checked in constant time.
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

/// An answer to a pending read-back, as the confirm surface or the listener
/// reports it to [`AmbientCommitGate::confirm`].
#[derive(Debug, Clone)]
pub enum AmbientConfirmation {
    /// A deliberate UI or physical action on the device that presented the
    /// read-back: the Confirm control shown beside the read-back text, a tray
    /// menu item, a hardware key. Nothing heard is one.
    ///
    /// Build one only in the handler of that action. The gate cannot see
    /// where a confirmation came from: one built anywhere else confirms
    /// without the user.
    OnDevice {
        /// The nonce of the read-back that the control was shown with.
        nonce: ReadBackNonce,
        /// The device the action was taken on.
        device: AmbientDeviceId,
    },
    /// A spoken answer to the read-back, as the always-on listener heard it.
    ///
    /// Build one only from speech the listener captured while this read-back
    /// was pending, and only for a read-back that was spoken and whose
    /// playback was reported with [`PendingAmbientCommit::read_back_played`]:
    /// an OK that started before that is refused and closes the read-back.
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
        /// The operator's last keyboard or pointer input on this device, as
        /// the presence tracker reports it (`specs/Notification-Routing.md`
        /// § Whereabouts). `None` when the OS session is locked, when the
        /// tracker shows the operator at the screen on another device, or
        /// when no tracker is available.
        operator_last_input_at: Option<Instant>,
    },
}

impl AmbientConfirmation {
    fn nonce(&self) -> &ReadBackNonce {
        match self {
            Self::OnDevice { nonce, .. } | Self::SpokenOk { nonce, .. } => nonce,
        }
    }

    fn device(&self) -> &AmbientDeviceId {
        match self {
            Self::OnDevice { device, .. } | Self::SpokenOk { device, .. } => device,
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
/// [`Expired`](Self::Expired) and [`PrecedesReadBack`](Self::PrecedesReadBack)
/// also close the read-back; the other refusals leave it pending.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AmbientCommitRefusal {
    /// The read-back already confirmed once, expired, or was closed by an OK
    /// heard before it finished playing. It never confirms again.
    #[error("the read-back is no longer pending; nothing was committed")]
    NoLongerPending,
    /// The read-back's window ([`AMBIENT_COMMIT_TTL`]) has passed. Closes the
    /// read-back.
    #[error("the read-back expired before it was confirmed")]
    Expired,
    /// The confirmation carries another read-back's nonce: it was made for a
    /// different read-back, or recorded with one.
    #[error("the confirmation is not for this read-back")]
    WrongNonce,
    /// The confirmation came from a device other than the one that heard the
    /// wake and presented the read-back.
    #[error("the confirmation came from another device than the read-back's")]
    OtherDevice,
    /// The spoken answer has words other than confirm words and polite
    /// fillers ("OK, and add a test", "yeah"). It may be a correction or a
    /// cancel; it is never an OK.
    #[error("the spoken answer is not an OK")]
    NotAnOk,
    /// The spoken OK started before the read-back finished playing, or no
    /// read-back playback was reported. An OK already in the air before the
    /// read-back ended is how a recording answers, so this closes the
    /// read-back.
    #[error("the OK was heard before the read-back finished playing")]
    PrecedesReadBack,
    /// The OK's start time is later than `now`: the caller mixed clocks.
    #[error("the OK's start time is later than the gate's clock")]
    InconsistentClock,
    /// The operator has not used this device within
    /// [`AMBIENT_PRESENCE_WINDOW`]. A spoken OK never stands in for presence;
    /// a confirmation on the device still can confirm.
    #[error(
        "the operator is not present at the device, and a spoken OK never stands in for presence"
    )]
    OperatorNotPresent,
}

/// The state of a pending item: open until it confirms once or closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PendingState {
    Open,
    Confirmed,
    Closed,
}

/// A proposed ambient commit, waiting for its confirmation: the read-back
/// text, its nonce and its expiry.
///
/// It is not `Clone`, so its single use cannot be sidestepped by confirming
/// a copy:
///
/// ```compile_fail,E0599
/// # use std::time::Instant;
/// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId};
/// let gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").unwrap());
/// let pending = gate.propose("fix the login test", Instant::now()).unwrap();
/// let copy = pending.clone();
/// ```
#[derive(Debug)]
pub struct PendingAmbientCommit {
    read_back_text: String,
    nonce: ReadBackNonce,
    device: AmbientDeviceId,
    proposed_at: Instant,
    expires_at: Instant,
    read_back_finished_at: Option<Instant>,
    state: PendingState,
}

impl PendingAmbientCommit {
    /// The exact text to read back: shown verbatim and in full beside the
    /// confirm control, and spoken for the spoken path. A confirmation
    /// commits exactly this text. Framing such as "New task draft:" may
    /// surround it; nothing may replace or shorten it.
    pub fn read_back_text(&self) -> &str {
        &self.read_back_text
    }

    /// The nonce a confirmation of this read-back must carry.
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

    /// When the read-back finished playing, once reported.
    pub fn read_back_finished_at(&self) -> Option<Instant> {
        self.read_back_finished_at
    }

    /// Whether a confirmation at `now` could still be accepted: the
    /// read-back has neither confirmed nor closed, and has not expired.
    pub fn is_pending(&self, now: Instant) -> bool {
        self.state == PendingState::Open && now < self.expires_at
    }

    /// Record that the spoken read-back finished playing at `finished_at`, on
    /// the gate's clock. A spoken OK counts only if its speech started at or
    /// after this instant.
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
/// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientConfirmation, AmbientDeviceId};
/// let desk = AmbientDeviceId::new("desk").unwrap();
/// let gate = AmbientCommitGate::new(desk.clone());
/// let now = Instant::now();
/// let mut pending = gate.propose("fix the login test", now).unwrap();
/// let click = AmbientConfirmation::OnDevice { nonce: pending.nonce().clone(), device: desk };
/// let confirmed = gate.confirm(&mut pending, &click, now).unwrap();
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
/// See the [module documentation](crate::ambient_commit) for the flow.
#[derive(Debug, Clone)]
pub struct AmbientCommitGate {
    device: AmbientDeviceId,
}

impl AmbientCommitGate {
    /// A gate for the ambient input heard by `device`.
    pub fn new(device: AmbientDeviceId) -> Self {
        Self { device }
    }

    /// The device whose ambient input this gate confirms.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.device
    }

    /// Propose `command_text`, the command an ambient utterance asked for
    /// (after its leader phrase), at `now`.
    ///
    /// Returns the pending read-back: the exact text to read back, a fresh
    /// nonce and an expiry. Commits nothing.
    pub fn propose(
        &self,
        command_text: &str,
        now: Instant,
    ) -> Result<PendingAmbientCommit, AmbientProposeError> {
        if command_text.trim().is_empty() {
            return Err(AmbientProposeError::EmptyCommand);
        }
        let expires_at =
            now.checked_add(AMBIENT_COMMIT_TTL).ok_or(AmbientProposeError::ClockOverflow)?;
        let nonce = ReadBackNonce::generate().map_err(AmbientProposeError::Entropy)?;
        Ok(PendingAmbientCommit {
            read_back_text: command_text.to_owned(),
            nonce,
            device: self.device.clone(),
            proposed_at: now,
            expires_at,
            read_back_finished_at: None,
            state: PendingState::Open,
        })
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

        // Expiry: nothing confirms a read-back once its window has passed,
        // and the window does not reopen.
        if now >= pending.expires_at {
            pending.state = PendingState::Closed;
            return Err(AmbientCommitRefusal::Expired);
        }

        // Binding: the confirmation must carry this read-back's nonce. A
        // confirmation for another read-back, or one recorded with an earlier
        // read-back, carries another.
        if *confirmation.nonce() != pending.nonce {
            return Err(AmbientCommitRefusal::WrongNonce);
        }

        // Same device: the one that heard the wake and presented the
        // read-back, this gate's.
        if pending.device != self.device || *confirmation.device() != pending.device {
            return Err(AmbientCommitRefusal::OtherDevice);
        }

        let confirmed_by = match confirmation {
            AmbientConfirmation::OnDevice { .. } => AmbientConfirmationKind::OnDevice,
            AmbientConfirmation::SpokenOk {
                transcript,
                speech_started_at,
                operator_last_input_at,
                ..
            } => {
                // Only confirm words and polite fillers make an OK.
                if !is_confirm_utterance(transcript) {
                    return Err(AmbientCommitRefusal::NotAnOk);
                }
                if *speech_started_at > now {
                    return Err(AmbientCommitRefusal::InconsistentClock);
                }

                // Ordering: the OK must start after the read-back finished
                // playing. A recording's OK, and the device hearing its own
                // read-back, start earlier.
                let Some(read_back_finished_at) = pending.read_back_finished_at else {
                    pending.state = PendingState::Closed;
                    return Err(AmbientCommitRefusal::PrecedesReadBack);
                };
                if *speech_started_at < read_back_finished_at {
                    pending.state = PendingState::Closed;
                    return Err(AmbientCommitRefusal::PrecedesReadBack);
                }

                // Presence: a spoken OK never stands in for the operator at
                // the device.
                let present = operator_last_input_at
                    .and_then(|input_at| now.checked_duration_since(input_at))
                    .is_some_and(|idle| idle <= AMBIENT_PRESENCE_WINDOW);
                if !present {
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

/// Whether `transcript` is an OK: one or more confirm words
/// ([`CONFIRM_WORDS`]) and nothing else but polite fillers ("please",
/// "thanks", "thank you"), as `specs/Voice-Read-Back.md` § Answering a
/// Read-Back defines it.
///
/// Words compare case-insensitively with punctuation ignored, and "okay" is
/// read as "ok", the spelling speech recognisers usually write. Anything else
/// makes the utterance something other than an OK: "OK, and add a test" (an
/// addition), "yeah" (not a confirm word), "thanks" (no confirm word).
pub fn is_confirm_utterance(transcript: &str) -> bool {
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
