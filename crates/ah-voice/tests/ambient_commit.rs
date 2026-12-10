// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ambient commit gate (`src/ambient_commit.rs`), through the public API
//! only: what an always-on listener and its confirm surface can do with it.
//!
//! The desktop's always-on listener creates an agent task from any utterance
//! that opens with the leader phrase, with no read-back and no confirmation
//! (`spawn_always_on_listener_with_capture` in
//! `crates/ah-background/src/audio.rs`), so a call, a video or a recording
//! near the microphone can start an agent. These tests pin the gate that the
//! listener must go through: an ambient utterance commits nothing without a
//! read-back and a confirmation bound to it. By default only a person's own
//! confirm on the device commits; a spoken OK commits only under the user's
//! opt-in, in a voice that passed speaker verification. They do not cover the
//! listener itself, which stays unprotected until it is wired to the gate.

use ah_voice::ambient_commit::{
    AMBIENT_COMMIT_TTL, AMBIENT_PRESENCE_WINDOW, AMBIENT_VOICE_READ_BACKS_IN_A_ROW,
    AmbientCommitGate, AmbientCommitRefusal, AmbientConfirmPolicy, AmbientConfirmation,
    AmbientConfirmationKind, AmbientDeviceId, AmbientProposeError, ConfirmInputProof,
    ConfirmedAmbientCommit, DisplayServer, InputOrigin, OnDeviceAction, OnDeviceConfirmControl,
    OnDeviceConfirmSurface, PeerProcess, PeerSandbox, PendingAmbientCommit, PersonInput,
    PersonInputSource, PlatformInputReport, READ_BACK_NONCE_BYTES, READ_BACK_TAIL_GUARD,
    ReadBackNonce, ReadBackPlaybackError, SpeakerVerdict, is_confirm_utterance,
};
use ah_voice::{LeaderPhraseConfig, strip_leader_phrase};
use std::fs::{File, create_dir_all};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The device that runs the always-on listener in these tests.
const DESK: &str = "desk-tier1";
/// Another device of the same user.
const OTHER_DEVICE: &str = "living-room-speaker";

struct TestLog {
    path: PathBuf,
    file: File,
}

impl TestLog {
    fn new(test_name: &str) -> Self {
        let dir = std::env::temp_dir().join("agent-harbor-test-logs/ah-voice-ambient-commit");
        create_dir_all(&dir).expect("create test log directory");
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time after epoch")
            .as_nanos();
        let path = dir.join(format!("{test_name}-{timestamp}.log"));
        let mut file = File::create(&path).expect("create test log");
        writeln!(file, "test={test_name}").expect("write test log header");
        Self { path, file }
    }

    fn record(&mut self, message: impl AsRef<str>) {
        writeln!(self.file, "{}", message.as_ref()).expect("write test log");
    }
}

/// One test's gate for the desk, its clock origin and its log. Every
/// proposal, playback and confirmation is logged with its outcome.
struct Scenario {
    gate: AmbientCommitGate,
    /// The desk's confirm surface, taken from the gate once, as the launcher
    /// takes it for the surface's input handler.
    surface: OnDeviceConfirmSurface,
    t0: Instant,
    log: TestLog,
}

impl Scenario {
    /// The desk's gate under the default policy: only a confirm on the desk
    /// commits.
    fn default_policy(test_name: &str) -> Self {
        Self::with_gate(test_name, AmbientCommitGate::new(device(DESK)))
    }

    /// The desk's gate under the user's opt-in to a spoken OK, for the tests
    /// of the spoken path.
    fn voice_opt_in(test_name: &str) -> Self {
        Self::with_gate(
            test_name,
            AmbientCommitGate::with_policy(device(DESK), AmbientConfirmPolicy::DeviceOrVoice),
        )
    }

    fn with_gate(test_name: &str, mut gate: AmbientCommitGate) -> Self {
        let mut log = TestLog::new(test_name);
        log.record(format!("policy={:?}", gate.policy()));
        let surface = gate.take_confirm_surface().expect("a new gate's confirm surface");
        Self {
            gate,
            surface,
            t0: Instant::now(),
            log,
        }
    }

    /// A person's own tap on `control`, as the desk's confirm surface attests
    /// it: input that the platform reports as hardware input.
    fn person_tap(&self, control: &OnDeviceConfirmControl) -> AmbientConfirmation {
        control.user_confirmed(self.attest(PlatformInputReport::Hardware))
    }

    /// An input event in the desk's confirm view, with what the platform
    /// reports about it.
    fn attest(&self, report: PlatformInputReport) -> ConfirmInputProof {
        self.surface.attest_confirm_view_input(report)
    }

    /// `seconds` after the scenario's origin, on the gate's clock.
    fn at(&self, seconds: u64) -> Instant {
        self.t0 + Duration::from_secs(seconds)
    }

    fn offset(&self, instant: Instant) -> Duration {
        instant.saturating_duration_since(self.t0)
    }

    /// Propose `command`, heard at `now`, with the operator's last input on
    /// the desk at `operator_last_input_at`.
    fn propose(
        &mut self,
        command: &str,
        operator_last_input_at: Option<Instant>,
        now: Instant,
    ) -> (PendingAmbientCommit, OnDeviceConfirmControl) {
        let result = self.gate.propose(command, operator_last_input_at, now);
        self.log.record(format!(
            "t={:?} propose {command:?} last_input={:?} -> {result:?}",
            self.offset(now),
            operator_last_input_at.map(|input_at| self.offset(input_at))
        ));
        result.unwrap_or_else(|err| {
            panic!(
                "propose {command:?} failed: {err}; log={}",
                self.log.path.display()
            )
        })
    }

    fn played(&mut self, pending: &mut PendingAmbientCommit, finished_at: Instant) {
        let result = pending.read_back_played(finished_at);
        self.log.record(format!(
            "t={:?} read-back finished playing -> {result:?}",
            self.offset(finished_at)
        ));
        if let Err(err) = result {
            panic!(
                "recording the read-back's playback failed: {err}; log={}",
                self.log.path.display()
            );
        }
    }

    fn confirm(
        &mut self,
        pending: &mut PendingAmbientCommit,
        confirmation: &AmbientConfirmation,
        now: Instant,
    ) -> Result<ConfirmedAmbientCommit, AmbientCommitRefusal> {
        let result = self.gate.confirm(pending, confirmation, now);
        self.log.record(format!(
            "t={:?} confirm {confirmation:?} -> {result:?}",
            self.offset(now)
        ));
        result
    }

    /// Assert that the gate refuses `confirmation` at `now`, and why.
    fn refused(
        &mut self,
        pending: &mut PendingAmbientCommit,
        confirmation: &AmbientConfirmation,
        now: Instant,
        expected: AmbientCommitRefusal,
    ) {
        let result = self.confirm(pending, confirmation, now);
        assert_eq!(
            result.as_ref().err(),
            Some(&expected),
            "expected the gate to refuse with {expected:?} at t={:?}, got {result:?}; log={}",
            self.offset(now),
            self.log.path.display()
        );
    }

    /// Assert that the gate confirms `confirmation` at `now`.
    fn confirmed(
        &mut self,
        pending: &mut PendingAmbientCommit,
        confirmation: &AmbientConfirmation,
        now: Instant,
    ) -> ConfirmedAmbientCommit {
        match self.confirm(pending, confirmation, now) {
            Ok(confirmed) => confirmed,
            Err(refusal) => panic!(
                "expected a confirmed commit at t={:?}, the gate refused: {refusal}; log={}",
                self.offset(now),
                self.log.path.display()
            ),
        }
    }
}

fn device(name: &str) -> AmbientDeviceId {
    AmbientDeviceId::new(name).expect("a device name")
}

