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
//! 0. When the listener starts, its gate's [`OnDeviceConfirmSurface`] is
//!    taken once ([`AmbientCommitGate::take_confirm_surface`]) and given to
//!    the input handler of the device's confirm surface, and to nothing else.
//!    It is the only maker of the [`ConfirmInputProof`] that an on-device
//!    confirm needs.
//! 1. [`AmbientCommitGate::propose`] turns the command text into a
//!    [`PendingAmbientCommit`] and its [`OnDeviceConfirmControl`]: the exact
//!    read-back text, a fresh random [`ReadBackNonce`] and an expiry
//!    ([`AMBIENT_COMMIT_TTL`]). It commits nothing.
//! 2. The listener keeps the pending item and hands the control to the
//!    confirm surface of the same device, which shows
//!    [`OnDeviceConfirmControl::read_back_text`] verbatim and in full beside a
//!    Confirm control. Where a spoken OK may answer, the listener speaks the
//!    read-back and reports the end of its playback with
//!    [`PendingAmbientCommit::read_back_played`].
//! 3. [`AmbientCommitGate::confirm`] checks one [`AmbientConfirmation`]
//!    against the pending item. It returns a [`ConfirmedAmbientCommit`] or an
//!    [`AmbientCommitRefusal`].
//!
//! What may confirm is the gate's [`AmbientConfirmPolicy`], the user's
//! `ambient_confirm` setting (`specs/Voice-Read-Back.md`, ambient input,
//! proposed for #138):
//!
//! - **By default ([`AmbientConfirmPolicy::Device`]), only a confirm on the
//!   device that heard the wake:** [`AmbientConfirmation::OnDevice`], a
//!   person's own key, click or tap on the read-back's confirm surface, which
//!   only [`OnDeviceConfirmControl::user_confirmed`] makes, from a proof that
//!   only the gate's own confirm surface mints, before expiry. The proof says
//!   where the input came from ([`InputOrigin`]): only input that no
//!   sandboxed process could have delivered confirms (see the [threat
//!   model](#threat-model)), and input that the platform reports as injected
//!   never does. No spoken answer commits.
//! - **With the user's opt-in ([`AmbientConfirmPolicy::DeviceOrVoice`]), also
//!   a spoken OK** ([`AmbientConfirmation::SpokenOk`]): confirm words only,
//!   heard on that device after its read-back finished playing, carrying the
//!   pending item's nonce, before expiry, in a voice that passed the user's
//!   speaker verification ([`SpeakerVerdict`]), with the operator present at
//!   the device both when the wake was heard and when the OK was
//!   (`specs/Voice-Apps.md` § The desktop's always-on Manager wake). A
//!   recording of the user's voice passes speaker verification, which is why
//!   a spoken OK is the user's choice and never the default.
//!
//! Each read-back confirms at most once, and only the newest read-back of a
//! gate confirms: a newer proposal supersedes the older one, so one heard OK
//! never commits two. There is deliberately no `auto_submit` and no
//! go-ahead-now path here: both skip the confirmation, and an ambient
//! utterance never commits without one. To change the text, propose the
//! changed text: a confirmation commits exactly the text that was read back
//! with it.
//!
//! [`ConfirmedAmbientCommit`] has private fields, no public constructor, and
//! no `Clone`, `Default` or deserialisation. A task-creation path that takes
//! it by value can therefore only be reached through a successful
//! [`AmbientCommitGate::confirm`], once per read-back. Nothing else in this
//! crate builds one.
//!
//! # What the gate relies on
//!
//! The gate checks what it is told; it cannot hear, see, or tell a person
//! from a program. It relies on its callers for these:
//!
//! - its policy comes from the user's own setting, which narrower scopes may
//!   only narrow ([`AmbientConfirmPolicy`]);
//! - the gate's [`OnDeviceConfirmSurface`] is held only by the input handlers
//!   of the device's own confirm surface. They attest an input event on the
//!   read-back's Confirm control with what the platform reports about it
//!   ([`OnDeviceConfirmSurface::attest_confirm_view_input`]), and a Confirm
//!   activation relayed over D-Bus with its inspected sender
//!   ([`OnDeviceConfirmSurface::attest_peer_activation`]);
//! - an [`AmbientConfirmation::SpokenOk`] reports speech that the device's
//!   microphone heard, tagged with the nonce of the read-back that was pending
//!   when it was heard, when its speech started, and the speaker verification
//!   of that speech's own audio. The nonce binds an answer to one read-back;
//!   it does not prove that the answer is live. A recording heard during a
//!   read-back is tagged like the user's voice;
//! - every time, and the operator's last input, is on one monotonic clock
//!   ([`Instant`]), with the presence as Notification Routing's presence
//!   tracker reports it (`specs/Notification-Routing.md` § Whereabouts),
//!   counting only a person's own input.
//!
//! The gate is pure, apart from drawing each nonce from the operating
//! system's random number generator: every time is passed in, so tests drive
//! it with a fake clock.
//!
//! ```
//! use std::time::{Duration, Instant};
//! use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId, PlatformInputReport};
//!
//! let desk = AmbientDeviceId::new("desk").expect("a device name");
//! // The default policy: only a confirm on the desk commits.
//! let mut gate = AmbientCommitGate::new(desk);
//! // The desk's confirm surface, taken once, for its input handler alone.
//! let surface = gate.take_confirm_surface().expect("the gate's confirm surface");
//! assert!(gate.take_confirm_surface().is_none());
//! let t0 = Instant::now();
//!
//! // The operator is typing at the desk, and still no spoken OK can confirm.
//! let operator_last_input_at = Some(t0);
//! let (mut pending, control) = gate
//!     .propose("fix the login test", operator_last_input_at, t0)
//!     .expect("a pending read-back");
//! assert!(!pending.accepts_spoken_ok());
//!
//! // The confirm surface shows the read-back text. Only the handler of its
//! // Confirm control turns a click into a confirmation: the surface attests
//! // the click with what the platform reports about it.
//! assert_eq!(control.read_back_text(), "fix the login test");
//! let proof = surface.attest_confirm_view_input(PlatformInputReport::Hardware);
//! let click = control.user_confirmed(proof);
//! let confirmed = gate
//!     .confirm(&mut pending, &click, t0 + Duration::from_secs(4))
//!     .expect("a confirmed commit");
//! assert_eq!(confirmed.command_text(), "fix the login test");
//!
//! // Single use: the same click again is refused.
//! assert!(gate.confirm(&mut pending, &click, t0 + Duration::from_secs(5)).is_err());
//! ```
//!
//! # Threat model
//!
//! What the gate defends against (the threat model of #138):
//!
//! - **Untrusted:** any audio source (web pages, media, other people, remote
//!   callers); sandboxed processes (Flatpak and snap apps, agent-harbor's own
//!   sandboxes, and any other process that another namespace, an AppArmor
//!   profile, a seccomp filter or `no_new_privs` confines: [`PeerSandbox`]);
//!   remote input.
//! - **Trusted:** unsandboxed processes of the same user on the same desktop.
//!   They can already do anything the user can, `ah task create` included, so
//!   the gate does not defend against them. Among them is a process that
//!   controls the launcher's own process, by debugging it or by loading code
//!   into it: the type guarantees of this module hold for the launcher's code
//!   paths, not against such a process.
//! - **Untrusted, though unsandboxed:** a process that acts for an untrusted
//!   party. Agent Harbor's own desktop automation (`ah desktop`, and the
//!   daemon's desktop input, `specs/Computer-Use/Computer-Use.md`) drives the
//!   person's own desktop for a sandboxed agent session in `current_user`
//!   mode. Its input is the agent's, so a Confirm from it must never count as
//!   the person's. Where the platform marks that input (XTEST, a posted
//!   `CGEvent`, `SendInput`), the confirm view refuses it; an accessibility
//!   action (AT-SPI, `AXPress`, UI Automation) is no input event, so the view
//!   never attests one. Where nothing marks it (the wlroots virtual keyboard
//!   and pointer protocols that `wtype` and `wlrctl` use under Wayland, or a
//!   `uinput` device), neither the gate nor the confirm surface can tell it
//!   from the person's input. Its click on the confirm view would attest as
//!   [`PlatformInputReport::WaylandUnreported`], and its click on a
//!   notification as an unsandboxed peer's activation. So while such
//!   automation drives this desktop, the fleet must attest no input and no
//!   relayed activation as a person's. This gap is open, recorded as a Medium
//!   finding of the #138 review.
//!
//! So an on-device confirm is a person's ([`InputOrigin::Person`]) only when
//! the gate's own [`OnDeviceConfirmSurface`] attests it from one of these
//! sources ([`PersonInputSource`]):
//!
//! - input that the platform reports as hardware input, in a window or menu
//!   that the launcher's own process draws
//!   ([`PlatformInputReport::Hardware`]);
//! - input in the launcher's own confirm view as a native Wayland client
//!   ([`PlatformInputReport::WaylandUnreported`]): Wayland reports no origin
//!   for input, but a client reaches another client's window only through
//!   input protocols that the compositor grants (below);
//! - a Confirm activation that the desktop relays over D-Bus (a notification
//!   server's action, a tray host's menu item) on a Wayland session, from a
//!   sender that `/proc` shows as unsandboxed ([`PeerProcess`],
//!   [`DisplayServer::Wayland`]).
//!
//! Input that the platform reports as injected never confirms, whichever
//! process injected it ([`PlatformInputReport::Injected`]): XTEST and
//! `XSendEvent` events, a `CGEvent` that a process posted, Windows input
//! flagged `LLKHF_INJECTED` or `LLMHF_INJECTED`. Nor does an action with no
//! input event behind it, such as an accessibility press or a `BM_CLICK`
//! message: the confirm view attests input events only. On each platform:
//!
//! - **Linux, Wayland.** The launcher's confirm view attests its input as
//!   [`PlatformInputReport::WaylandUnreported`], and a relayed activation
//!   confirms when its sender is unsandboxed. A sandboxed app can still
//!   deliver input as the person where a compositor grants its virtual
//!   keyboard and virtual pointer protocols to every client, as some
//!   wlroots-based compositors do (Flatpak can tag its apps' connections with
//!   the security-context protocol, so that a compositor withholds those
//!   protocols from them); where the user granted it remote control through
//!   the remote desktop portal; and where its sandbox exposes `/dev/uinput`
//!   (Flatpak's `--device=all`) and a udev rule gives the user that device.
//!   A view that runs through Xwayland is an X11 client.
//! - **Linux, X11.** Any client of the X server, a sandboxed app with access
//!   to it among them, can deliver input to any window, the notification
//!   server's and the panel's included. XInput 2 reports each event's source
//!   device, which is the server's XTEST device for XTEST input, and the
//!   server sets the `send_event` flag of an event that a `SendEvent` request
//!   delivered. The confirm view attests an event from another source device
//!   with the flag unset as [`PlatformInputReport::Hardware`], any other as
//!   [`PlatformInputReport::Injected`], and one whose source device or flag
//!   it cannot read as [`PlatformInputReport::Unreported`], which never
//!   confirms. A relayed activation never confirms on X11
//!   ([`DisplayServer::X11`]): the notification server cannot tell whose
//!   click pressed its button. A `uinput` device delivers input as hardware,
//!   as under Wayland.
//! - **Linux, D-Bus.** The bus daemon sets the sender of every message and
//!   reports the sender's process id (`GetConnectionCredentials`,
//!   `GetConnectionUnixProcessID`), and [`PeerProcess::inspect`] reads that
//!   process's sandbox from `/proc`. Flatpak carries each app's bus traffic
//!   through an `xdg-dbus-proxy` inside the app's sandbox, so an app's
//!   messages come from a sandboxed process. A sender that `/proc` does not
//!   show completely is unverified. A process id reused between the lookup
//!   and the inspection would be misread; [`PeerProcess::inspect`] says how
//!   to rule that out.
//! - **Windows.** Low-level keyboard and mouse hooks see `LLKHF_INJECTED` and
//!   `LLMHF_INJECTED` on injected input, and `GetCurrentInputMessageSource`
//!   reports where an input message came from. The confirm view attests input
//!   as [`PlatformInputReport::Hardware`] only when the system reports it as
//!   hardware input, and as [`PlatformInputReport::Injected`] otherwise. User
//!   Interface Privilege Isolation keeps processes of a lower integrity
//!   level, AppContainer apps among them, from sending input or window
//!   messages to the launcher's windows. A `BM_CLICK` or `WM_COMMAND` click
//!   notification is not an input event, and the view never attests one. An
//!   application with the `UIAccess` manifest attribute injects input that
//!   the system reports as hardware input; installing one needs administrator
//!   rights.
//! - **macOS.** An event that a process posted (`CGEventPost`) records the
//!   posting process in its event source fields
//!   (`kCGEventSourceUnixProcessID`), and the confirm view attests it as
//!   [`PlatformInputReport::Injected`]. An accessibility press (`AXPress`)
//!   runs a button's action with no input event, so the view attests only a
//!   mouse or key event delivered to its Confirm control, never an action
//!   alone. VoiceOver presses controls the same way, so its users confirm
//!   with a key that the view handles itself.
//! - **Remote input.** A confirm made on another device is refused
//!   ([`AmbientCommitRefusal::OtherDevice`]). Input that a remote-desktop
//!   server injects into this desktop is refused where the platform reports
//!   it as injected (XTEST from an X11 VNC server, `SendInput`, a posted
//!   `CGEvent`). Where the platform delivers it as a person's input (a server
//!   that injects through the Wayland compositor or through a `uinput`
//!   device), the gate cannot tell it from the person's.

