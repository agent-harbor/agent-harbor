// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the terminal recorder types into the agent of its own accord, and when
//! it must not: while the agent shows a data-consent dialog
//! (`specs/Agent-Question-Automation.md` § Data-Consent Dialogs).
//!
//! The recorder's loop writes injected input through [`OwnInput`] and presses
//! the submit key of a pasted notice or prompt through [`press_submit_key`] and
//! [`confirm_submit`]. Each of them looks at the agent's screen
//! ([`ConsentLook::take`]) right before it writes, with the output the agent has
//! already sent taken in. The function that writes an injected frame is private
//! to this module, so the loop cannot write one past the look.

use std::collections::VecDeque;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use ah_agent_activity::LiveUpgradeDeclaration;
use ah_recorder::RecordingSession;
use tracing::{debug, warn};

use super::{InjectedInputOrigin, composer_on_screen, observe_injected_input, write_agent_input};
use crate::native_tui_question_pipe::{ConsentLook, RecorderQuestionPipe, screen_is_blank};
use crate::notification_inject::{ComposerOnScreen, TuiInjectionHost};

/// How long the agent's output must have been quiet before the screen is read
/// as settled: the loop's debounce for the question pipe, and how far apart the
/// two looks of a release are.
pub(super) const SCREEN_SETTLE: Duration = Duration::from_millis(150);

/// The bytes of one frame for the agent. Only this module reads them, so
/// whoever holds one can type it no other way than through [`OwnInput`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OwnFrame(Vec<u8>);

impl OwnFrame {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Whether the frame is a submit key alone.
    fn submits(&self) -> bool {
        matches!(self.0.as_slice(), b"\r" | b"\n")
    }
}

/// Input Agent Harbor typed by itself (the `--initial-input` replay and the
/// overload resume prompt), kept in order while the agent shows a data-consent
/// dialog and written once the dialog is gone. A
/// [`InjectedInputOrigin::Remote`] frame is passed on as it comes: this process
/// did not write it, and it may be a person's answer to the dialog.
#[derive(Debug)]
pub(super) struct OwnInput {
    held: VecDeque<(InjectedInputOrigin, OwnFrame)>,
    /// When a look first found nothing asked and the agent's output quiet, with
    /// no output since.
    quiet_since: Option<Instant>,
    /// When a look first found nothing asked and the agent's input line, and
    /// every look since did.
    input_line_since: Option<Instant>,
    /// When the last held frame was written.
    released_at: Option<Instant>,
    /// The least time between two held frames: the delay before a submit key.
    submit_delay: Duration,
}

/// What a release needs to know besides the screen.
pub(super) struct ReleaseMoment<'a> {
    pub(super) now: Instant,
    /// When the agent last wrote to its terminal.
    pub(super) last_output_at: Option<Instant>,
    /// Whether the overload episode a held resume prompt belongs to is open.
    pub(super) resume_episode_open: bool,
    /// How the agent draws its composer, where that is known.
    pub(super) declaration: Option<&'a LiveUpgradeDeclaration>,
}

impl OwnInput {
    /// Held frames are written at least `submit_delay` apart: an agent can read
    /// a submit key written right behind its text as a pasted line break.
    pub(super) fn new(submit_delay: Duration) -> Self {
        Self {
            held: VecDeque::new(),
            quiet_since: None,
            input_line_since: None,
            released_at: None,
            submit_delay,
        }
    }

    /// Whether a frame waits, so the loop has to keep looking.
    pub(super) fn is_holding(&self) -> bool {
        !self.held.is_empty()
    }

    /// Write one injected frame to the agent, or keep it while a data-consent
    /// dialog or a safety prompt is on screen or an earlier frame still waits.
    pub(super) fn type_frame(
        &mut self,
        question_pipe: Option<&RecorderQuestionPipe>,
        session: &mut RecordingSession,
        tui_injection: &mut TuiInjectionHost,
        attended: &AtomicU64,
        origin: InjectedInputOrigin,
        frame: OwnFrame,
    ) {
        let own = !matches!(origin, InjectedInputOrigin::Remote);
        if own && (self.is_holding() || !ConsentLook::take(question_pipe, session).is_clear()) {
            if !self.is_holding() {
                warn!(
                    ?origin,
                    "holding Agent Harbor's own input while the agent shows a dialog"
                );
            }
            self.forget_looks();
            self.held.push_back((origin, frame));
            return;
        }
        write_injected_input(session, tui_injection, attended, origin, &frame);
    }

    /// [`Self::type_frame`] for a frame of the overload resume: its prompt, or
    /// the submit key after it.
    pub(super) fn type_resume_frame(
        &mut self,
        question_pipe: Option<&RecorderQuestionPipe>,
        session: &mut RecordingSession,
        tui_injection: &mut TuiInjectionHost,
        attended: &AtomicU64,
        frame: OwnFrame,
    ) {
        self.type_frame(
            question_pipe,
            session,
            tui_injection,
            attended,
            InjectedInputOrigin::OverloadResume,
            frame,
        );
    }