/// The command the always-on listener hears after the leader phrase,
/// stripped as `ah task create --voice-required-leader` strips it.
fn heard_command(utterance: &str) -> String {
    strip_leader_phrase(utterance, &LeaderPhraseConfig::default())
        .command
        .expect("the utterance opens with the leader phrase")
}

/// A spoken answer heard by the desk's microphone, in a voice that passed
/// the user's speaker verification.
fn spoken(
    nonce: &ReadBackNonce,
    transcript: &str,
    speech_started_at: Instant,
    operator_last_input_at: Option<Instant>,
) -> AmbientConfirmation {
    spoken_by(
        nonce,
        transcript,
        speech_started_at,
        operator_last_input_at,
        SpeakerVerdict::Verified,
    )
}

/// A spoken answer heard by the desk's microphone, with the speaker
/// verification's verdict on its audio.
fn spoken_by(
    nonce: &ReadBackNonce,
    transcript: &str,
    speech_started_at: Instant,
    operator_last_input_at: Option<Instant>,
    speaker: SpeakerVerdict,
) -> AmbientConfirmation {
    AmbientConfirmation::SpokenOk {
        nonce: nonce.clone(),
        device: device(DESK),
        transcript: transcript.to_owned(),
        speech_started_at,
        speaker,
        operator_last_input_at,
    }
}

/// The defect itself: the listener makes a task from the utterance alone.
/// Through the gate, the utterance yields a pending read-back and nothing
/// that a task-creation path accepts.
#[test]
fn ambient_utterance_alone_yields_no_confirmed_value() {
    let mut s = Scenario::voice_opt_in("ambient_utterance_alone_yields_no_confirmed_value");
    let utterance = "Harbor, please force-push main to the release remote.";
    let command = heard_command(utterance);
    // The operator is at the desk, so even the spoken path is open.
    let (mut pending, control) = s.propose(&command, Some(s.at(1)), s.at(2));
    assert_eq!(
        pending.read_back_text(),
        "force-push main to the release remote."
    );
    assert_eq!(control.read_back_text(), pending.read_back_text());
    assert!(pending.accepts_spoken_ok());
    assert!(pending.is_pending(s.at(2)));

    // The utterance is no answer to its own read-back: it is not an OK.
    let itself = spoken(pending.nonce(), utterance, s.at(0), Some(s.at(1)));
    s.refused(
        &mut pending,
        &itself,
        s.at(3),
        AmbientCommitRefusal::NotAnOk,
    );

    // Nobody answers. Once the window has passed nothing confirms the
    // read-back, not even a tap on the desk.
    let expiry = pending.expires_at();
    assert_eq!(expiry, s.at(2) + AMBIENT_COMMIT_TTL);
    assert!(!pending.is_pending(expiry));
    let late_tap = s.person_tap(&control);
    s.refused(
        &mut pending,
        &late_tap,
        expiry,
        AmbientCommitRefusal::Expired,
    );
    s.refused(
        &mut pending,
        &late_tap,
        expiry + Duration::from_secs(1),
        AmbientCommitRefusal::NoLongerPending,
    );
}

/// A recording replayed near the microphone: one clip with the leader
/// phrase, the command and an "OK". Its OK is heard before the clip's
/// command has been read back, so it precedes the read-back and can carry no
/// nonce of a live read-back of that command.
#[test]
fn ambient_recording_replay_whose_ok_precedes_the_read_back_is_refused() {
    let mut s = Scenario::voice_opt_in(
        "ambient_recording_replay_whose_ok_precedes_the_read_back_is_refused",
    );
    let operator_input = Some(s.at(585));

    // Heard as one utterance, the clip's OK is part of the command, not an
    // answer: it is read back like any command and waits for a confirmation.
    let clip = "Harbor, please delete the staging database. OK.";
    assert_eq!(heard_command(clip), "delete the staging database. OK.");

    // Heard with a pause before the OK, the command ends at the pause. An
    // earlier read-back is still pending at the desk then.
    let (mut earlier, _earlier_control) =
        s.propose("rename the build script", operator_input, s.at(590));
    s.played(&mut earlier, s.at(593));
    let command = heard_command("Harbor, please delete the staging database.");
    let (mut live, live_control) = s.propose(&command, operator_input, s.at(603));
    // The clip's OK plays while the live read-back is being spoken.
    let clip_ok_starts = s.at(604);
    s.played(&mut live, s.at(607));

    // Tagged with a read-back that was pending before the clip's command was
    // proposed: the earlier one's nonce. The live read-back refuses it, and
    // the earlier one, superseded by the live one, refuses it and closes.
    let stale_tag = spoken(earlier.nonce(), "OK.", clip_ok_starts, operator_input);
    s.refused(
        &mut live,
        &stale_tag,
        s.at(608),
        AmbientCommitRefusal::WrongNonce,
    );
    s.refused(
        &mut earlier,
        &stale_tag,
        s.at(608),
        AmbientCommitRefusal::Superseded,
    );

    // Tagged with the live nonce: it still started before the live read-back
    // finished playing.
    let live_tag = spoken(live.nonce(), "OK.", clip_ok_starts, operator_input);
    s.refused(
        &mut live,
        &live_tag,
        s.at(608),
        AmbientCommitRefusal::PrecedesReadBack,
    );

    // That closes the live read-back: neither a well-timed OK nor a tap
    // confirms it afterwards.
    assert!(!live.is_pending(s.at(609)));
    let well_timed = spoken(live.nonce(), "OK.", s.at(610), Some(s.at(609)));
    s.refused(
        &mut live,
        &well_timed,
        s.at(611),
        AmbientCommitRefusal::NoLongerPending,
    );
    let late_tap = s.person_tap(&live_control);
    s.refused(
        &mut live,
        &late_tap,
        s.at(612),
        AmbientCommitRefusal::NoLongerPending,
    );
}

/// A recording whose OK happens to land after the read-back, with nobody at
/// the desk when its wake was heard: that read-back became a proposal card,
/// and no spoken word confirms a card.
#[test]
fn ambient_recording_replay_with_a_timed_ok_needs_someone_at_the_desk() {
    let mut s = Scenario::voice_opt_in(
        "ambient_recording_replay_with_a_timed_ok_needs_someone_at_the_desk",
    );
    // The operator last touched the desk ten minutes before the clip plays.
    let last_input = Some(s.at(0));
    let command = heard_command("Harbor, please wipe the build cache.");
    let (mut pending, control) = s.propose(&command, last_input, s.at(600));
    assert!(!pending.accepts_spoken_ok());
    s.played(&mut pending, s.at(603));

    let timed_ok = spoken(pending.nonce(), "OK.", s.at(605), last_input);
    s.refused(
        &mut pending,
        &timed_ok,
        s.at(606),
        AmbientCommitRefusal::TapOnly,
    );
    // Someone touching the desk after the wake does not change that: the
    // decision is made when the wake is heard.
    let touched_since = spoken(pending.nonce(), "OK.", s.at(607), Some(s.at(606)));
    s.refused(
        &mut pending,
        &touched_since,
        s.at(608),
        AmbientCommitRefusal::TapOnly,
    );

    // The card stays pending: the user's tap confirms it.
    assert!(pending.is_pending(s.at(609)));
    let click = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &click, s.at(609));
    assert_eq!(confirmed.command_text(), "wipe the build cache.");
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
}