use std::fmt;
use std::sync::Arc;
use std::time::{Duration, Instant};

mod peer;

pub use peer::{PeerProcess, PeerSandbox};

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

/// How many read-backs in a row a spoken OK may answer, when each was
/// proposed less than [`AMBIENT_COMMIT_TTL`] after the one before it. From
/// the next one on, only a tap confirms, until a whole
/// [`AMBIENT_COMMIT_TTL`] passes without a proposal.
///
/// Every proposal starts a fresh window, so a source that keeps proposing (a
/// video on a loop, a call that repeats a request) could otherwise keep a
/// read-back open until the user next says "yes" in another conversation.
/// Three covers a request and two corrections of it.
pub const AMBIENT_VOICE_READ_BACKS_IN_A_ROW: u32 = 3;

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

/// What may confirm a read-back of ambient input: the `ambient_confirm`
/// setting of `[voice.readback]` (`specs/Voice-Read-Back.md`, proposed for
/// #138).
///
/// It is a security setting with a floor. Only the user widens it, in the
/// user's own settings (user or system scope, set on a trusted device); a
/// repository, an environment variable or a command-line option may only
/// narrow it, as [`narrowed_by`](Self::narrowed_by) does. A value that is
/// missing or not understood is [`Device`](Self::Device).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AmbientConfirmPolicy {
    /// `"device"`, the default: only a person's own input on the device that
    /// heard the wake confirms ([`AmbientConfirmation::OnDevice`]). No spoken
    /// answer commits ambient input.
    #[default]
    Device,
    /// `"device_or_voice"`, the user's opt-in: a confirm on the device, or a
    /// spoken OK in a voice that passes the user's speaker verification
    /// ([`AmbientConfirmation::SpokenOk`]). A recording of the user's voice
    /// passes that verification, so with this setting the user's own "OK" in
    /// a video or a call can commit what the same audio asked for.
    DeviceOrVoice,
}

