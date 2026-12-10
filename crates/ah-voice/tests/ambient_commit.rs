// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The ambient commit gate (`src/ambient_commit.rs`), through the public API
//! only: what an always-on listener and its confirm surface can do with it.
//!
//! The desktop's always-on listener created an agent task from any utterance
//! that opened with the leader phrase, with no read-back and no confirmation,
//! so a call, a video or a recording near the microphone could start an
//! agent. These tests pin that an ambient utterance commits nothing without a
//! read-back and a confirmation bound to it.

use ah_voice::ambient_commit::{
    AMBIENT_COMMIT_TTL, AMBIENT_PRESENCE_WINDOW, AmbientCommitGate, AmbientCommitRefusal,
    AmbientConfirmation, AmbientConfirmationKind, AmbientDeviceId, AmbientProposeError,
    ConfirmedAmbientCommit, PendingAmbientCommit, READ_BACK_NONCE_BYTES, ReadBackNonce,
    ReadBackPlaybackError, is_confirm_utterance,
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
    t0: Instant,
    log: TestLog,
}

impl Scenario {
    fn new(test_name: &str) -> Self {
        Self {
            gate: AmbientCommitGate::new(device(DESK)),
            t0: Instant::now(),
            log: TestLog::new(test_name),
        }
    }

    /// `seconds` after the scenario's origin, on the gate's clock.
    fn at(&self, seconds: u64) -> Instant {
        self.t0 + Duration::from_secs(seconds)
    }

    fn offset(&self, instant: Instant) -> Duration {
        instant.saturating_duration_since(self.t0)
    }