    /// Write the oldest held frame once the dialog is gone; one frame per call.
    /// Called on each of the loop's safety ticks.
    ///
    /// A single look can fall between two parts of a redraw, so two looks in a
    /// row, at least [`SCREEN_SETTLE`] apart, must find nothing that asks the
    /// person something, and both must find the same proof that the agent has
    /// finished drawing: no output since before the first look, or the agent's
    /// input line. The second lets an agent that never stops drawing (a clock, a
    /// spinner) have its input. A blank screen is the pause between two pages. A
    /// question, an approval or a safety prompt that follows the dialog keeps the
    /// frame too: the text and its submit key would answer it.
    ///
    /// Text is not written behind a draft of the person's. The resume prompt is
    /// dropped once its episode closed, which their answer to the dialog does.
    pub(super) fn type_held_frame(
        &mut self,
        question_pipe: Option<&RecorderQuestionPipe>,
        session: &mut RecordingSession,
        tui_injection: &mut TuiInjectionHost,
        attended: &AtomicU64,
        moment: ReleaseMoment<'_>,
    ) {
        if !moment.resume_episode_open {
            self.drop_resume_prompt();
        }
        let Some((_, next)) = self.held.front() else {
            self.forget_looks();
            return;
        };
        let submits = next.submits();
        let asks = !ConsentLook::take(question_pipe, session).is_clear()
            || question_pipe
                .is_some_and(|pipe| pipe.question_on_screen_after(session.queued_events()))
            || screen_is_blank(session);
        if asks {
            self.forget_looks();
            return;
        }
        let composer = composer_on_screen(session, moment.declaration);
        // A submit key follows its own text, which the input line then shows.
        let input_line =
            composer == ComposerOnScreen::Empty || (submits && composer == ComposerOnScreen::Text);
        let quiet = session.pending_events() == 0
            && moment
                .last_output_at
                .is_none_or(|at| moment.now.saturating_duration_since(at) >= SCREEN_SETTLE);
        // Output after the first quiet look makes this one the first again.
        self.quiet_since = self
            .quiet_since
            .filter(|first| moment.last_output_at.is_none_or(|output| output <= *first));
        let settled = second_look(&mut self.quiet_since, quiet, moment.now);
        let at_input_line = second_look(&mut self.input_line_since, input_line, moment.now);
        if !settled && !at_input_line {
            return;
        }
        let too_soon = self
            .released_at
            .is_some_and(|at| moment.now.saturating_duration_since(at) < self.submit_delay);
        let injecting =
            tui_injection.submit_due().is_some() || tui_injection.verify_due().is_some();
        let behind_a_draft = !submits
            && tui_injection.operator_draft_pending()
            && composer == ComposerOnScreen::Text;
        if too_soon || injecting || behind_a_draft {
            return;
        }
        if let Some((origin, frame)) = self.held.pop_front() {
            self.released_at = Some(moment.now);
            self.forget_looks();
            write_injected_input(session, tui_injection, attended, origin, &frame);
        }
    }

    /// The next look is a first one again.
    fn forget_looks(&mut self) {
        self.quiet_since = None;
        self.input_line_since = None;
    }

    /// Forget the held frames of the overload resume.
    fn drop_resume_prompt(&mut self) {
        let before = self.held.len();
        self.held.retain(|(origin, _)| *origin != InjectedInputOrigin::OverloadResume);
        let dropped = before - self.held.len();
        if dropped > 0 {
            debug!(
                dropped,
                "the overload episode closed while its resume prompt was held; it is not typed"
            );
        }
    }
}

/// Whether this look and an earlier one, at least [`SCREEN_SETTLE`] ago, both
/// `found` what `since` keeps the time of; a look that did not find it starts
/// again.
fn second_look(since: &mut Option<Instant>, found: bool, now: Instant) -> bool {
    if !found {
        *since = None;
        return false;
    }
    now.saturating_duration_since(*since.get_or_insert(now)) >= SCREEN_SETTLE
}

/// Press the submit key of the pasted notice or prompt, which is due now,
/// unless a data-consent dialog came up since the paste: the key would toggle
/// or confirm it ([`TuiInjectionHost::submit`]).
pub(super) fn press_submit_key(
    question_pipe: Option<&RecorderQuestionPipe>,
    session: &mut RecordingSession,
    tui_injection: &mut TuiInjectionHost,
) {
    let look = ConsentLook::take(question_pipe, session);
    tui_injection.submit(Instant::now(), look, |bytes| {
        session.write_input(bytes).is_ok()
    });
}