impl AmbientConfirmPolicy {
    /// The stricter of `self` and `other`: how a scope below the user's own
    /// settings applies its value. A spoken OK stays allowed only if both
    /// allow it.
    pub fn narrowed_by(self, other: Self) -> Self {
        match (self, other) {
            (Self::DeviceOrVoice, Self::DeviceOrVoice) => Self::DeviceOrVoice,
            _ => Self::Device,
        }
    }

    fn allows_voice(self) -> bool {
        self == Self::DeviceOrVoice
    }
}

/// The speaker verification's verdict on the audio of one spoken answer.
///
/// Take it from the verification of that answer's own audio, the
/// verification a Manager wake passes (`specs/Voice-Activation.md` § Wake
/// detection stages, stage 4), against the user's own enrolled profile and
/// its calibrated threshold. Never take it from the wake's verdict or from an
/// earlier answer's. Where the verification also detects replayed audio,
/// audio it finds replayed is [`NotVerified`](Self::NotVerified).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakerVerdict {
    /// The answer's audio passed the user's speaker verification.
    Verified,
    /// It failed the verification, was not verified, or the user has no
    /// enrolled profile.
    NotVerified,
}

/// Where an input event on the confirm surface came from, as the gate's
/// confirm surface attested it ([`OnDeviceConfirmSurface`]).
///
/// Only a person's input confirms, and under the [threat
/// model](crate::ambient_commit#threat-model) input is a person's only when no
/// sandboxed process could have delivered it. The agents that the listener
/// launches run on the same desktop, so the confirm surface takes the origin
/// from what the platform reports about the event, or from the sender of a
/// relayed activation (`specs/Voice-Read-Back.md`, ambient input, proposed for
/// #138). Only a [`ConfirmInputProof`] carries an origin to the gate, and only
/// the gate's own confirm surface makes one ([`ConfirmInputProof::origin`]
/// reads it).
///
/// [`InputOrigin::Person`] holds a [`PersonInput`], which only the confirm
/// surface makes, so ordinary code cannot construct a person's origin:
///
/// ```compile_fail,E0451
/// use ah_voice::ambient_commit::{InputOrigin, PersonInput, PersonInputSource};
/// let forged = InputOrigin::Person(PersonInput { source: PersonInputSource::HardwareInput });
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputOrigin {
    /// A person's input, from one of the sources that no sandboxed process
    /// can drive ([`PersonInput::source`]).
    Person(PersonInput),
    /// Input that the platform reports as injected or synthesized
    /// ([`PlatformInputReport::Injected`]), whichever process injected it.
    /// It never confirms; the read-back stays pending.
    Injected,
    /// Input whose origin the platform does not report, where a sandboxed
    /// process could have delivered it: [`PlatformInputReport::Unreported`]
    /// input, or an activation relayed on an X11 session
    /// ([`DisplayServer::X11`]). It never confirms; the read-back stays
    /// pending.
    Undetermined,
    /// A Confirm activation relayed over D-Bus by a sender that `/proc` shows
    /// as sandboxed, or does not show completely ([`PeerProcess`]). It never
    /// confirms; the read-back stays pending.
    UnverifiedPeer(PeerSandbox),
}