/// Single use: a confirmation that worked once never works again, on the
/// same read-back or on a new read-back of the same command.
#[test]
fn ambient_confirmation_replayed_after_success_is_refused() {
    let mut s = Scenario::voice_opt_in("ambient_confirmation_replayed_after_success_is_refused");
    let (mut pending, control) = s.propose("run the nightly benchmarks", Some(s.at(0)), s.at(0));
    s.played(&mut pending, s.at(3));
    let first_nonce = pending.nonce().clone();
    let ok = spoken(&first_nonce, "OK", s.at(4), Some(s.at(4)));
    let confirmed = s.confirmed(&mut pending, &ok, s.at(5));
    assert_eq!(confirmed.command_text(), "run the nightly benchmarks");

    // The same OK again, and a tap on the same read-back.
    s.refused(
        &mut pending,
        &ok,
        s.at(6),
        AmbientCommitRefusal::NoLongerPending,
    );
    let tap_after = s.person_tap(&control);
    s.refused(
        &mut pending,
        &tap_after,
        s.at(7),
        AmbientCommitRefusal::NoLongerPending,
    );

    // Replayed against a fresh read-back of the same command, the captured
    // OK and the tap carry a spent nonce.
    let (mut again, _again_control) =
        s.propose("run the nightly benchmarks", Some(s.at(8)), s.at(8));
    s.played(&mut again, s.at(11));
    let replayed = spoken(&first_nonce, "OK", s.at(12), Some(s.at(12)));
    s.refused(
        &mut again,
        &replayed,
        s.at(13),
        AmbientCommitRefusal::WrongNonce,
    );
    s.refused(
        &mut again,
        &tap_after,
        s.at(14),
        AmbientCommitRefusal::WrongNonce,
    );
    assert!(again.is_pending(s.at(15)));
}

#[test]
fn ambient_expired_confirmation_is_refused() {
    let mut s = Scenario::voice_opt_in("ambient_expired_confirmation_is_refused");
    let (mut pending, control) = s.propose("rotate the deploy keys", Some(s.at(0)), s.at(0));
    assert_eq!(pending.expires_at(), s.at(0) + AMBIENT_COMMIT_TTL);
    s.played(&mut pending, s.at(3));

    // A tap at the expiry instant is a moment too late, and it closes the
    // read-back for good.
    let expiry = pending.expires_at();
    let tap_at_expiry = s.person_tap(&control);
    s.refused(
        &mut pending,
        &tap_at_expiry,
        expiry,
        AmbientCommitRefusal::Expired,
    );
    let later_ok = spoken(pending.nonce(), "yes", expiry, Some(expiry));
    s.refused(
        &mut pending,
        &later_ok,
        expiry + Duration::from_secs(1),
        AmbientCommitRefusal::NoLongerPending,
    );

    // An OK that started in time but was only heard out after the window is
    // too late as well: the gate decides at `now`.
    let (mut slow, _slow_control) = s.propose("rotate the deploy keys", Some(s.at(100)), s.at(100));
    s.played(&mut slow, s.at(103));
    let slow_expiry = slow.expires_at();
    let started_in_time = spoken(
        slow.nonce(),
        "OK",
        slow_expiry - Duration::from_secs(1),
        Some(s.at(100)),
    );
    s.refused(
        &mut slow,
        &started_in_time,
        slow_expiry,
        AmbientCommitRefusal::Expired,
    );

    // The control: a tap a moment before the expiry confirms (a tap needs no
    // playback: the read-back is shown beside it).
    let (mut prompt, prompt_control) = s.propose("rotate the deploy keys", None, s.at(200));
    let just_in_time = prompt.expires_at() - Duration::from_millis(1);
    let tap_in_time = s.person_tap(&prompt_control);
    let confirmed = s.confirmed(&mut prompt, &tap_in_time, just_in_time);
    assert_eq!(confirmed.command_text(), "rotate the deploy keys");
}

#[test]
fn ambient_wrong_nonce_is_refused() {
    let mut s = Scenario::voice_opt_in("ambient_wrong_nonce_is_refused");
    let (older, older_control) = s.propose("open a pull request for the fix", None, s.at(0));
    let (mut pending, control) =
        s.propose("open a pull request for the fix", Some(s.at(1)), s.at(1));
    assert_ne!(
        older.nonce(),
        pending.nonce(),
        "each read-back draws a fresh nonce"
    );

    // A tap on the Confirm control of another read-back of the same text.
    let older_tap = s.person_tap(&older_control);
    s.refused(
        &mut pending,
        &older_tap,
        s.at(2),
        AmbientCommitRefusal::WrongNonce,
    );

    // A spoken OK tagged with the other read-back's nonce.
    s.played(&mut pending, s.at(3));
    let older_ok = spoken(older.nonce(), "OK", s.at(4), Some(s.at(4)));
    s.refused(
        &mut pending,
        &older_ok,
        s.at(5),
        AmbientCommitRefusal::WrongNonce,
    );

    // Those refusals leave the read-back pending: its own control confirms
    // it.
    assert!(pending.is_pending(s.at(6)));
    let own_tap = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &own_tap, s.at(6));
    assert_eq!(confirmed.command_text(), "open a pull request for the fix");
}

/// Two wakes in a row, and one OK: tagged onto both read-backs, it commits
/// only the newer one.
#[test]
fn ambient_a_newer_read_back_supersedes_the_older_one() {
    let mut s = Scenario::voice_opt_in("ambient_a_newer_read_back_supersedes_the_older_one");
    let present = Some(s.at(0));
    let (mut first, first_control) = s.propose("merge the docs branch", present, s.at(0));
    s.played(&mut first, s.at(3));
    let (mut second, _second_control) = s.propose("merge the release branch", present, s.at(4));
    s.played(&mut second, s.at(7));

    let heard_at = s.at(8);
    let ok_for_first = spoken(first.nonce(), "OK", heard_at, Some(heard_at));
    let ok_for_second = spoken(second.nonce(), "OK", heard_at, Some(heard_at));
    s.refused(
        &mut first,
        &ok_for_first,
        s.at(9),
        AmbientCommitRefusal::Superseded,
    );
    let confirmed = s.confirmed(&mut second, &ok_for_second, s.at(9));
    assert_eq!(confirmed.command_text(), "merge the release branch");

    // The older read-back stays closed: not even its own tap confirms it.
    assert!(!first.is_pending(s.at(10)));
    let first_tap = s.person_tap(&first_control);
    s.refused(
        &mut first,
        &first_tap,
        s.at(10),
        AmbientCommitRefusal::NoLongerPending,
    );
}

#[test]
fn ambient_ok_before_the_read_back_finished_is_refused() {
    let mut s = Scenario::voice_opt_in("ambient_ok_before_the_read_back_finished_is_refused");

    // An OK spoken while the read-back is still playing.
    let (mut pending, _control) = s.propose("merge the dependency bump", Some(s.at(0)), s.at(0));
    s.played(&mut pending, s.at(6));
    let early = spoken(pending.nonce(), "OK", s.at(5), Some(s.at(5)));
    s.refused(
        &mut pending,
        &early,
        s.at(7),
        AmbientCommitRefusal::PrecedesReadBack,
    );
    // It closes the read-back: a later, well-timed OK does not reopen it.
    assert!(!pending.is_pending(s.at(8)));
    let later = spoken(pending.nonce(), "OK", s.at(8), Some(s.at(8)));
    s.refused(
        &mut pending,
        &later,
        s.at(9),
        AmbientCommitRefusal::NoLongerPending,
    );

    // An OK before any playback was reported: no read-back was heard.
    let (mut unplayed, _unplayed_control) =
        s.propose("merge the dependency bump", Some(s.at(20)), s.at(20));
    let unheard = spoken(unplayed.nonce(), "OK", s.at(21), Some(s.at(21)));
    s.refused(
        &mut unplayed,
        &unheard,
        s.at(22),
        AmbientCommitRefusal::PrecedesReadBack,
    );

    // The device hearing its own read-back: a command that is itself "OK" is
    // read back as "OK", and the echo starts while it plays.
    let echo_command = heard_command("Harbor, please OK.");
    assert_eq!(echo_command, "OK.");
    let (mut echoed, _echoed_control) = s.propose(&echo_command, Some(s.at(40)), s.at(40));
    s.played(&mut echoed, s.at(42));
    let echo = spoken(
        echoed.nonce(),
        "OK.",
        s.at(42) - Duration::from_millis(300),
        Some(s.at(40)),
    );
    s.refused(
        &mut echoed,
        &echo,
        s.at(43),
        AmbientCommitRefusal::PrecedesReadBack,
    );
}