/// Confirm a delivered prompt's submit by the agent's composer, which presses
/// the submit key again while the text stays there, unless a data-consent dialog
/// is on screen ([`TuiInjectionHost::verify`]).
pub(super) fn confirm_submit(
    question_pipe: Option<&RecorderQuestionPipe>,
    session: &mut RecordingSession,
    tui_injection: &mut TuiInjectionHost,
    declaration: Option<&LiveUpgradeDeclaration>,
) {
    let look = ConsentLook::take(question_pipe, session);
    let composer = composer_on_screen(session, declaration);
    tui_injection.verify(Instant::now(), look, composer, |bytes| {
        session.write_input(bytes).is_ok()
    });
}

/// Write one injected frame to the agent's PTY, attributing it to whoever sent
/// it ([`observe_injected_input`]).
fn write_injected_input(
    session: &mut RecordingSession,
    tui_injection: &mut TuiInjectionHost,
    attended: &AtomicU64,
    origin: InjectedInputOrigin,
    frame: &OwnFrame,
) {
    if let Some(bytes) = observe_injected_input(tui_injection, attended, origin, &frame.0) {
        write_agent_input(session, bytes);
    }
}

#[cfg(test)]
mod tests {
    //! The functions the recorder's loop calls, over a real recording session,
    //! terminal model and question pipe. The PTY's writer is a buffer, so a
    //! test sees every byte that would reach the agent. The loop itself is
    //! driven by `crates/ah-cli/tests/recorder_initial_input_waits_for_the_prompt.rs`.

    use std::cell::RefCell;
    use std::io::Write;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use ah_agents::native_tui_question::ScreenSize;
    use ah_recorder::{PtyEvent, TerminalState};
    use ah_scenario_format::agent_question::QuestionAgent;

    use super::super::fm1_recorder_fusion_tests::NoopChildKiller;
    use super::super::tui_injection_screen_facts;
    use super::*;
    use crate::notification_inject::{PromptOutcome, ScreenFacts};

    /// agy's first-run consent dialog, its box ticked.
    const DIALOG: &str = "\x1b[2J\x1b[HTerms of Service & Data Use\r\n\
        ------------------------------------------------\r\n\
        \x20 > [x] Yes, I agree to help improve Antigravity CLI\r\n\
        \x20   [Previous]      [Done]\r\n\
        \x20 \u{2191}/\u{2193} Navigate \u{b7} enter Toggle\r\n";
    /// A question that names no data.
    const QUESTION: &str = "\x1b[2J\x1b[HWhich languages should we support?\r\n\r\n\
        \u{276f} [ ] Rust\r\n  [ ] TypeScript\r\n  [ ] Python\r\n\r\n\
        Use \u{2191}/\u{2193} to move, Space to toggle, Enter to submit.\r\n";
    /// agy's input line, between its rules, with `draft` in it.
    fn prompt(draft: &str) -> String {
        let rule = "\u{2500}".repeat(80);
        format!("\x1b[2J\x1b[H{rule}\r\n> {draft}\r\n{rule}\r\n? for shortcuts")
    }
    /// A screen that asks nothing and has no input line to read.
    const READY: &str = "\x1b[2J\x1b[HReady\r\n";
    /// The delay between a held text and its submit key in these tests.
    const SUBMIT_DELAY: Duration = Duration::from_millis(500);

    fn ms(millis: u64) -> Duration {
        Duration::from_millis(millis)
    }

    #[derive(Clone, Default)]
    struct Sink(Arc<Mutex<Vec<u8>>>);

    impl Write for Sink {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The parts of the recorder's loop these functions work on.
    struct Recorder {
        output: tokio::sync::mpsc::UnboundedSender<PtyEvent>,
        session: RecordingSession,
        pipe: RecorderQuestionPipe,
        injection: TuiInjectionHost,
        attended: AtomicU64,
        own: OwnInput,
        typed: Sink,
        start: Instant,
        last_output_at: Option<Instant>,
        resume_episode_open: bool,
    }

    impl Recorder {
        fn new(agent: QuestionAgent) -> Self {
            let (output, rx) = tokio::sync::mpsc::unbounded_channel();
            let typed = Sink::default();
            let session = RecordingSession::new(
                Some(Box::new(typed.clone())),
                std::thread::spawn(|| Ok(())),
                Box::new(NoopChildKiller),
                rx,
                None,
                Some(Rc::new(RefCell::new(TerminalState::new(24, 80)))),
            );
            let pipe = RecorderQuestionPipe::new(
                agent,
                session.pty_writer.clone(),
                false,
                "sess-own-input",
                ScreenSize::new(80, 24),
            );
            Self {
                output,
                session,
                pipe,
                injection: TuiInjectionHost::default(),
                attended: AtomicU64::new(0),
                own: OwnInput::new(SUBMIT_DELAY),
                typed,
                start: Instant::now(),
                last_output_at: None,
                resume_episode_open: true,
            }
        }

        /// The agent writes `bytes`; the loop has not taken them yet.
        fn queue(&self, bytes: &str) {
            self.output
                .send(PtyEvent::Data(bytes.as_bytes().to_vec()))
                .expect("the session listens");
        }