/// The mark of a person's input in [`InputOrigin::Person`], with where the
/// input came from.
///
/// It has no public constructor: only the gate's [`OnDeviceConfirmSurface`]
/// makes one, inside the [`ConfirmInputProof`] it returns, and only from the
/// sources that [`PersonInputSource`] lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersonInput {
    source: PersonInputSource,
}

impl PersonInput {
    /// Where the person's input came from.
    pub fn source(&self) -> PersonInputSource {
        self.source
    }
}

/// The sources of a person's input under the gate's [threat
/// model](crate::ambient_commit#threat-model): input that no sandboxed process
/// can deliver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonInputSource {
    /// Input that the platform reports as hardware input, in a window or menu
    /// of the launcher's own ([`PlatformInputReport::Hardware`]).
    HardwareInput,
    /// Input in the launcher's own confirm view as a native Wayland client
    /// ([`PlatformInputReport::WaylandUnreported`]).
    WaylandConfirmView,
    /// A Confirm activation relayed over D-Bus on a Wayland session, by a
    /// sender that `/proc` showed as unsandboxed ([`PeerSandbox::None`]).
    UnsandboxedPeer {
        /// The sender's process id, as the bus daemon reported it.
        pid: u32,
    },
}

/// What the platform reports about the origin of one input event in the
/// launcher's own confirm view: a window or menu that the launcher's process
/// draws and receives input for. The [threat
/// model](crate::ambient_commit#threat-model) lists what each platform
/// reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlatformInputReport {
    /// The platform reports the event as hardware input: under X11, an
    /// XInput 2 event whose source device is not the server's XTEST device,
    /// with `send_event` unset; under Windows, input that the system reports
    /// as hardware input (neither `LLKHF_INJECTED` nor `LLMHF_INJECTED`, and
    /// `IMO_HARDWARE` from `GetCurrentInputMessageSource`); under macOS, an
    /// event that no process posted. A person's input
    /// ([`PersonInputSource::HardwareInput`]).
    Hardware,
    /// The platform reports the event as injected or synthesized: XTEST or
    /// `XSendEvent` input, Windows input flagged as injected, a `CGEvent`
    /// that a process posted. Never a person's ([`InputOrigin::Injected`]).
    Injected,
    /// The view is a native Wayland client. Wayland tells a client nothing
    /// about where input came from, and the compositor delivers to it only
    /// the person's input and the input of clients that it grants an input
    /// protocol. A person's input ([`PersonInputSource::WaylandConfirmView`]),
    /// except while a client that acts for an untrusted party, such as Agent
    /// Harbor's own desktop automation, drives this desktop through such a
    /// protocol (see the [threat model](crate::ambient_commit#threat-model)).
    WaylandUnreported,
    /// The platform reports nothing about the event's origin, and a sandboxed
    /// process could have delivered it: an X11 event whose source device or
    /// `send_event` flag the view cannot read. Never a person's
    /// ([`InputOrigin::Undetermined`]).
    Unreported,
}

/// The display server of the desktop session whose notification server or
/// panel relayed a Confirm activation over D-Bus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayServer {
    /// A Wayland session: a client reaches the notification server's or the
    /// panel's windows only through input protocols that the compositor
    /// grants, so a click there is the person's when the sender is
    /// unsandboxed.
    Wayland,
    /// An X11 session, or one that the launcher cannot identify: any client
    /// of the X server, sandboxed or not, can click a notification's button,
    /// and the notification server cannot tell whose click it was. A relayed
    /// activation never confirms there.
    X11,
}

/// What identifies one gate's confirm surface. Proofs hold it, and the gate
/// compares it by address ([`Arc::ptr_eq`]): while a proof or the gate holds
/// it, no other surface can have the same address.
#[derive(Debug)]
struct ConfirmSurfaceIdentity {
    device: AmbientDeviceId,
}

/// The confirm surface of the device that heard the wake: the only maker of
/// the [`ConfirmInputProof`] that an on-device confirm needs.
///
/// Each gate has one, which [`AmbientCommitGate::take_confirm_surface`]
/// hands out once. Take it when the listener starts and move it into the
/// input handlers of the device's confirm surface, and into nothing else: the
/// handler of the launcher's own confirm view
/// ([`attest_confirm_view_input`](Self::attest_confirm_view_input)), and the
/// handler of Confirm activations that the desktop relays over D-Bus
/// ([`attest_peer_activation`](Self::attest_peer_activation)). The listener,
/// which keeps the gate and the pending items, then holds nothing that can
/// confirm in the user's place. The surface is not `Clone`, and nothing
/// outside this module constructs one:
///
/// ```compile_fail,E0451
/// use ah_voice::ambient_commit::OnDeviceConfirmSurface;
/// let forged = OnDeviceConfirmSurface { identity: todo!() };
/// ```
#[derive(Debug)]
pub struct OnDeviceConfirmSurface {
    identity: Arc<ConfirmSurfaceIdentity>,
}