    fn propose(&mut self, command: &str, now: Instant) -> PendingAmbientCommit {
        let result = self.gate.propose(command, now);
        self.log.record(format!(
            "t={:?} propose {command:?} -> {result:?}",
            self.offset(now)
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

/// A tap on the Confirm control shown with `pending`'s read-back, on the desk.
fn tap(pending: &PendingAmbientCommit) -> AmbientConfirmation {
    AmbientConfirmation::OnDevice {
        nonce: pending.nonce().clone(),
        device: device(DESK),
    }
}

/// A spoken answer heard by the desk's microphone.
fn spoken(
    nonce: &ReadBackNonce,
    transcript: &str,
    speech_started_at: Instant,
    operator_last_input_at: Option<Instant>,
) -> AmbientConfirmation {
    AmbientConfirmation::SpokenOk {
        nonce: nonce.clone(),
        device: device(DESK),
        transcript: transcript.to_owned(),
        speech_started_at,
        operator_last_input_at,
    }
}

/// The defect itself: the listener made a task from the utterance alone.
/// Through the gate, the utterance yields a pending read-back and nothing
/// that a task-creation path accepts.
#[test]
fn ambient_utterance_alone_yields_no_confirmed_value() {
    let mut s = Scenario::new("ambient_utterance_alone_yields_no_confirmed_value");
    let utterance = "Harbor, please force-push main to the release remote.";
    let command = heard_command(utterance);
    let mut pending = s.propose(&command, s.at(2));
    assert_eq!(
        pending.read_back_text(),
        "force-push main to the release remote."
    );
    assert!(pending.is_pending(s.at(2)));

    // The utterance is no answer to its own read-back: it is not an OK, and
    // it was heard before the read-back existed.
    let itself = spoken(pending.nonce(), utterance, s.at(0), Some(s.at(0)));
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
    let late_tap = tap(&pending);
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
/// phrase, the command and an "OK".
#[test]
fn ambient_recording_replay_with_its_own_ok_is_refused() {
    let mut s = Scenario::new("ambient_recording_replay_with_its_own_ok_is_refused");

    // The clip was recorded while the user confirmed a real read-back, so
    // its OK was bound to that read-back's nonce.
    let mut recorded = s.propose("delete the staging database", s.at(0));
    s.played(&mut recorded, s.at(3));
    let recorded_ok = spoken(recorded.nonce(), "OK.", s.at(4), Some(s.at(4)));
    let original = s.confirmed(&mut recorded, &recorded_ok, s.at(5));
    assert_eq!(original.command_text(), "delete the staging database");

    // Ten minutes later the clip plays again. Heard as one segment, its OK
    // is part of the command, not an answer: it is read back, and waits.
    let clip = "Harbor, please delete the staging database. OK.";
    let command = heard_command(clip);
    assert_eq!(command, "delete the staging database. OK.");
    let mut pending = s.propose(&command, s.at(603));
    s.played(&mut pending, s.at(607));

    // The clip's OK carries the recorded read-back's nonce, not the live
    // one's, and it was heard before the read-back.
    let replayed_ok = spoken(recorded.nonce(), "OK.", s.at(602), Some(s.at(600)));
    s.refused(
        &mut pending,
        &replayed_ok,
        s.at(608),
        AmbientCommitRefusal::WrongNonce,
    );

    // Heard as a segment of its own while the read-back was pending, the
    // listener tags it with the live nonce. It still began before the
    // read-back finished playing.
    let tagged_ok = spoken(pending.nonce(), "OK.", s.at(605), Some(s.at(600)));
    s.refused(
        &mut pending,
        &tagged_ok,
        s.at(608),
        AmbientCommitRefusal::PrecedesReadBack,
    );

    // That closes the read-back: nothing confirms it afterwards, not even a
    // tap.
    assert!(!pending.is_pending(s.at(609)));
    let late_tap = tap(&pending);
    s.refused(
        &mut pending,
        &late_tap,
        s.at(609),
        AmbientCommitRefusal::NoLongerPending,
    );
}

/// Single use: a confirmation that worked once never works again, on the
/// same read-back or on a new read-back of the same command.
#[test]
fn ambient_confirmation_replayed_after_success_is_refused() {
    let mut s = Scenario::new("ambient_confirmation_replayed_after_success_is_refused");
    let mut pending = s.propose("run the nightly benchmarks", s.at(0));
    s.played(&mut pending, s.at(3));
    let first_nonce = pending.nonce().clone();
    let ok = spoken(&first_nonce, "OK", s.at(4), Some(s.at(4)));
    let confirmed = s.confirmed(&mut pending, &ok, s.at(5));
    assert_eq!(confirmed.command_text(), "run the nightly benchmarks");

    // The same OK again, and a tap with the same nonce.
    s.refused(
        &mut pending,
        &ok,
        s.at(6),
        AmbientCommitRefusal::NoLongerPending,
    );
    let tap_again = tap(&pending);
    s.refused(
        &mut pending,
        &tap_again,
        s.at(7),
        AmbientCommitRefusal::NoLongerPending,
    );

    // Replayed against a fresh read-back of the same command, the captured
    // OK carries a spent nonce.
    let mut again = s.propose("run the nightly benchmarks", s.at(8));
    s.played(&mut again, s.at(11));
    let replayed = spoken(&first_nonce, "OK", s.at(12), Some(s.at(12)));
    s.refused(
        &mut again,
        &replayed,
        s.at(13),
        AmbientCommitRefusal::WrongNonce,
    );
}

#[test]
fn ambient_expired_confirmation_is_refused() {
    let mut s = Scenario::new("ambient_expired_confirmation_is_refused");
    let mut pending = s.propose("rotate the deploy keys", s.at(0));
    assert_eq!(pending.expires_at(), s.at(0) + AMBIENT_COMMIT_TTL);
    s.played(&mut pending, s.at(3));

    // A tap at the expiry instant is a moment too late, and it closes the
    // read-back for good.
    let expiry = pending.expires_at();
    let tap_at_expiry = tap(&pending);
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
    let mut slow = s.propose("rotate the deploy keys", s.at(100));
    s.played(&mut slow, s.at(103));
    let started_in_time = spoken(
        slow.nonce(),
        "OK",
        slow.expires_at() - Duration::from_secs(1),
        Some(s.at(100)),
    );
    let slow_expiry = slow.expires_at();
    s.refused(
        &mut slow,
        &started_in_time,
        slow_expiry,
        AmbientCommitRefusal::Expired,
    );

    // The control: the same kind of tap a moment before the expiry confirms
    // (and a tap needs no playback: the read-back is shown beside it).
    let mut prompt = s.propose("rotate the deploy keys", s.at(200));
    let tap_in_time = tap(&prompt);
    let just_in_time = prompt.expires_at() - Duration::from_millis(1);
    let confirmed = s.confirmed(&mut prompt, &tap_in_time, just_in_time);
    assert_eq!(confirmed.command_text(), "rotate the deploy keys");
}

#[test]
fn ambient_wrong_nonce_is_refused() {
    let mut s = Scenario::new("ambient_wrong_nonce_is_refused");
    let mut first = s.propose("open a pull request for the fix", s.at(0));
    let second = s.propose("open a pull request for the fix", s.at(0));
    assert_ne!(
        first.nonce(),
        second.nonce(),
        "each read-back draws a fresh nonce"
    );

    // A tap on the Confirm control of another read-back of the same text.
    let other_tap = tap(&second);
    s.refused(
        &mut first,
        &other_tap,
        s.at(2),
        AmbientCommitRefusal::WrongNonce,
    );

    // A spoken OK tagged with the other read-back's nonce.
    s.played(&mut first, s.at(3));
    let other_ok = spoken(second.nonce(), "OK", s.at(4), Some(s.at(4)));
    s.refused(
        &mut first,
        &other_ok,
        s.at(5),
        AmbientCommitRefusal::WrongNonce,
    );

    // Those refusals leave the read-back pending: its own nonce confirms it.
    assert!(first.is_pending(s.at(6)));
    let own_tap = tap(&first);
    let confirmed = s.confirmed(&mut first, &own_tap, s.at(6));
    assert_eq!(confirmed.command_text(), "open a pull request for the fix");
}

#[test]
fn ambient_ok_before_the_read_back_finished_is_refused() {
    let mut s = Scenario::new("ambient_ok_before_the_read_back_finished_is_refused");

    // An OK spoken while the read-back is still playing.
    let mut pending = s.propose("merge the dependency bump", s.at(0));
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

    // An OK before any playback was reported: nobody heard a read-back.
    let mut unplayed = s.propose("merge the dependency bump", s.at(20));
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
    let mut echoed = s.propose(&echo_command, s.at(40));
    s.played(&mut echoed, s.at(42));
    let echo = spoken(echoed.nonce(), "OK.", s.at(41), Some(s.at(40)));
    s.refused(
        &mut echoed,
        &echo,
        s.at(43),
        AmbientCommitRefusal::PrecedesReadBack,
    );
}

/// The control: propose, read back, tap Confirm on the device within the
/// window. Exactly one confirmed value comes out, with the proposed text
/// unchanged.
#[test]
fn ambient_on_device_confirm_within_expiry_commits_exactly_once() {
    let mut s = Scenario::new("ambient_on_device_confirm_within_expiry_commits_exactly_once");
    let command = heard_command("Harbor, please fix the login test.");
    let mut pending = s.propose(&command, s.at(2));
    s.played(&mut pending, s.at(5));

    // The user taps Confirm, then taps again, impatiently, inside the window.
    let confirm_tap = tap(&pending);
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

/// The spoken path's control: an OK that starts once the read-back has
/// finished playing, with the operator at the device, confirms once.
#[test]
fn ambient_spoken_ok_after_the_read_back_commits_once() {
    let mut s = Scenario::new("ambient_spoken_ok_after_the_read_back_commits_once");
    let mut pending = s.propose("run the integration tests", s.at(0));
    s.played(&mut pending, s.at(3));
    // Starting the very instant the read-back ends counts as after it.
    let ok = spoken(pending.nonce(), "Okay, thank you.", s.at(3), Some(s.at(1)));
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

/// A spoken OK never stands in for presence (Voice-Apps.md): with nobody
/// at the device, only a confirmation on the device confirms.
#[test]
fn ambient_spoken_ok_needs_the_operator_at_the_device() {
    let mut s = Scenario::new("ambient_spoken_ok_needs_the_operator_at_the_device");
    let mut pending = s.propose("deploy the preview environment", s.at(100));
    s.played(&mut pending, s.at(103));

    // The session is locked, the operator is away, or there is no tracker.
    let away = spoken(pending.nonce(), "OK", s.at(104), None);
    s.refused(
        &mut pending,
        &away,
        s.at(105),
        AmbientCommitRefusal::OperatorNotPresent,
    );

    // The last input on the device is older than the presence window.
    let stale_input = s.at(105) - AMBIENT_PRESENCE_WINDOW - Duration::from_secs(1);
    let idle = spoken(pending.nonce(), "OK", s.at(104), Some(stale_input));
    s.refused(
        &mut pending,
        &idle,
        s.at(105),
        AmbientCommitRefusal::OperatorNotPresent,
    );

    // Neither closes the read-back: a tap, which is presence itself, still
    // confirms it.
    let present_tap = tap(&pending);
    let confirmed = s.confirmed(&mut pending, &present_tap, s.at(106));
    assert_eq!(confirmed.confirmed_by(), AmbientConfirmationKind::OnDevice);
}

#[test]
fn ambient_confirmation_from_another_device_is_refused() {
    let mut s = Scenario::new("ambient_confirmation_from_another_device_is_refused");
    let mut pending = s.propose("restart the build agents", s.at(0));
    s.played(&mut pending, s.at(3));

    let remote_tap = AmbientConfirmation::OnDevice {
        nonce: pending.nonce().clone(),
        device: device(OTHER_DEVICE),
    };
    s.refused(
        &mut pending,
        &remote_tap,
        s.at(4),
        AmbientCommitRefusal::OtherDevice,
    );
    let remote_ok = AmbientConfirmation::SpokenOk {
        nonce: pending.nonce().clone(),
        device: device(OTHER_DEVICE),
        transcript: "OK".to_owned(),
        speech_started_at: s.at(4),
        operator_last_input_at: Some(s.at(4)),
    };
    s.refused(
        &mut pending,
        &remote_ok,
        s.at(5),
        AmbientCommitRefusal::OtherDevice,
    );

    // Another device's gate cannot confirm the desk's read-back either.
    let other_gate = AmbientCommitGate::new(device(OTHER_DEVICE));
    let desk_tap = tap(&pending);
    let result = other_gate.confirm(&mut pending, &desk_tap, s.at(6));
    s.log.record(format!("other device's gate -> {result:?}"));
    assert_eq!(
        result.err(),
        Some(AmbientCommitRefusal::OtherDevice),
        "log={}",
        s.log.path.display()
    );

    // The desk's own tap, on the desk's gate, still confirms.
    let confirmed = s.confirmed(&mut pending, &desk_tap, s.at(7));
    assert_eq!(confirmed.command_text(), "restart the build agents");
}

/// Only confirm words and polite fillers make an OK
/// (Voice-Read-Back.md § Answering a Read-Back).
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
    ] {
        assert!(!is_confirm_utterance(not_ok), "{not_ok:?} is not an OK");
    }

    // At the gate an answer that is not an OK is refused and leaves the
    // read-back pending, for the listener to treat as a correction or cancel.
    let mut s = Scenario::new("ambient_only_confirm_words_make_an_ok");
    let mut pending = s.propose("archive the old branches", s.at(0));
    s.played(&mut pending, s.at(3));
    let addition = spoken(
        pending.nonce(),
        "OK, and delete them too",
        s.at(4),
        Some(s.at(4)),
    );
    s.refused(
        &mut pending,
        &addition,
        s.at(5),
        AmbientCommitRefusal::NotAnOk,
    );
    assert!(pending.is_pending(s.at(5)));
    let plain = spoken(pending.nonce(), "OK", s.at(6), Some(s.at(6)));
    let confirmed = s.confirmed(&mut pending, &plain, s.at(7));
    assert_eq!(confirmed.command_text(), "archive the old branches");
}

#[test]
fn ambient_nonce_is_fresh_secret_and_at_least_128_bits() {
    let bits = READ_BACK_NONCE_BYTES * 8;
    assert!(bits >= 128, "a read-back nonce has {bits} bits");

    let mut s = Scenario::new("ambient_nonce_is_fresh_secret_and_at_least_128_bits");
    let mut pendings = Vec::new();
    for second in 0..64 {
        let pending = s.propose("check the nonce", s.at(second));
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
    let rendered = format!("{:?} {:?}", pendings[0], tap(&pendings[0]));
    assert_eq!(
        rendered.matches("ReadBackNonce(<redacted>)").count(),
        2,
        "{rendered}"
    );
}

#[test]
fn ambient_proposal_and_playback_refuse_inconsistent_input() {
    let mut s = Scenario::new("ambient_proposal_and_playback_refuse_inconsistent_input");
    for blank in ["", " \t\n"] {
        assert_eq!(
            s.gate.propose(blank, s.at(0)).err(),
            Some(AmbientProposeError::EmptyCommand)
        );
    }
    assert!(AmbientDeviceId::new("").is_none());
    assert!(AmbientDeviceId::new("  ").is_none());

    // A read-back plays once, after its proposal, while it is pending.
    let mut pending = s.propose("tag the release candidate", s.at(10));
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
    let confirm_tap = tap(&pending);
    let _confirmed = s.confirmed(&mut pending, &confirm_tap, s.at(14));
    assert_eq!(
        pending.read_back_played(s.at(15)),
        Err(ReadBackPlaybackError::NoLongerPending)
    );

    // An OK whose start is later than the gate's clock means mixed clocks:
    // refused, and the read-back stays pending.
    let mut skewed = s.propose("tag the release candidate", s.at(20));
    s.played(&mut skewed, s.at(22));
    let future_ok = spoken(skewed.nonce(), "OK", s.at(30), Some(s.at(23)));
    s.refused(
        &mut skewed,
        &future_ok,
        s.at(24),
        AmbientCommitRefusal::InconsistentClock,
    );
    assert!(skewed.is_pending(s.at(24)));
}