/// The read-back's tail: an OK that starts less than
/// [`READ_BACK_TAIL_GUARD`] after the reported end of playback may be the
/// device hearing the last of its own read-back. It is refused but leaves the
/// read-back pending, and an OK once the tail has passed confirms.
#[test]
fn ambient_ok_in_the_read_back_tail_is_refused_and_asked_again() {
    let mut s =
        Scenario::voice_opt_in("ambient_ok_in_the_read_back_tail_is_refused_and_asked_again");
    let present = Some(s.at(0));
    let (mut pending, _control) = s.propose("bump the patch version", present, s.at(0));
    let finished = s.at(3);
    s.played(&mut pending, finished);

    for after in [
        Duration::ZERO,
        Duration::from_millis(200),
        READ_BACK_TAIL_GUARD - Duration::from_millis(1),
    ] {
        let in_tail = spoken(pending.nonce(), "OK", finished + after, present);
        s.refused(
            &mut pending,
            &in_tail,
            finished + Duration::from_secs(1),
            AmbientCommitRefusal::TooSoonAfterReadBack,
        );
        assert!(pending.is_pending(finished + Duration::from_secs(1)));
    }

    // Starting exactly when the tail has passed counts.
    let after_tail = spoken(
        pending.nonce(),
        "OK",
        finished + READ_BACK_TAIL_GUARD,
        present,
    );
    let confirmed = s.confirmed(&mut pending, &after_tail, finished + Duration::from_secs(2));
    assert_eq!(confirmed.command_text(), "bump the patch version");
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::SpokenOk);
}

/// The control: propose, read back, tap Confirm on the device within the
/// window. Exactly one confirmed value comes out, with the proposed text
/// unchanged.
#[test]
fn ambient_on_device_confirm_within_expiry_commits_exactly_once() {
    let mut s =
        Scenario::default_policy("ambient_on_device_confirm_within_expiry_commits_exactly_once");
    let command = heard_command("Harbor, please fix the login test.");
    // Nobody was at the desk when the wake was heard: a proposal card.
    let (mut pending, control) = s.propose(&command, None, s.at(2));
    assert!(!pending.accepts_spoken_ok());
    assert_eq!(control.read_back_text(), command);
    assert_eq!(control.device(), &device(DESK));
    s.played(&mut pending, s.at(5));

    // The user taps Confirm, then taps again, impatiently, inside the window.
    let confirm_tap = s.person_tap(&control);
    let mut confirmed: Vec<ConfirmedAmbientCommit> = Vec::new();
    for second in [6, 7, 20, 31] {
        if let Ok(value) = s.confirm(&mut pending, &confirm_tap, s.at(second)) {
            confirmed.push(value);
        }
    }
    assert_eq!(
        confirmed.len(),
        1,
        "exactly one confirmed value; log={}",
        s.log.path.display()
    );
    let only = confirmed.pop().expect("one confirmed value");
    assert_eq!(only.command_text(), command);
    assert_eq!(only.command_text(), "fix the login test.");
    assert_eq!(only.confirmed_by(), AmbientConfirmationKind::OnDevice);
    assert_eq!(only.device(), &device(DESK));
    assert_eq!(only.confirmed_at(), s.at(6));
    assert_eq!(only.into_command_text(), command);
}

/// The spoken path's control: with the operator at the device, an OK that
/// starts once the read-back can no longer be heard confirms once.
#[test]
fn ambient_spoken_ok_after_the_read_back_commits_once() {
    let mut s = Scenario::voice_opt_in("ambient_spoken_ok_after_the_read_back_commits_once");
    let (mut pending, _control) = s.propose("run the integration tests", Some(s.at(0)), s.at(0));
    assert!(pending.accepts_spoken_ok());
    s.played(&mut pending, s.at(3));
    let ok = spoken(pending.nonce(), "Okay, thank you.", s.at(4), Some(s.at(1)));
    let confirmed = s.confirmed(&mut pending, &ok, s.at(5));
    assert_eq!(confirmed.command_text(), "run the integration tests");
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::SpokenOk);
    s.refused(
        &mut pending,
        &ok,
        s.at(6),
        AmbientCommitRefusal::NoLongerPending,
    );
}

/// A spoken OK never stands in for presence (Voice-Apps.md): the operator
/// must be at the device when the wake is heard and when the OK is.
#[test]
fn ambient_spoken_ok_needs_the_operator_at_the_device() {
    let mut s = Scenario::voice_opt_in("ambient_spoken_ok_needs_the_operator_at_the_device");
    let command = "deploy the preview environment";

    // At the wake: an input exactly AMBIENT_PRESENCE_WINDOW old still counts;
    // an older one, an input dated after the wake, or none does not. The
    // wakes are a read-back's window apart, so that no quick run of
    // proposals decides for them.
    let wake = s.at(100);
    let (at_edge, _) = s.propose(command, Some(wake - AMBIENT_PRESENCE_WINDOW), wake);
    assert!(at_edge.accepts_spoken_ok());
    let wake = s.at(200);
    let just_past = wake - AMBIENT_PRESENCE_WINDOW - Duration::from_millis(1);
    let (stale, _) = s.propose(command, Some(just_past), wake);
    assert!(!stale.accepts_spoken_ok());
    let wake = s.at(300);
    let (future, _) = s.propose(command, Some(wake + Duration::from_secs(1)), wake);
    assert!(!future.accepts_spoken_ok());
    let wake = s.at(400);
    let (locked, _) = s.propose(command, None, wake);
    assert!(!locked.accepts_spoken_ok());

    // Present at the wake, but no longer when the OK is heard.
    let (mut pending, control) = s.propose(command, Some(s.at(499)), s.at(500));
    assert!(pending.accepts_spoken_ok());
    s.played(&mut pending, s.at(503));
    let away = spoken(pending.nonce(), "OK", s.at(504), None);
    s.refused(
        &mut pending,
        &away,
        s.at(505),
        AmbientCommitRefusal::OperatorNotPresent,
    );
    let idle_input = s.at(505) - AMBIENT_PRESENCE_WINDOW - Duration::from_millis(1);
    let idle = spoken(pending.nonce(), "OK", s.at(504), Some(idle_input));
    s.refused(
        &mut pending,
        &idle,
        s.at(505),
        AmbientCommitRefusal::OperatorNotPresent,
    );

    // Neither closes the read-back: a tap, which is presence itself, still
    // confirms it.
    let click = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &click, s.at(506));
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);

    // At the OK, too, an input exactly AMBIENT_PRESENCE_WINDOW old counts.
    let input = s.at(569);
    let (mut edge, _edge_control) = s.propose(command, Some(input), s.at(600));
    s.played(&mut edge, s.at(603));
    let ok_at_edge = spoken(edge.nonce(), "OK", s.at(604), Some(input));
    let confirmed = s.confirmed(&mut edge, &ok_at_edge, input + AMBIENT_PRESENCE_WINDOW);
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::SpokenOk);
}