impl OnDeviceConfirmSurface {
    /// The device whose confirm surface this is: the one that heard the wake.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.identity.device
    }

    /// Attest an input event on the read-back's Confirm control in the
    /// launcher's own confirm view, with what the platform reports about the
    /// event's origin.
    ///
    /// Call it only in the handler of that input event: a key, click or tap
    /// that the view itself received, never an action with no input event
    /// behind it (an accessibility press, a `BM_CLICK` message). Only
    /// [`PlatformInputReport::Hardware`] and
    /// [`PlatformInputReport::WaylandUnreported`] attest a person's input.
    pub fn attest_confirm_view_input(&self, report: PlatformInputReport) -> ConfirmInputProof {
        let origin = match report {
            PlatformInputReport::Hardware => InputOrigin::Person(PersonInput {
                source: PersonInputSource::HardwareInput,
            }),
            PlatformInputReport::WaylandUnreported => InputOrigin::Person(PersonInput {
                source: PersonInputSource::WaylandConfirmView,
            }),
            PlatformInputReport::Injected => InputOrigin::Injected,
            PlatformInputReport::Unreported => InputOrigin::Undetermined,
        };
        self.attest(origin)
    }

    /// Attest a Confirm activation that the desktop relayed over D-Bus (a
    /// notification server's action, a tray host's menu item), from its
    /// sender as [`PeerProcess::inspect`] found it, on a `display` session.
    ///
    /// Only an unsandboxed sender ([`PeerSandbox::None`]) on a Wayland
    /// session attests a person's input. Take the sender from the
    /// activation's own message, whose sender field the bus daemon sets, and
    /// inspect it for each activation. Accept an activation only from the
    /// connection that the notification or the menu was shown through.
    pub fn attest_peer_activation(
        &self,
        peer: &PeerProcess,
        display: DisplayServer,
    ) -> ConfirmInputProof {
        let origin = match (peer.sandbox(), display) {
            (PeerSandbox::None, DisplayServer::Wayland) => InputOrigin::Person(PersonInput {
                source: PersonInputSource::UnsandboxedPeer { pid: peer.pid() },
            }),
            (PeerSandbox::None, DisplayServer::X11) => InputOrigin::Undetermined,
            (sandbox, _) => InputOrigin::UnverifiedPeer(sandbox),
        };
        self.attest(origin)
    }

    fn attest(&self, origin: InputOrigin) -> ConfirmInputProof {
        ConfirmInputProof {
            surface: Arc::clone(&self.identity),
            origin,
        }
    }
}

/// One input event on a read-back's Confirm control, as the gate's confirm
/// surface attested it: what [`OnDeviceConfirmControl::user_confirmed`]
/// takes.
///
/// Only an [`OnDeviceConfirmSurface`] makes one, and the gate accepts it only
/// from its own surface. It has private fields and no public constructor, and
/// is not `Clone`, so each input event makes at most one confirmation:
///
/// ```compile_fail,E0451
/// use ah_voice::ambient_commit::{ConfirmInputProof, InputOrigin};
/// let forged = ConfirmInputProof { surface: todo!(), origin: InputOrigin::Injected };
/// ```
#[derive(Debug)]
#[must_use = "an attested input does nothing until `OnDeviceConfirmControl::user_confirmed` takes it"]
pub struct ConfirmInputProof {
    surface: Arc<ConfirmSurfaceIdentity>,
    origin: InputOrigin,
}