        /// The agent writes `bytes` at `at`, and the loop takes everything
        /// queued.
        async fn draw(&mut self, at: Duration, bytes: &str) {
            self.queue(bytes);
            while self.session.pending_events() > 0 {
                let event = self.session.next_event().await.expect("an event");
                if let PtyEvent::Data(data) = &event {
                    self.pipe.observe(data);
                }
                self.session.process_pty_event(event).expect("drawn");
            }
            self.last_output_at = Some(self.start + at);
        }

        fn offer(&mut self, origin: InjectedInputOrigin, bytes: &str) {
            self.own.type_frame(
                Some(&self.pipe),
                &mut self.session,
                &mut self.injection,
                &self.attended,
                origin,
                OwnFrame::new(bytes.as_bytes().to_vec()),
            );
        }

        /// The loop looks at `at` whether a held frame can go out.
        fn look(&mut self, at: Duration) {
            self.own.type_held_frame(
                Some(&self.pipe),
                &mut self.session,
                &mut self.injection,
                &self.attended,
                ReleaseMoment {
                    now: self.start + at,
                    last_output_at: self.last_output_at,
                    resume_episode_open: self.resume_episode_open,
                    declaration: ah_agent_activity::declaration_for("agy"),
                },
            );
        }

        /// A delivered prompt `text` is pasted at the agent's free prompt; its
        /// submit key is pending. The paste itself is not in [`Self::typed`].
        fn paste(&mut self, text: &str) {
            // The turn ended long enough ago for the gate to be open.
            let ended = Instant::now()
                .checked_sub(Duration::from_secs(60))
                .expect("the host is up for a minute");
            self.injection.turn_ended(ended);
            self.injection.enqueue_prompt("op".into(), text.into(), Instant::now());
            let free = ScreenFacts {
                bracketed_paste: true,
                question_on_screen: false,
                composer: ComposerOnScreen::Empty,
            };
            let (_, pending) = self
                .injection
                .next_prompt_paste(Instant::now(), || free)
                .expect("the gate is open");
            self.injection.prompt_paste_outcome(pending, true, tokio::time::Instant::now());
        }

        /// What was typed since the last call.
        fn typed(&self) -> String {
            String::from_utf8(std::mem::take(&mut *self.typed.0.lock().unwrap())).expect("text")
        }
    }

    use InjectedInputOrigin::{OverloadResume, OwnReplay, Remote};