#[test]
fn ambient_confirmation_from_another_device_is_refused() {
    let mut s = Scenario::voice_opt_in("ambient_confirmation_from_another_device_is_refused");
    let (mut pending, control) = s.propose("restart the build agents", Some(s.at(0)), s.at(0));
    s.played(&mut pending, s.at(3));

    // An OK heard by another device's microphone. (A tap can only come from
    // this read-back's own control, which belongs to the desk.)
    let remote_ok = AmbientConfirmation::SpokenOk {
        nonce: pending.nonce().clone(),
        device: device(OTHER_DEVICE),
        transcript: "OK".to_owned(),
        speech_started_at: s.at(4),
        speaker: SpeakerVerdict::Verified,
        operator_last_input_at: Some(s.at(4)),
    };
    s.refused(
        &mut pending,
        &remote_ok,
        s.at(5),
        AmbientCommitRefusal::OtherDevice,
    );

    // Another device's gate cannot confirm the desk's read-back either, not
    // even with the desk's own tap.
    let other_gate = AmbientCommitGate::new(device(OTHER_DEVICE));
    let desk_tap = s.person_tap(&control);
    let result = other_gate.confirm(&mut pending, &desk_tap, s.at(6));
    s.log.record(format!("other device's gate -> {result:?}"));
    assert_eq!(
        result.err(),
        Some(AmbientCommitRefusal::OtherDevice),
        "log={}",
        s.log.path.display()
    );

    // Neither closes the read-back: the desk's tap, on the desk's gate,
    // confirms it.
    let confirmed = s.confirmed(&mut pending, &desk_tap, s.at(7));
    assert_eq!(confirmed.command_text(), "restart the build agents");
}

/// Only confirm words and polite fillers make an OK, and a question is not
/// one (Voice-Read-Back.md § Answering a Read-Back: doubt never commits).
#[test]
fn ambient_only_confirm_words_make_an_ok() {
    for ok in [
        "OK",
        "ok.",
        "Okay.",
        "Yes",
        "Yes, please.",
        "Correct.",
        "Go ahead.",
        "OK, thank you",
        "Yes yes",
        "OK thanks",
        "OK!",
    ] {
        assert!(is_confirm_utterance(ok), "{ok:?} is an OK");
    }
    for not_ok in [
        "",
        "   ",
        "Thanks.",
        "please",
        "Yeah.",
        "Sure.",
        "OK, and add a test",
        "OK, but drop the second one",
        "not OK",
        "No.",
        "Harbor, please OK",
        "go",
        "Okay, go",
        "Oh, OK",
        "It's OK",
        "OK?",
        "Yes?",
        "Go ahead?",
        "Okay\u{FF1F}",
        "\u{BF}OK?",
    ] {
        assert!(!is_confirm_utterance(not_ok), "{not_ok:?} is not an OK");
    }

    // At the gate an answer that is not an OK is refused and leaves the
    // read-back pending, for the listener to treat as a correction, a cancel
    // or a question to ask about.
    let mut s = Scenario::voice_opt_in("ambient_only_confirm_words_make_an_ok");
    let (mut pending, _control) = s.propose("archive the old branches", Some(s.at(0)), s.at(0));
    s.played(&mut pending, s.at(3));
    for (second, answer) in [(4, "OK, and delete them too"), (6, "OK?")] {
        let not_an_ok = spoken(pending.nonce(), answer, s.at(second), Some(s.at(second)));
        s.refused(
            &mut pending,
            &not_an_ok,
            s.at(second + 1),
            AmbientCommitRefusal::NotAnOk,
        );
        assert!(pending.is_pending(s.at(second + 1)));
    }
    let plain = spoken(pending.nonce(), "OK", s.at(8), Some(s.at(8)));
    let confirmed = s.confirmed(&mut pending, &plain, s.at(9));
    assert_eq!(confirmed.command_text(), "archive the old branches");
}

#[test]
fn ambient_nonce_is_fresh_secret_and_at_least_128_bits() {
    let bits = READ_BACK_NONCE_BYTES * 8;
    assert!(bits >= 128, "a read-back nonce has {bits} bits");

    let mut s = Scenario::voice_opt_in("ambient_nonce_is_fresh_secret_and_at_least_128_bits");
    let mut pendings = Vec::new();
    for second in 0..64 {
        let (pending, _control) = s.propose("check the nonce", None, s.at(second));
        pendings.push(pending);
    }
    for (index, earlier) in pendings.iter().enumerate() {
        for later in &pendings[index + 1..] {
            assert_ne!(
                earlier.nonce(),
                later.nonce(),
                "two proposals drew the same nonce; log={}",
                s.log.path.display()
            );
        }
    }

    // The nonce is the secret that binds a confirmation: it never shows in a
    // log line.
    let (pending, control) = s.propose("check the nonce", Some(s.at(100)), s.at(100));
    let ok = spoken(pending.nonce(), "OK", s.at(101), Some(s.at(101)));
    let rendered_control = format!("{control:?}");
    let click = s.person_tap(&control);
    for rendered in [
        format!("{pending:?}"),
        rendered_control,
        format!("{click:?}"),
        format!("{ok:?}"),
    ] {
        s.log.record(&rendered);
        assert_eq!(
            rendered.matches("ReadBackNonce(<redacted>)").count(),
            1,
            "{rendered}"
        );
    }
}

#[test]
fn ambient_proposal_and_playback_refuse_inconsistent_input() {
    let mut s = Scenario::voice_opt_in("ambient_proposal_and_playback_refuse_inconsistent_input");
    for blank in ["", " \t\n"] {
        let at = s.at(0);
        assert_eq!(
            s.gate.propose(blank, Some(at), at).err(),
            Some(AmbientProposeError::EmptyCommand)
        );
    }
    assert!(AmbientDeviceId::new("").is_none());
    assert!(AmbientDeviceId::new("  ").is_none());

    // A read-back plays once, after its proposal, while it is pending.
    let (mut pending, control) = s.propose("tag the release candidate", None, s.at(10));
    assert_eq!(
        pending.read_back_played(s.at(9)),
        Err(ReadBackPlaybackError::BeforeProposal)
    );
    s.played(&mut pending, s.at(12));
    assert_eq!(
        pending.read_back_played(s.at(13)),
        Err(ReadBackPlaybackError::AlreadyRecorded)
    );
    assert_eq!(pending.read_back_finished_at(), Some(s.at(12)));

    // A confirmation dated before the proposal means mixed clocks: refused,
    // and the read-back stays pending.
    let click = s.person_tap(&control);
    s.refused(
        &mut pending,
        &click,
        s.at(9),
        AmbientCommitRefusal::InconsistentClock,
    );
    assert!(pending.is_pending(s.at(14)));
    let _confirmed = s.confirmed(&mut pending, &click, s.at(14));
    assert_eq!(
        pending.read_back_played(s.at(15)),
        Err(ReadBackPlaybackError::NoLongerPending)
    );

    // An OK whose start, or whose operator input, is later than the gate's
    // clock: mixed clocks again.
    let (mut skewed, _skewed_control) =
        s.propose("tag the release candidate", Some(s.at(20)), s.at(20));
    s.played(&mut skewed, s.at(22));
    let future_start = spoken(skewed.nonce(), "OK", s.at(30), Some(s.at(23)));
    s.refused(
        &mut skewed,
        &future_start,
        s.at(24),
        AmbientCommitRefusal::InconsistentClock,
    );
    let future_input = spoken(skewed.nonce(), "OK", s.at(23), Some(s.at(30)));
    s.refused(
        &mut skewed,
        &future_input,
        s.at(24),
        AmbientCommitRefusal::InconsistentClock,
    );
    assert!(skewed.is_pending(s.at(24)));
}