impl ConfirmInputProof {
    /// The origin the surface attested for the input event.
    pub fn origin(&self) -> InputOrigin {
        self.origin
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
/// user's place. The control is not `Clone`:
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

    /// An input event on the Confirm control of this read-back, as the
    /// gate's confirm surface attested it ([`OnDeviceConfirmSurface`]).
    ///
    /// Call it in the input handler of the device's own confirm surface, with
    /// the proof that the surface made for that input event: a click or tap
    /// on the Confirm control shown with the read-back text, the tray menu's
    /// Confirm item, a hardware key. Only a proof from the confirm surface of
    /// the gate that proposed the read-back, attesting a person's input,
    /// confirms. Never make one for anything heard, timed or received from
    /// another device.
    ///
    /// Without a proof there is no on-device confirmation: an origin alone is
    /// not one.
    ///
    /// ```compile_fail,E0308
    /// # use std::time::Instant;
    /// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId, InputOrigin};
    /// let mut gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").unwrap());
    /// let (_pending, control) = gate.propose("fix the login test", None, Instant::now()).unwrap();
    /// let unproven = control.user_confirmed(InputOrigin::Injected);
    /// ```
    ///
    /// The control stays usable: an input event that does not confirm, such
    /// as an injected click, leaves the read-back pending for the person's
    /// own.
    pub fn user_confirmed(&self, proof: ConfirmInputProof) -> AmbientConfirmation {
        AmbientConfirmation::OnDevice(OnDeviceAction {
            nonce: self.nonce.clone(),
            device: self.device.clone(),
            surface: proof.surface,
            origin: proof.origin,
        })
    }
}

/// An input event on the device's confirm surface, as
/// [`OnDeviceConfirmControl::user_confirmed`] reports it.
///
/// It has no public constructor, so nothing else makes one:
///
/// ```compile_fail,E0451
/// use std::time::Instant;
/// use ah_voice::ambient_commit::{
///     AmbientCommitGate, AmbientDeviceId, InputOrigin, OnDeviceAction,
/// };
/// let desk = AmbientDeviceId::new("desk").unwrap();
/// let mut gate = AmbientCommitGate::new(desk.clone());
/// let (pending, _control) = gate.propose("fix the login test", None, Instant::now()).unwrap();
/// let forged = OnDeviceAction {
///     nonce: pending.nonce().clone(),
///     device: desk,
///     surface: todo!(),
///     origin: InputOrigin::Injected,
/// };
/// ```
#[derive(Debug, Clone)]
pub struct OnDeviceAction {
    nonce: ReadBackNonce,
    device: AmbientDeviceId,
    surface: Arc<ConfirmSurfaceIdentity>,
    origin: InputOrigin,
}

/// An answer to a pending read-back, as the confirm surface or the listener
/// reports it to [`AmbientCommitGate::confirm`].
#[derive(Debug, Clone)]
pub enum AmbientConfirmation {
    /// An input event on the confirm surface of the device that presented
    /// the read-back. Only [`OnDeviceConfirmControl::user_confirmed`] makes
    /// one, from a [`ConfirmInputProof`]. Nothing heard is one. It confirms
    /// only when the gate's own confirm surface attested a person's input
    /// ([`InputOrigin::Person`]).
    OnDevice(OnDeviceAction),
    /// A spoken answer to the read-back, as the always-on listener heard it.
    ///
    /// It confirms only under the user's opt-in,
    /// [`AmbientConfirmPolicy::DeviceOrVoice`]. Build one only from speech the
    /// device's microphone captured while a read-back was pending, tagged with
    /// that read-back's nonce. It counts only for a read-back that accepts a
    /// spoken OK ([`PendingAmbientCommit::accepts_spoken_ok`]) and that was
    /// spoken in full, its playback reported with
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
        /// The speaker verification's verdict on this answer's own audio
        /// ([`SpeakerVerdict`]). Only a verified answer confirms.
        speaker: SpeakerVerdict,
        /// The operator's last keyboard or pointer input on this device when
        /// the answer was heard, as the presence tracker reports it, counting
        /// a person's own input only ([`InputOrigin::Person`]): input that
        /// was injected or synthesized, or that a process of the session or
        /// of the fleet produced, is not presence. `None` when the OS session
        /// is locked, when the tracker shows the operator at the screen on
        /// another device, when no tracker is available, or when the platform
        /// cannot tell a person's input from injected input.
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
/// [`PrecedesReadBack`](Self::PrecedesReadBack) also close the read-back.
/// [`SpeakerNotVerified`](Self::SpeakerNotVerified) closes it to spoken
/// answers, so that only a confirm on the device confirms it from then on.
/// The other refusals leave it pending.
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
    /// The on-device confirm was attested by a confirm surface that is not
    /// this gate's ([`AmbientCommitGate::take_confirm_surface`]), or this
    /// gate's surface was never taken. The read-back stays pending.
    #[error("the confirm was attested by another gate's confirm surface")]
    OtherConfirmSurface,
    /// The confirm came from input that the platform reports as injected or
    /// synthesized ([`InputOrigin::Injected`]). It is not a confirm; the
    /// read-back stays pending.
    #[error("the confirm was injected or synthesized input, not a person's")]
    InjectedInput,
    /// The platform does not report where the confirm's input came from, and
    /// a sandboxed process could have delivered it
    /// ([`InputOrigin::Undetermined`]). The read-back stays pending; confirm
    /// it where the platform reports the input's origin, or on a trusted
    /// device as a proposal card.
    #[error("the confirm's origin is undetermined; confirm on a trusted device")]
    InputOriginUndetermined,
    /// The confirm was relayed over D-Bus by a sender that `/proc` shows as
    /// sandboxed, or does not show completely
    /// ([`InputOrigin::UnverifiedPeer`]). The read-back stays pending.
    #[error("the confirm was relayed by a sandboxed or unverified process")]
    UnverifiedPeer,
    /// A spoken answer under the default policy,
    /// [`AmbientConfirmPolicy::Device`]: without the user's opt-in, no spoken
    /// answer commits ambient input. The read-back stays pending, and a
    /// confirm on the device still confirms it.
    #[error("spoken answers do not confirm ambient input; confirm on the device")]
    VoiceNotEnabled,
    /// The read-back does not accept a spoken OK, so only a tap on the
    /// device confirms it, as a proposal card (`specs/Voice-Apps.md` §
    /// Authority levels and escalation): the operator was not present at the
    /// device when the wake was heard, the gate had already proposed
    /// [`AMBIENT_VOICE_READ_BACKS_IN_A_ROW`] read-backs in a quick run, or a
    /// spoken OK to it failed speaker verification.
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
    /// The spoken OK did not pass the user's speaker verification, or the
    /// user has no enrolled profile ([`SpeakerVerdict::NotVerified`]). The
    /// read-back stays pending, and says that the OK was not recognised as
    /// the user's; from then on only a confirm on the device confirms it, so
    /// that repeating an OK gives the verification no second chance.
    #[error("the OK was not recognised as the user's voice; confirm on the device")]
    SpeakerNotVerified,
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

    /// Whether a spoken OK may answer this read-back: the gate's policy is
    /// the user's opt-in ([`AmbientConfirmPolicy::DeviceOrVoice`]), the
    /// operator was present at the device when the wake was heard, the
    /// read-back is at most the [`AMBIENT_VOICE_READ_BACKS_IN_A_ROW`]th of a
    /// quick run of proposals, and no spoken OK to it has failed speaker
    /// verification. Otherwise the read-back is a proposal card, and only a
    /// tap confirms it.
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
/// # use ah_voice::ambient_commit::{AmbientCommitGate, AmbientDeviceId, PlatformInputReport};
/// let mut gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").unwrap());
/// let surface = gate.take_confirm_surface().unwrap();
/// let now = Instant::now();
/// let (mut pending, control) = gate.propose("fix the login test", None, now).unwrap();
/// let click = control.user_confirmed(surface.attest_confirm_view_input(PlatformInputReport::Hardware));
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
/// Keep one gate per device for as long as its listener runs: a read-back
/// confirms only through the gate that proposed it, and only while it is
/// that gate's newest. The gate is not `Clone` for that reason. See the
/// [module documentation](crate::ambient_commit) for the flow.
#[derive(Debug)]
pub struct AmbientCommitGate {
    device: AmbientDeviceId,
    /// What may confirm: the user's `ambient_confirm` setting.
    policy: AmbientConfirmPolicy,
    /// The nonce of the newest read-back this gate proposed: the only one
    /// that may still confirm.
    newest: Option<ReadBackNonce>,
    /// When the newest read-back was proposed.
    last_proposed_at: Option<Instant>,
    /// How many read-backs in a row the gate has proposed, each less than
    /// [`AMBIENT_COMMIT_TTL`] after the one before it.
    quick_run: u32,
    /// The identity of this gate's confirm surface, once it was taken: the
    /// only surface whose proofs confirm this gate's read-backs.
    confirm_surface: Option<Arc<ConfirmSurfaceIdentity>>,
}

impl AmbientCommitGate {
    /// A gate for the ambient input heard by `device`, under the default
    /// policy, [`AmbientConfirmPolicy::Device`]: only a person's own confirm
    /// on the device commits.
    pub fn new(device: AmbientDeviceId) -> Self {
        Self::with_policy(device, AmbientConfirmPolicy::default())
    }