    /// Both kinds of own input wait while the dialog shows, and a frame that
    /// comes from outside is passed on. Control: on the agent's prompt a frame
    /// is written at once.
    #[tokio::test]
    async fn own_input_is_not_typed_into_a_consent_dialog() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), &prompt("")).await;
        recorder.offer(OwnReplay, "at the prompt");
        assert_eq!(recorder.typed(), "at the prompt", "control");

        recorder.draw(ms(10), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.offer(OverloadResume, "resume");
        assert_eq!(recorder.typed(), "", "held");
        assert!(recorder.own.is_holding());
        for at in [200, 400, 900, 5_000] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "", "for as long as the dialog shows");
        recorder.offer(Remote, "x");
        assert_eq!(recorder.typed(), "x", "a person may answer the dialog");
    }

    /// The dialog is in output the agent has sent and the loop has not taken:
    /// it holds the frame, the submit key and a new paste all the same, and the
    /// loop still gets that output.
    #[tokio::test]
    async fn output_that_is_already_waiting_is_looked_at_before_typing() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), &format!("\x1b[?2004h{}", prompt(""))).await;
        let facts = |recorder: &mut Recorder| -> ScreenFacts {
            tui_injection_screen_facts(&mut recorder.session, Some(&recorder.pipe), None)
        };
        assert!(!facts(&mut recorder).question_on_screen, "control");

        recorder.queue(DIALOG);
        assert!(facts(&mut recorder).question_on_screen, "no paste into it");
        recorder.offer(OwnReplay, "task");
        assert_eq!(recorder.typed(), "", "no frame into it");
        assert_eq!(recorder.session.pending_events(), 1, "only looked at");
        match recorder.session.next_event().await {
            Some(PtyEvent::Data(data)) => assert_eq!(data, DIALOG.as_bytes()),
            other => panic!("the loop gets the output: {other:?}"),
        }
    }

    /// A question in output the loop has not taken holds a paste as the dialog
    /// does. Control: before it arrives, nothing is asked.
    #[tokio::test]
    async fn a_question_that_is_already_waiting_holds_a_paste() {
        let mut recorder = Recorder::new(QuestionAgent::Gemini);
        recorder.draw(ms(0), "\x1b[?2004h>   Type your message").await;
        let asks = |recorder: &mut Recorder| {
            tui_injection_screen_facts(&mut recorder.session, Some(&recorder.pipe), None)
                .question_on_screen
        };
        assert!(!asks(&mut recorder), "control");
        recorder.queue(QUESTION);
        assert!(asks(&mut recorder));
    }

    /// A held frame goes out on the second look at a quiet screen, not on the
    /// first, and output between the looks starts them again: the agent may
    /// be in the middle of drawing the next page.
    #[tokio::test]
    async fn a_held_frame_waits_for_two_looks_at_a_quiet_screen() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.draw(ms(1_000), READY).await;
        recorder.look(ms(1_050));
        assert_eq!(recorder.typed(), "", "not while the agent draws");
        recorder.look(ms(1_150));
        assert_eq!(recorder.typed(), "", "one look is not enough");
        recorder.look(ms(1_299));
        assert_eq!(recorder.typed(), "", "nor two within the settle time");

        // The next page, in two parts: the first says nothing of consent.
        recorder.draw(ms(1_300), "\x1b[2J\x1b[HWelcome\r\n").await;
        recorder.look(ms(1_450));
        assert_eq!(recorder.typed(), "", "output starts the looks again");
        recorder.draw(ms(1_460), DIALOG).await;
        recorder.look(ms(1_700));
        recorder.look(ms(2_000));
        assert_eq!(recorder.typed(), "", "the second page is a dialog too");

        recorder.draw(ms(3_000), READY).await;
        recorder.look(ms(3_150));
        recorder.look(ms(3_300));
        assert_eq!(recorder.typed(), "task", "control: released");
        assert!(!recorder.own.is_holding());
    }

    /// The dialog is still held to when the pipe's own window no longer has it,
    /// as after a question's end emptied it: the session's terminal shows it.
    #[tokio::test]
    async fn the_sessions_own_terminal_is_looked_at_too() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.pipe = RecorderQuestionPipe::new(
            QuestionAgent::AntiGravity,
            recorder.session.pty_writer.clone(),
            false,
            "sess-own-input-emptied",
            ScreenSize::new(80, 24),
        );
        assert!(!recorder.pipe.data_consent_dialog_on_screen(), "control");
        recorder.offer(OwnReplay, "task");
        assert_eq!(recorder.typed(), "");
    }

    /// An agent that draws without a pause gets its input once its input line is
    /// read empty at two looks in a row, and the submit key once that line shows
    /// the text. Output comes between every two looks here. Control: with a
    /// question on screen, or an input line nobody can read, it does not.
    #[tokio::test]
    async fn an_agent_that_never_stops_drawing_gets_its_input() {
        const TICK: u64 = 500;
        let clock = |tick: u64| format!("{}\x1b[12;1Hclock {tick}", prompt(""));
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.offer(OwnReplay, "\r");
        for tick in 1..=2 {
            recorder.draw(ms(tick * TICK - 20), &clock(tick)).await;
            recorder.look(ms(tick * TICK));
            let expected = if tick == 1 { "" } else { "task" };
            assert_eq!(recorder.typed(), expected, "tick {tick}");
        }
        for tick in 3..=4 {
            recorder.draw(ms(tick * TICK - 20), &prompt("task")).await;
            recorder.look(ms(tick * TICK));
            let expected = if tick == 3 { "" } else { "\r" };
            assert_eq!(recorder.typed(), expected, "tick {tick}");
        }

        // The input line goes away between two looks: the next is a first one.
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        for tick in 1..=6 {
            let screen = if tick % 2 == 0 {
                format!("\x1b[2J\x1b[Hloading {tick}")
            } else {
                clock(tick)
            };
            recorder.draw(ms(tick * TICK - 20), &screen).await;
            recorder.look(ms(tick * TICK));
        }
        assert_eq!(recorder.typed(), "");
    }

    /// One dialog does not make every blank screen of the session a dialog: once
    /// the agent showed its input line, or started a turn, a cleared screen holds
    /// nothing.
    #[tokio::test]
    async fn a_blank_screen_long_after_the_dialog_holds_nothing() {
        for by_turn in [false, true] {
            let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
            recorder.draw(ms(0), DIALOG).await;
            recorder.pipe.on_settled();
            recorder.draw(ms(500), "\x1b[2J\x1b[H").await;
            recorder.pipe.on_settled();
            let look = |recorder: &mut Recorder| {
                ConsentLook::take(Some(&recorder.pipe), &mut recorder.session)
            };
            assert!(
                look(&mut recorder).is_unsure(),
                "control: between two pages"
            );
            if by_turn {
                recorder.pipe.observe_turn_started();
            } else {
                recorder.draw(ms(1_000), &prompt("")).await;
                recorder.pipe.on_settled();
                recorder.draw(ms(1_500), "\x1b[2J\x1b[H").await;
            }
            assert!(look(&mut recorder).is_clear(), "by a turn: {by_turn}");
        }
    }

    /// Our own paste in the agent's input line is not taken for a dialog's
    /// focus, whatever it says and whatever the agent wrote above it: its submit
    /// key is pressed and the operator's keys follow it. Each agent draws the
    /// line its own way. Control: the same output without the input line is a
    /// dialog.
    #[tokio::test]
    async fn a_paste_below_output_about_data_is_submitted() {
        const OUTPUT: &str =
            "\x1b[2J\x1b[HTo do:\r\n  \u{2610} Share usage data with the developers\r\n\r\n";
        let rule = "\u{2500}".repeat(80);
        for paste in [
            "continue",
            "yes, do that",
            "[Pasted text #1 +20 lines]",
            "[agent message from a session, not typed by a person]",
        ] {
            for (agent, line) in [
                (
                    QuestionAgent::Claude,
                    format!("{rule}\r\n\u{276f} {paste}\r\n{rule}\r\n  ? for shortcuts"),
                ),
                (
                    QuestionAgent::AntiGravity,
                    format!("{rule}\r\n> {paste}\r\n{rule}\r\n? for shortcuts"),
                ),
                (
                    QuestionAgent::Codex,
                    format!("\u{203a} {paste}\r\n\r\n  model \u{b7} /work"),
                ),
                (
                    QuestionAgent::Gemini,
                    format!("{rule}\r\n > {paste}\r\n{rule}\r\n ~/work"),
                ),
            ] {
                let mut recorder = Recorder::new(agent);
                recorder.draw(ms(0), OUTPUT).await;
                assert!(
                    recorder.pipe.data_consent_dialog_on_screen(),
                    "{agent:?}: control"
                );
                recorder.draw(ms(100), &format!("{OUTPUT}{line}")).await;
                recorder.paste("hello");
                assert_eq!(
                    recorder.injection.operator_input(b"next", Instant::now()),
                    None,
                    "held until the submit is confirmed"
                );
                press_submit_key(
                    Some(&recorder.pipe),
                    &mut recorder.session,
                    &mut recorder.injection,
                );
                assert_eq!(recorder.typed(), "\r", "{agent:?}: {paste:?}");
                assert_eq!(recorder.injection.status_notice(), None);
            }
        }
    }

    /// A blank screen after a dialog is the pause before the next page: no
    /// held frame goes out, and a new one is held.
    #[tokio::test]
    async fn nothing_is_typed_on_the_blank_screen_between_two_pages() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.pipe.on_settled();
        recorder.draw(ms(500), "\x1b[2J\x1b[H").await;
        recorder.pipe.on_settled();
        assert!(!recorder.pipe.is_parked(), "the first page is over");
        recorder.offer(OwnReplay, "task");
        for at in [700, 900, 2_000] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "");
        recorder.draw(ms(3_000), &prompt("")).await;
        recorder.look(ms(3_150));
        recorder.look(ms(3_300));
        assert_eq!(recorder.typed(), "task", "control: the prompt releases it");

        // The same when the first page went before the pipe had settled on it.
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.draw(ms(500), "\x1b[2J\x1b[H").await;
        for at in [700, 900, 2_000] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "");
    }

    /// A question that takes the dialog's place holds the frame too: the text
    /// would answer it. It names no data, so only the question recognizer sees
    /// it.
    #[tokio::test]
    async fn a_question_after_the_dialog_holds_the_input_too() {
        let mut recorder = Recorder::new(QuestionAgent::Gemini);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.draw(ms(500), QUESTION).await;
        assert!(
            !recorder.pipe.data_consent_dialog_on_screen(),
            "control: no consent dialog"
        );
        for at in [700, 900, 2_000] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "");
        recorder.draw(ms(3_000), "\x1b[2J\x1b[H>   Type your message").await;
        recorder.look(ms(3_150));
        recorder.look(ms(3_300));
        assert_eq!(recorder.typed(), "task", "control: released at the prompt");
    }

    /// The submit key follows its text no sooner than the submit delay, however
    /// early the screen settles after the echo.
    #[tokio::test]
    async fn a_held_submit_key_keeps_its_distance_from_its_text() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.offer(OwnReplay, "\r");
        recorder.draw(ms(1_000), &prompt("")).await;
        recorder.look(ms(1_150));
        recorder.look(ms(1_300));
        assert_eq!(recorder.typed(), "task");
        recorder.look(ms(1_301));
        assert_eq!(recorder.typed(), "", "one frame per release");
        recorder.draw(ms(1_310), &prompt("task")).await;
        recorder.look(ms(1_460));
        recorder.look(ms(1_620));
        recorder.look(ms(1_799));
        assert_eq!(recorder.typed(), "", "the submit delay is not over");
        recorder.look(ms(1_800));
        assert_eq!(recorder.typed(), "\r");
    }

    /// The resume prompt belongs to its episode: once that closed, which the
    /// person's answer to the dialog does, it is not typed any more. The
    /// session's first input stays.
    #[tokio::test]
    async fn a_held_resume_prompt_goes_with_its_episode() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OverloadResume, "resume");
        recorder.offer(OwnReplay, "task");
        recorder.offer(OverloadResume, "\r");
        recorder.resume_episode_open = false;
        recorder.draw(ms(1_000), &prompt("")).await;
        for at in [1_150, 1_300, 2_000, 2_200, 3_000, 3_200] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "task");
        assert!(!recorder.own.is_holding());

        // Control: while the episode is open the prompt is typed.
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OverloadResume, "resume");
        recorder.draw(ms(1_000), &prompt("")).await;
        recorder.look(ms(1_150));
        recorder.look(ms(1_300));
        assert_eq!(recorder.typed(), "resume");
    }

    /// Text the person began after the dialog is theirs: the held text waits
    /// until they have submitted it.
    #[tokio::test]
    async fn held_text_is_not_added_to_the_persons_draft() {
        let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
        recorder.draw(ms(0), DIALOG).await;
        recorder.offer(OwnReplay, "task");
        recorder.offer(Remote, "\r");
        recorder.offer(Remote, "wait");
        recorder.typed();
        recorder.draw(ms(1_000), &prompt("wait")).await;
        for at in [1_150, 1_300, 2_000] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "", "the draft is on screen");
        recorder.offer(Remote, "\r");
        assert_eq!(recorder.typed(), "\r");
        recorder.draw(ms(3_000), &prompt("")).await;
        recorder.look(ms(3_150));
        recorder.look(ms(3_300));
        assert_eq!(recorder.typed(), "task");
    }

    /// The submit key that is due after a paste is not pressed into a dialog that
    /// came up meanwhile, in output the loop has not taken, and an Enter the
    /// operator typed for the composer is not sent either. Control: without the
    /// dialog the key is pressed.
    #[tokio::test]
    async fn the_submit_key_after_a_paste_is_not_pressed_into_a_dialog() {
        for dialog in [false, true] {
            let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
            recorder.draw(ms(0), &prompt("hello")).await;
            recorder.paste("hello");
            assert_eq!(
                recorder.injection.operator_input(b"\r", Instant::now()),
                None
            );
            if dialog {
                recorder.queue(DIALOG);
            }
            press_submit_key(
                Some(&recorder.pipe),
                &mut recorder.session,
                &mut recorder.injection,
            );
            assert_eq!(recorder.typed(), if dialog { "" } else { "\r" });
            assert_eq!(
                recorder.injection.status_notice().is_some(),
                dialog,
                "the operator is told"
            );
            let acks = recorder.injection.take_prompt_acks();
            assert_eq!(
                matches!(acks.as_slice(), [ack] if matches!(ack.outcome, PromptOutcome::Ambiguous(_))),
                dialog,
                "{acks:?}"
            );
        }
    }

    /// The submit key is not pressed again into a dialog that came up after the
    /// first press, although the text still seems to be in the composer. Control:
    /// without the dialog it is.
    #[tokio::test]
    async fn the_submit_key_is_not_pressed_again_into_a_dialog() {
        for dialog in [false, true] {
            let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
            recorder.draw(ms(0), &prompt("hello")).await;
            recorder.paste("hello");
            press_submit_key(
                Some(&recorder.pipe),
                &mut recorder.session,
                &mut recorder.injection,
            );
            assert_eq!(recorder.typed(), "\r", "control: the first press");
            assert_eq!(
                recorder.injection.operator_input(b"\r", Instant::now()),
                None
            );
            if dialog {
                recorder.queue(DIALOG);
            }
            confirm_submit(
                Some(&recorder.pipe),
                &mut recorder.session,
                &mut recorder.injection,
                ah_agent_activity::declaration_for("agy"),
            );
            assert_eq!(recorder.typed(), if dialog { "" } else { "\r" });
        }
    }

    /// The two frames the real driver types after a provider overload, over a
    /// capture that reports the provider recovered: the prompt and its Enter.
    async fn resume_frames() -> Vec<OwnFrame> {
        use super::super::overload_resume_driver::tests::{
            config, drive, opened, scripted_capture,
        };
        use super::super::overload_resume_driver::{OverloadResumeDriver, ResumeAction};

        let (link, capture) = scripted_capture(vec![
            ah_core::expected_events_client::overload_probe_outcomes::RECOVERED,
        ]);
        let mut driver = OverloadResumeDriver::new(opened(config(5)), link, ms(50));
        let enter = ResumeAction::Type(OwnFrame::new(b"\r".to_vec()));
        let taken = drive(&mut driver, Duration::from_secs(10), |actions| {
            actions.contains(&enter)
        })
        .await;
        capture.abort();
        let frames: Vec<OwnFrame> = taken
            .into_iter()
            .filter_map(|(_, action)| match action {
                ResumeAction::Type(frame) => Some(frame),
                ResumeAction::Record(_) => None,
            })
            .collect();
        assert_eq!(frames.len(), 2, "the prompt and its Enter: {frames:?}");
        frames
    }

    /// After a provider overload, neither the resume prompt nor its Enter is
    /// typed while the dialog shows: both frames come from the real driver, over
    /// a capture that reports the provider recovered, and go where the loop
    /// sends them. Once the dialog is gone they are typed, in order. Control:
    /// without a dialog they are typed at once.
    #[tokio::test]
    async fn the_overload_resume_types_neither_its_prompt_nor_its_enter_into_a_dialog() {
        for dialog in [false, true] {
            let frames = resume_frames().await;
            let whole: String =
                frames.iter().map(|frame| String::from_utf8_lossy(&frame.0)).collect();

            let mut recorder = Recorder::new(QuestionAgent::AntiGravity);
            let screen = if dialog {
                DIALOG.to_string()
            } else {
                prompt("")
            };
            recorder.draw(ms(0), &screen).await;
            for frame in frames {
                recorder.own.type_resume_frame(
                    Some(&recorder.pipe),
                    &mut recorder.session,
                    &mut recorder.injection,
                    &recorder.attended,
                    frame,
                );
            }
            if !dialog {
                assert_eq!(recorder.typed(), whole, "control");
                continue;
            }
            for at in [200, 700, 1_200] {
                recorder.look(ms(at));
            }
            assert_eq!(recorder.typed(), "", "neither, while the dialog shows");
            recorder.draw(ms(2_000), &prompt("")).await;
            for at in [2_200, 2_700, 3_200, 3_700] {
                recorder.look(ms(at));
            }
            assert_eq!(recorder.typed(), whole, "after the dialog");
        }
    }
    /// Claude Code's own confirmation of a destructive command, as captured; its
    /// default is `Yes`.
    fn safety_prompt() -> String {
        let screen = include_str!(
            "../../../ah-scenario-format/tests/golden-screens/claude_safety_272_rm_critical_path.screen"
        );
        format!("\x1b[2J\x1b[H{}", screen.replace('\n', "\r\n"))
    }

    /// The submit key after a paste does not answer a safety prompt that came up
    /// meanwhile, in output the loop has not taken. It is put off, not lost: once
    /// the prompt is gone it is pressed.
    #[tokio::test]
    async fn the_submit_key_after_a_paste_does_not_answer_a_safety_prompt() {
        let mut recorder = Recorder::new(QuestionAgent::Claude);
        recorder.draw(ms(0), READY).await;
        recorder.paste("hello");
        recorder.queue(&safety_prompt());
        let press = |recorder: &mut Recorder| {
            press_submit_key(
                Some(&recorder.pipe),
                &mut recorder.session,
                &mut recorder.injection,
            );
        };
        press(&mut recorder);
        assert_eq!(recorder.typed(), "", "no key into the safety prompt");
        recorder.draw(ms(500), READY).await;
        press(&mut recorder);
        assert_eq!(recorder.typed(), "\r", "after it");
    }

    /// Nor does the submit key's second press, when the text still seems to be in
    /// the composer. Control: once the prompt is gone it is pressed.
    #[tokio::test]
    async fn the_submit_key_pressed_again_does_not_answer_a_safety_prompt() {
        let mut recorder = Recorder::new(QuestionAgent::Claude);
        recorder.draw(ms(0), READY).await;
        recorder.paste("hello");
        press_submit_key(
            Some(&recorder.pipe),
            &mut recorder.session,
            &mut recorder.injection,
        );
        assert_eq!(recorder.typed(), "\r", "the first press");
        // The input line with the text in it, as agy draws it: what the
        // confirmation reads as not submitted.
        recorder.draw(ms(100), &prompt("hello")).await;
        recorder.queue(&safety_prompt());
        let confirm = |recorder: &mut Recorder| {
            confirm_submit(
                Some(&recorder.pipe),
                &mut recorder.session,
                &mut recorder.injection,
                ah_agent_activity::declaration_for("agy"),
            );
        };
        confirm(&mut recorder);
        assert_eq!(recorder.typed(), "", "no key into the safety prompt");
        recorder.draw(ms(500), &prompt("hello")).await;
        confirm(&mut recorder);
        assert_eq!(recorder.typed(), "\r", "after it");
    }

    /// Nor do the overload resume's prompt and Enter: they wait and are typed in
    /// order once the safety prompt is gone.
    #[tokio::test]
    async fn the_overload_resume_does_not_answer_a_safety_prompt() {
        let frames = resume_frames().await;
        let whole: String = frames.iter().map(|frame| String::from_utf8_lossy(&frame.0)).collect();
        let mut recorder = Recorder::new(QuestionAgent::Claude);
        recorder.draw(ms(0), &safety_prompt()).await;
        for frame in frames {
            recorder.own.type_resume_frame(
                Some(&recorder.pipe),
                &mut recorder.session,
                &mut recorder.injection,
                &recorder.attended,
                frame,
            );
        }
        for at in [200, 700, 1_200] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), "", "nothing into the safety prompt");
        recorder.draw(ms(2_000), READY).await;
        for at in [2_200, 2_700, 3_200, 3_700] {
            recorder.look(ms(at));
        }
        assert_eq!(recorder.typed(), whole, "after it");
    }
}