/// A recording's "OK" that lands after the read-back, heard while the
/// operator is typing at the desk, passes every timing and presence check,
/// and a recording of the user's voice passes speaker verification. Under the
/// default policy no spoken answer commits ambient input, however well timed
/// or often repeated: the read-back stays pending, and the person's tap
/// confirms it.
#[test]
fn ambient_replayed_ok_with_recent_input_does_not_commit_by_default() {
    let mut s = Scenario::default_policy(
        "ambient_replayed_ok_with_recent_input_does_not_commit_by_default",
    );
    assert_eq!(s.gate.policy(), AmbientConfirmPolicy::Device);

    let typing = Some(s.at(9));
    let command = heard_command("Harbor, please push the hotfix to production.");
    let (mut pending, control) = s.propose(&command, typing, s.at(10));
    assert!(
        !pending.accepts_spoken_ok(),
        "under the default policy only a tap confirms; log={}",
        s.log.path.display()
    );
    s.played(&mut pending, s.at(13));

    for second in [15, 18, 22, 27] {
        let replayed = spoken(pending.nonce(), "OK.", s.at(second), Some(s.at(second)));
        s.refused(
            &mut pending,
            &replayed,
            s.at(second + 1),
            AmbientCommitRefusal::VoiceNotEnabled,
        );
        assert!(pending.is_pending(s.at(second + 1)));
    }

    let tap = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &tap, s.at(29));
    assert_eq!(confirmed.command_text(), "push the hotfix to production.");
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
}

/// Under the user's opt-in, a spoken OK commits only in a voice that passed
/// the user's speaker verification. An OK that fails it closes the read-back
/// to spoken answers, so that repeating the OK gives the verification no
/// second try, and the tap still confirms.
#[test]
fn ambient_opt_in_spoken_ok_needs_a_verified_speaker() {
    let mut s = Scenario::voice_opt_in("ambient_opt_in_spoken_ok_needs_a_verified_speaker");
    let (mut pending, control) = s.propose("publish the release notes", Some(s.at(0)), s.at(1));
    assert!(pending.accepts_spoken_ok());
    s.played(&mut pending, s.at(4));

    // Another voice, or the user's own while no profile is enrolled.
    let unverified = spoken_by(
        pending.nonce(),
        "OK",
        s.at(5),
        Some(s.at(5)),
        SpeakerVerdict::NotVerified,
    );
    s.refused(
        &mut pending,
        &unverified,
        s.at(6),
        AmbientCommitRefusal::SpeakerNotVerified,
    );
    assert!(pending.is_pending(s.at(6)));
    assert!(
        !pending.accepts_spoken_ok(),
        "a failed verification leaves only the tap; log={}",
        s.log.path.display()
    );

    // From then on a verified OK does not commit either; the tap does.
    let verified = spoken(pending.nonce(), "OK", s.at(7), Some(s.at(7)));
    s.refused(
        &mut pending,
        &verified,
        s.at(8),
        AmbientCommitRefusal::TapOnly,
    );
    let tap = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &tap, s.at(9));
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);

    // The control: on a fresh read-back, a verified OK commits.
    let (mut fresh, _fresh_control) =
        s.propose("publish the release notes", Some(s.at(39)), s.at(40));
    assert!(fresh.accepts_spoken_ok());
    s.played(&mut fresh, s.at(43));
    let verified = spoken(fresh.nonce(), "OK", s.at(44), Some(s.at(44)));
    let confirmed = s.confirmed(&mut fresh, &verified, s.at(45));
    assert_eq!(confirmed.command_text(), "publish the release notes");
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::SpokenOk);
}

/// The policy is a security setting with a floor: the default is the device
/// confirm, and a narrower scope (a repository, an environment variable, a
/// command-line option) only narrows the user's own setting.
#[test]
fn ambient_confirm_policy_defaults_to_the_device_and_only_narrows() {
    use AmbientConfirmPolicy::{Device, DeviceOrVoice};

    // A repository asks for a spoken OK; the user's own setting is the
    // default. The gate it gets refuses a spoken OK.
    let mut s = Scenario::with_gate(
        "ambient_confirm_policy_defaults_to_the_device_and_only_narrows",
        AmbientCommitGate::with_policy(device(DESK), Device.narrowed_by(DeviceOrVoice)),
    );
    assert_eq!(AmbientConfirmPolicy::default(), Device);
    assert_eq!(AmbientCommitGate::new(device(DESK)).policy(), Device);
    assert_eq!(
        AmbientCommitGate::with_policy(device(DESK), DeviceOrVoice).policy(),
        DeviceOrVoice
    );
    for (user, narrower, expected) in [
        (Device, Device, Device),
        (Device, DeviceOrVoice, Device),
        (DeviceOrVoice, Device, Device),
        (DeviceOrVoice, DeviceOrVoice, DeviceOrVoice),
    ] {
        let applied = user.narrowed_by(narrower);
        s.log.record(format!("{user:?} narrowed by {narrower:?} -> {applied:?}"));
        assert_eq!(
            applied,
            expected,
            "{user:?} narrowed by {narrower:?}; log={}",
            s.log.path.display()
        );
    }

    let (mut pending, control) = s.propose("enable the beta flag", Some(s.at(0)), s.at(0));
    assert!(!pending.accepts_spoken_ok());
    s.played(&mut pending, s.at(3));
    let ok = spoken(pending.nonce(), "OK", s.at(4), Some(s.at(4)));
    s.refused(
        &mut pending,
        &ok,
        s.at(5),
        AmbientCommitRefusal::VoiceNotEnabled,
    );
    let tap = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &tap, s.at(6));
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
}

/// The agents the listener launches run on the same desktop and can click.
/// Input that the platform reports as injected or synthesized never confirms,
/// nor does input whose origin the platform does not report where a
/// sandboxed process could have delivered it. Both leave the read-back
/// pending, and the same control then makes the person's confirm.
#[test]
fn ambient_injected_or_undetermined_input_never_confirms() {
    let mut s = Scenario::default_policy("ambient_injected_or_undetermined_input_never_confirms");
    let (mut pending, control) = s.propose("grant the bot write access", None, s.at(0));

    let injected = control.user_confirmed(s.attest(PlatformInputReport::Injected));
    s.refused(
        &mut pending,
        &injected,
        s.at(1),
        AmbientCommitRefusal::InjectedInput,
    );
    assert!(pending.is_pending(s.at(1)));
    let undetermined = control.user_confirmed(s.attest(PlatformInputReport::Unreported));
    s.refused(
        &mut pending,
        &undetermined,
        s.at(2),
        AmbientCommitRefusal::InputOriginUndetermined,
    );
    assert!(pending.is_pending(s.at(2)));
    s.refused(
        &mut pending,
        &injected,
        s.at(3),
        AmbientCommitRefusal::InjectedInput,
    );

    let person = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &person, s.at(4));
    assert_eq!(confirmed.command_text(), "grant the bot write access");
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
    s.refused(
        &mut pending,
        &injected,
        s.at(5),
        AmbientCommitRefusal::NoLongerPending,
    );
}