    /// A gate for the ambient input heard by `device`, under `policy`.
    ///
    /// Take `policy` from the user's own `ambient_confirm` setting, narrowed
    /// by every narrower scope ([`AmbientConfirmPolicy::narrowed_by`]). The
    /// policy is fixed for the gate's life: to apply a changed setting, make
    /// a new gate, which also leaves every read-back of the old one
    /// unconfirmable.
    pub fn with_policy(device: AmbientDeviceId, policy: AmbientConfirmPolicy) -> Self {
        Self {
            device,
            policy,
            newest: None,
            last_proposed_at: None,
            quick_run: 0,
            confirm_surface: None,
        }
    }

    /// This gate's confirm surface, the only maker of the proofs its
    /// on-device confirms need. It is handed out once: every later call
    /// returns `None`.
    ///
    /// Take it when the listener starts, and move it into the input handlers
    /// of the device's confirm surface and into nothing else
    /// ([`OnDeviceConfirmSurface`]). Until it is taken, no on-device confirm
    /// commits.
    pub fn take_confirm_surface(&mut self) -> Option<OnDeviceConfirmSurface> {
        if self.confirm_surface.is_some() {
            return None;
        }
        let identity = Arc::new(ConfirmSurfaceIdentity {
            device: self.device.clone(),
        });
        self.confirm_surface = Some(Arc::clone(&identity));
        Some(OnDeviceConfirmSurface { identity })
    }

    /// The device whose ambient input this gate confirms.
    pub fn device(&self) -> &AmbientDeviceId {
        &self.device
    }

    /// What may confirm a read-back of this gate.
    pub fn policy(&self) -> AmbientConfirmPolicy {
        self.policy
    }

    /// Propose `command_text`, the command an ambient utterance asked for
    /// (after its leader phrase), heard at `now`.
    ///
    /// `operator_last_input_at` is the operator's last keyboard or pointer
    /// input on this device when the wake was heard, as the presence tracker
    /// reports it, counting a person's own input only ([`InputOrigin`]):
    /// `None` when the OS session is locked, when the tracker shows the
    /// operator at the screen on another device, when no tracker is
    /// available, or when the platform cannot tell a person's input from
    /// injected input. An input time later than `now` counts as absence.
    ///
    /// Under the user's opt-in ([`AmbientConfirmPolicy::DeviceOrVoice`]), the
    /// read-back may be answered by a spoken OK as well as by a tap when the
    /// operator was present (an input within [`AMBIENT_PRESENCE_WINDOW`]) and
    /// it is at most the [`AMBIENT_VOICE_READ_BACKS_IN_A_ROW`]th of a quick
    /// run of proposals, each proposed less than [`AMBIENT_COMMIT_TTL`] after
    /// the one before it (a proposal earlier than the one before it counts as
    /// quick). Otherwise, and always under the default policy, only by a tap.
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

        // A source that keeps proposing (a video on a loop) would otherwise
        // keep a read-back open for a stray OK. Count the proposals in a row
        // that came quicker than a read-back expires.
        let quick = self.last_proposed_at.is_some_and(|previous| {
            now.checked_duration_since(previous).is_none_or(|gap| gap < AMBIENT_COMMIT_TTL)
        });
        self.quick_run = if quick {
            self.quick_run.saturating_add(1)
        } else {
            1
        };
        self.last_proposed_at = Some(now);

        // The user's opt-in, presence at the wake (Voice-Apps.md § The
        // desktop's always-on Manager wake) and the quick run decide whether
        // a spoken OK may answer the read-back.
        let accepts_spoken_ok = self.policy.allows_voice()
            && operator_at_device(operator_last_input_at, now)
            && self.quick_run <= AMBIENT_VOICE_READ_BACKS_IN_A_ROW;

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
            AmbientConfirmation::OnDevice(action) => {
                // Only this gate's own confirm surface attests an on-device
                // confirm: a proof from any other surface, or any proof while
                // this gate's surface was never taken, is not one.
                let attested_here = self
                    .confirm_surface
                    .as_ref()
                    .is_some_and(|surface| Arc::ptr_eq(surface, &action.surface));
                if !attested_here {
                    return Err(AmbientCommitRefusal::OtherConfirmSurface);
                }

                // Only a person's input confirms. Injected input, input that
                // a sandboxed process could have delivered, and an activation
                // relayed by an unverified sender leave the read-back pending.
                match action.origin {
                    InputOrigin::Person(_) => AmbientConfirmationKind::OnDevice,
                    InputOrigin::Injected => return Err(AmbientCommitRefusal::InjectedInput),
                    InputOrigin::Undetermined => {
                        return Err(AmbientCommitRefusal::InputOriginUndetermined);
                    }
                    InputOrigin::UnverifiedPeer(_) => {
                        return Err(AmbientCommitRefusal::UnverifiedPeer);
                    }
                }
            }
            AmbientConfirmation::SpokenOk {
                transcript,
                speech_started_at,
                speaker,
                operator_last_input_at,
                ..
            } => {
                // Without the user's opt-in, no spoken answer commits.
                if !self.policy.allows_voice() {
                    return Err(AmbientCommitRefusal::VoiceNotEnabled);
                }

                // A wake heard without the operator at the device, a quick
                // run of proposals, or a failed speaker verification made the
                // read-back a proposal card: only a tap escalates it.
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

                // The user's voice: an OK that fails speaker verification
                // never commits, and closes the read-back to spoken answers,
                // so a repeated OK gets no second try at the verification.
                if *speaker != SpeakerVerdict::Verified {
                    pending.accepts_spoken_ok = false;
                    return Err(AmbientCommitRefusal::SpeakerNotVerified);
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

    pub(super) fn test_log(test_name: &str) -> (std::path::PathBuf, File) {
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

    /// A gate with its surface taken, and one pending read-back on it.
    #[cfg(unix)]
    fn desk_with_read_back(
        t0: Instant,
    ) -> (
        AmbientCommitGate,
        OnDeviceConfirmSurface,
        PendingAmbientCommit,
        OnDeviceConfirmControl,
    ) {
        let mut gate = AmbientCommitGate::new(AmbientDeviceId::new("desk").expect("a device name"));
        let surface = gate.take_confirm_surface().expect("the gate's confirm surface");
        let (pending, control) =
            gate.propose("fix the login test", None, t0).expect("a pending read-back");
        (gate, surface, pending, control)
    }

    /// A relayed activation from an unsandboxed sender on a Wayland session
    /// is a person's input, and confirms once. The sender is a process of a
    /// fake `/proc`, so the test does not depend on this host's sandboxes.
    #[cfg(unix)]
    #[test]
    fn ambient_commit_unsandboxed_peer_on_wayland_confirms() {
        use peer::fake_proc::{FakeProc, ProcEntry};
        let name = "ambient_commit_unsandboxed_peer_on_wayland_confirms";
        let (path, mut log) = test_log(name);
        let fake = FakeProc::new(name);
        fake.add("4242", &ProcEntry::unsandboxed());
        let peer = PeerProcess::inspect_in(fake.root(), 4242);
        writeln!(log, "peer: {peer:?}").expect("write test log");
        assert_eq!(peer.sandbox(), PeerSandbox::None, "log={}", path.display());

        let t0 = Instant::now();
        let (gate, surface, mut pending, control) = desk_with_read_back(t0);
        let proof = surface.attest_peer_activation(&peer, DisplayServer::Wayland);
        writeln!(log, "origin: {:?}", proof.origin()).expect("write test log");
        assert_eq!(
            proof.origin(),
            InputOrigin::Person(PersonInput {
                source: PersonInputSource::UnsandboxedPeer { pid: 4242 },
            }),
            "log={}",
            path.display()
        );
        let activation = control.user_confirmed(proof);
        let result = gate.confirm(&mut pending, &activation, t0 + Duration::from_secs(3));
        writeln!(log, "confirm: {result:?}").expect("write test log");
        let confirmed = result.unwrap_or_else(|refusal| {
            panic!(
                "an unsandboxed peer's activation was refused: {refusal}; log={}",
                path.display()
            )
        });
        assert_eq!(
            confirmed.command_text(),
            "fix the login test",
            "log={}",
            path.display()
        );
    }

    /// An activation relayed on an X11 session, or by a sandboxed sender, is
    /// never a person's input: the read-back stays pending, and the person's
    /// own click still confirms it.
    #[cfg(unix)]
    #[test]
    fn ambient_commit_peer_on_x11_or_in_a_sandbox_never_confirms() {
        use peer::fake_proc::{FakeProc, ProcEntry};
        let name = "ambient_commit_peer_on_x11_or_in_a_sandbox_never_confirms";
        let (path, mut log) = test_log(name);
        let fake = FakeProc::new(name);
        fake.add("4242", &ProcEntry::unsandboxed());
        fake.add(
            "4343",
            &ProcEntry {
                flatpak_info: true,
                ..ProcEntry::unsandboxed()
            },
        );
        let unsandboxed = PeerProcess::inspect_in(fake.root(), 4242);
        let flatpak = PeerProcess::inspect_in(fake.root(), 4343);
        writeln!(log, "peers: {unsandboxed:?} {flatpak:?}").expect("write test log");
        assert_eq!(
            flatpak.sandbox(),
            PeerSandbox::Flatpak,
            "log={}",
            path.display()
        );

        let t0 = Instant::now();
        let (gate, surface, mut pending, control) = desk_with_read_back(t0);
        let cases = [
            (
                "unsandboxed peer on X11",
                surface.attest_peer_activation(&unsandboxed, DisplayServer::X11),
                InputOrigin::Undetermined,
                AmbientCommitRefusal::InputOriginUndetermined,
            ),
            (
                "Flatpak peer on Wayland",
                surface.attest_peer_activation(&flatpak, DisplayServer::Wayland),
                InputOrigin::UnverifiedPeer(PeerSandbox::Flatpak),
                AmbientCommitRefusal::UnverifiedPeer,
            ),
            (
                "Flatpak peer on X11",
                surface.attest_peer_activation(&flatpak, DisplayServer::X11),
                InputOrigin::UnverifiedPeer(PeerSandbox::Flatpak),
                AmbientCommitRefusal::UnverifiedPeer,
            ),
        ];
        for (step, (case, proof, origin, refusal)) in cases.into_iter().enumerate() {
            assert_eq!(proof.origin(), origin, "{case}; log={}", path.display());
            let activation = control.user_confirmed(proof);
            let at = t0 + Duration::from_secs(2 + step as u64);
            let result = gate.confirm(&mut pending, &activation, at);
            writeln!(log, "{case}: {result:?}").expect("write test log");
            assert_eq!(
                result.err(),
                Some(refusal),
                "{case}; log={}",
                path.display()
            );
        }

        let click = control
            .user_confirmed(surface.attest_confirm_view_input(PlatformInputReport::Hardware));
        let result = gate.confirm(&mut pending, &click, t0 + Duration::from_secs(6));
        writeln!(log, "the person's click: {result:?}").expect("write test log");
        assert!(
            result.is_ok(),
            "the read-back did not stay pending; log={}",
            path.display()
        );
    }
}