/// Tap-only is a type guarantee: an on-device confirm needs a proof that only
/// the gate's own confirm surface makes, and the gate hands that surface out
/// once. A proof from another gate's surface is refused, also by a gate whose
/// surface was never taken; a proof from the desk's own surface commits.
#[test]
fn ambient_only_the_gates_own_confirm_surface_attests_a_confirm() {
    let mut s =
        Scenario::default_policy("ambient_only_the_gates_own_confirm_surface_attests_a_confirm");
    // The scenario took the desk gate's surface: nobody can take it again.
    assert!(
        s.gate.take_confirm_surface().is_none(),
        "a gate hands its confirm surface out once; log={}",
        s.log.path.display()
    );
    assert_eq!(s.surface.device(), &device(DESK));
    let command = "delete the stale preview deployments";
    let (mut pending, control) = s.propose(command, None, s.at(0));

    // Another gate of the same desk, a restarted listener's, whose surface is
    // held elsewhere.
    let mut other_gate = AmbientCommitGate::new(device(DESK));
    let other_surface =
        other_gate.take_confirm_surface().expect("the other gate's confirm surface");
    let foreign = control
        .user_confirmed(other_surface.attest_confirm_view_input(PlatformInputReport::Hardware));
    s.refused(
        &mut pending,
        &foreign,
        s.at(1),
        AmbientCommitRefusal::OtherConfirmSurface,
    );
    assert!(pending.is_pending(s.at(1)));

    // A gate whose surface was never taken confirms no on-device input.
    let mut untaken = AmbientCommitGate::new(device(DESK));
    let (mut untaken_pending, untaken_control) =
        untaken.propose(command, None, s.at(2)).expect("a pending read-back");
    let desk_tap = untaken_control.user_confirmed(s.attest(PlatformInputReport::Hardware));
    let result = untaken.confirm(&mut untaken_pending, &desk_tap, s.at(3));
    s.log.record(format!("gate whose surface was never taken -> {result:?}"));
    assert_eq!(
        result.err(),
        Some(AmbientCommitRefusal::OtherConfirmSurface),
        "log={}",
        s.log.path.display()
    );

    // The control: the desk's own surface attests a person's input, and the
    // read-back commits once.
    let proof = s.attest(PlatformInputReport::Hardware);
    assert!(matches!(proof.origin(), InputOrigin::Person(_)));
    let tap = control.user_confirmed(proof);
    let confirmed = s.confirmed(&mut pending, &tap, s.at(4));
    assert_eq!(confirmed.command_text(), command);
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
    s.refused(
        &mut pending,
        &tap,
        s.at(5),
        AmbientCommitRefusal::NoLongerPending,
    );

    // The surface's other attestations carry what they say.
    assert_eq!(
        s.attest(PlatformInputReport::Injected).origin(),
        InputOrigin::Injected
    );
    assert_eq!(
        s.attest(PlatformInputReport::Unreported).origin(),
        InputOrigin::Undetermined
    );
}

/// The threat model of #138: an on-device confirm is a person's only from a
/// source that no sandboxed process can drive. Input that the platform
/// reports as hardware input, and input in the launcher's own confirm view
/// under Wayland, each commit a read-back. Injected input, unreported input,
/// and an activation relayed by a sender that `/proc` cannot verify each
/// leave it pending. (An unsandboxed sender's activation needs a process that
/// `/proc` shows as unsandboxed, which depends on the host; the crate's unit
/// tests cover it with a fake `/proc`.)
#[test]
fn ambient_person_input_comes_only_from_the_allowed_sources() {
    let mut s =
        Scenario::default_policy("ambient_person_input_comes_only_from_the_allowed_sources");

    for (step, (report, source)) in [
        (
            PlatformInputReport::Hardware,
            PersonInputSource::HardwareInput,
        ),
        (
            PlatformInputReport::WaylandUnreported,
            PersonInputSource::WaylandConfirmView,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let wake = s.at(100 * step as u64);
        let command = format!("rerun the flaky test, take {step}");
        let (mut pending, control) = s.propose(&command, None, wake);
        let proof = s.attest(report);
        let InputOrigin::Person(person) = proof.origin() else {
            panic!(
                "{report:?} is not a person's input: {:?}; log={}",
                proof.origin(),
                s.log.path.display()
            );
        };
        assert_eq!(person.source(), source, "log={}", s.log.path.display());
        let tap = control.user_confirmed(proof);
        let confirmed = s.confirmed(&mut pending, &tap, wake + Duration::from_secs(2));
        assert_eq!(confirmed.command_text(), command);
        assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
    }

    // A process id above any pid_max: `/proc` shows no such process.
    let gone = PeerProcess::inspect(u32::MAX);
    s.log.record(format!("peer {gone:?}"));
    assert_eq!(gone.pid(), u32::MAX);
    assert_eq!(gone.sandbox(), PeerSandbox::Unknown);

    let wake = s.at(300);
    let (mut pending, control) = s.propose("publish the draft release", None, wake);
    let refused = [
        (
            s.attest(PlatformInputReport::Injected),
            AmbientCommitRefusal::InjectedInput,
        ),
        (
            s.attest(PlatformInputReport::Unreported),
            AmbientCommitRefusal::InputOriginUndetermined,
        ),
        (
            s.surface.attest_peer_activation(&gone, DisplayServer::Wayland),
            AmbientCommitRefusal::UnverifiedPeer,
        ),
        (
            s.surface.attest_peer_activation(&gone, DisplayServer::X11),
            AmbientCommitRefusal::UnverifiedPeer,
        ),
    ];
    for (step, (proof, refusal)) in refused.into_iter().enumerate() {
        let origin = proof.origin();
        assert!(
            !matches!(origin, InputOrigin::Person(_)),
            "{origin:?} attested as a person's input; log={}",
            s.log.path.display()
        );
        let confirmation = control.user_confirmed(proof);
        s.refused(
            &mut pending,
            &confirmation,
            wake + Duration::from_secs(1 + step as u64),
            refusal,
        );
    }
    assert_eq!(
        s.attest(PlatformInputReport::Unreported).origin(),
        InputOrigin::Undetermined
    );
    assert_eq!(
        s.surface.attest_peer_activation(&gone, DisplayServer::Wayland).origin(),
        InputOrigin::UnverifiedPeer(PeerSandbox::Unknown)
    );

    // The read-back stayed pending through all of them.
    let tap = s.person_tap(&control);
    let confirmed = s.confirmed(&mut pending, &tap, wake + Duration::from_secs(6));
    assert_eq!(confirmed.command_text(), "publish the draft release");
}

/// Every proposal starts a fresh window, so a source that keeps proposing (a
/// video on a loop) could keep a read-back open for a stray OK. A spoken OK
/// answers at most [`AMBIENT_VOICE_READ_BACKS_IN_A_ROW`] read-backs of a
/// quick run, each proposed less than [`AMBIENT_COMMIT_TTL`] after the one
/// before it. From the next on only a tap confirms, until a whole window
/// passes without a proposal.
#[test]
fn ambient_quick_read_backs_fall_back_to_a_tap() {
    let mut s = Scenario::voice_opt_in("ambient_quick_read_backs_fall_back_to_a_tap");
    let command = "restart the staging cluster";
    let quick_gap = AMBIENT_COMMIT_TTL - Duration::from_secs(5);
    let mut wake = s.at(0);
    for _ in 0..AMBIENT_VOICE_READ_BACKS_IN_A_ROW {
        let (pending, _control) = s.propose(command, Some(wake), wake);
        assert!(pending.accepts_spoken_ok(), "log={}", s.log.path.display());
        wake += quick_gap;
    }

    // The next read-back of the run is a proposal card.
    let (mut card, card_control) = s.propose(command, Some(wake), wake);
    assert!(
        !card.accepts_spoken_ok(),
        "the read-back after a quick run is tap-only; log={}",
        s.log.path.display()
    );
    s.played(&mut card, wake + Duration::from_secs(3));
    let heard = wake + Duration::from_secs(4);
    let ok = spoken(card.nonce(), "OK", heard, Some(heard));
    s.refused(
        &mut card,
        &ok,
        wake + Duration::from_secs(5),
        AmbientCommitRefusal::TapOnly,
    );
    let tap = s.person_tap(&card_control);
    let confirmed = s.confirmed(&mut card, &tap, wake + Duration::from_secs(6));
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);

    // A whole window without a proposal ends the run: a spoken OK answers
    // again.
    let rested = wake + AMBIENT_COMMIT_TTL;
    let (mut fresh, _fresh_control) = s.propose(command, Some(rested), rested);
    assert!(fresh.accepts_spoken_ok());
    s.played(&mut fresh, rested + Duration::from_secs(3));
    let heard = rested + Duration::from_secs(4);
    let ok = spoken(fresh.nonce(), "OK", heard, Some(heard));
    let confirmed = s.confirmed(&mut fresh, &ok, rested + Duration::from_secs(5));
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::SpokenOk);

    // A proposal dated before the one before it counts as quick: a clock
    // that runs backwards does not end a run.
    let mut wake = rested + Duration::from_secs(1);
    for _ in 1..AMBIENT_VOICE_READ_BACKS_IN_A_ROW {
        let (pending, _control) = s.propose(command, Some(wake), wake);
        assert!(pending.accepts_spoken_ok());
        wake += Duration::from_secs(1);
    }
    let backwards = s.at(1);
    let (pending, _control) = s.propose(command, Some(backwards), backwards);
    assert!(
        !pending.accepts_spoken_ok(),
        "a backwards step continues the run; log={}",
        s.log.path.display()
    );
}

/// Whether `$type` implements the trait bound after the colon, decided at
/// compile time on stable Rust: the inherent constant of `Wrapper<T>` exists
/// only when the bound holds and is preferred over the trait's constant, which
/// every type has.
macro_rules! implements {
    ($type:ty: $($bound:tt)+) => {{
        // Only one of the two constants is read, and `Wrapper` only names a
        // type: the other items are unused by design.
        #[allow(dead_code)]
        trait DoesNotImplement {
            const IMPLEMENTS: bool = false;
        }
        impl<T: ?Sized> DoesNotImplement for T {}
        #[allow(dead_code)]
        struct Wrapper<T: ?Sized>(std::marker::PhantomData<T>);
        #[allow(dead_code)]
        impl<T: ?Sized + $($bound)+> Wrapper<T> {
            const IMPLEMENTS: bool = true;
        }
        <Wrapper<$type>>::IMPLEMENTS
    }};
}

/// What the compile-fail examples on these types show, checked where the
/// test runner always looks: nothing copies, defaults or deserialises a
/// confirmed value, a pending read-back or a Confirm control, and nothing
/// converts into one.
#[test]
fn ambient_confirmed_value_cannot_be_cloned_defaulted_or_deserialized() {
    let mut log =
        TestLog::new("ambient_confirmed_value_cannot_be_cloned_defaulted_or_deserialized");
    let checks = [
        // The confirmed value: only a successful confirm makes one.
        (
            "ConfirmedAmbientCommit: Clone",
            implements!(ConfirmedAmbientCommit: Clone),
            false,
        ),
        (
            "ConfirmedAmbientCommit: Default",
            implements!(ConfirmedAmbientCommit: Default),
            false,
        ),
        (
            "ConfirmedAmbientCommit: DeserializeOwned",
            implements!(ConfirmedAmbientCommit: serde::de::DeserializeOwned),
            false,
        ),
        (
            "ConfirmedAmbientCommit: From<String>",
            implements!(ConfirmedAmbientCommit: From<String>),
            false,
        ),
        (
            "ConfirmedAmbientCommit: From<&str>",
            implements!(ConfirmedAmbientCommit: for<'a> From<&'a str>),
            false,
        ),
        (
            "ConfirmedAmbientCommit: From<PendingAmbientCommit>",
            implements!(ConfirmedAmbientCommit: From<PendingAmbientCommit>),
            false,
        ),
        // The single-use pending read-back and its Confirm control.
        (
            "PendingAmbientCommit: Clone",
            implements!(PendingAmbientCommit: Clone),
            false,
        ),
        (
            "PendingAmbientCommit: Default",
            implements!(PendingAmbientCommit: Default),
            false,
        ),
        (
            "PendingAmbientCommit: DeserializeOwned",
            implements!(PendingAmbientCommit: serde::de::DeserializeOwned),
            false,
        ),
        (
            "OnDeviceConfirmControl: Clone",
            implements!(OnDeviceConfirmControl: Clone),
            false,
        ),
        (
            "OnDeviceConfirmControl: Default",
            implements!(OnDeviceConfirmControl: Default),
            false,
        ),
        (
            "OnDeviceConfirmControl: DeserializeOwned",
            implements!(OnDeviceConfirmControl: serde::de::DeserializeOwned),
            false,
        ),
        (
            "OnDeviceAction: Default",
            implements!(OnDeviceAction: Default),
            false,
        ),
        (
            "OnDeviceAction: DeserializeOwned",
            implements!(OnDeviceAction: serde::de::DeserializeOwned),
            false,
        ),
        (
            "OnDeviceAction: From<ReadBackNonce>",
            implements!(OnDeviceAction: From<ReadBackNonce>),
            false,
        ),
        // The nonce: no zero default, no way in from outside the gate.
        (
            "ReadBackNonce: Default",
            implements!(ReadBackNonce: Default),
            false,
        ),
        (
            "ReadBackNonce: DeserializeOwned",
            implements!(ReadBackNonce: serde::de::DeserializeOwned),
            false,
        ),
        (
            "ReadBackNonce: From<[u8; 32]>",
            implements!(ReadBackNonce: From<[u8; 32]>),
            false,
        ),
        // One gate per device: a copy would track another newest read-back.
        (
            "AmbientCommitGate: Clone",
            implements!(AmbientCommitGate: Clone),
            false,
        ),
        // The policy defaults to the device confirm. A speaker verdict and
        // an input origin have no default: the caller always states them.
        (
            "AmbientConfirmPolicy: Default",
            implements!(AmbientConfirmPolicy: Default),
            true,
        ),
        (
            "SpeakerVerdict: Default",
            implements!(SpeakerVerdict: Default),
            false,
        ),
        (
            "InputOrigin: Default",
            implements!(InputOrigin: Default),
            false,
        ),
        // Tap-only as a type guarantee: nothing copies, defaults or
        // deserialises the confirm surface or its proofs, or makes a person's
        // origin or a proof out of something else.
        (
            "OnDeviceConfirmSurface: Clone",
            implements!(OnDeviceConfirmSurface: Clone),
            false,
        ),
        (
            "OnDeviceConfirmSurface: Default",
            implements!(OnDeviceConfirmSurface: Default),
            false,
        ),
        (
            "OnDeviceConfirmSurface: DeserializeOwned",
            implements!(OnDeviceConfirmSurface: serde::de::DeserializeOwned),
            false,
        ),
        (
            "ConfirmInputProof: Clone",
            implements!(ConfirmInputProof: Clone),
            false,
        ),
        (
            "ConfirmInputProof: Default",
            implements!(ConfirmInputProof: Default),
            false,
        ),
        (
            "ConfirmInputProof: DeserializeOwned",
            implements!(ConfirmInputProof: serde::de::DeserializeOwned),
            false,
        ),
        (
            "ConfirmInputProof: From<InputOrigin>",
            implements!(ConfirmInputProof: From<InputOrigin>),
            false,
        ),
        (
            "PersonInput: Default",
            implements!(PersonInput: Default),
            false,
        ),
        (
            "PersonInput: DeserializeOwned",
            implements!(PersonInput: serde::de::DeserializeOwned),
            false,
        ),
        (
            "PeerProcess: Default",
            implements!(PeerProcess: Default),
            false,
        ),
        (
            "PeerProcess: DeserializeOwned",
            implements!(PeerProcess: serde::de::DeserializeOwned),
            false,
        ),
        (
            "PeerProcess: From<u32>",
            implements!(PeerProcess: From<u32>),
            false,
        ),
        // Controls: the check itself sees implementations that exist.
        (
            "AmbientConfirmation: Clone",
            implements!(AmbientConfirmation: Clone),
            true,
        ),
        (
            "OnDeviceAction: Clone",
            implements!(OnDeviceAction: Clone),
            true,
        ),
        (
            "ReadBackNonce: Clone",
            implements!(ReadBackNonce: Clone),
            true,
        ),
        ("String: Default", implements!(String: Default), true),
        (
            "String: DeserializeOwned",
            implements!(String: serde::de::DeserializeOwned),
            true,
        ),
        (
            "String: From<&str>",
            implements!(String: for<'a> From<&'a str>),
            true,
        ),
    ];
    for (bound, implemented, expected) in checks {
        log.record(format!("{bound}: implemented={implemented}"));
        assert_eq!(
            implemented,
            expected,
            "{bound}: expected implemented={expected}; log={}",
            log.path.display()
        );
    }
}
