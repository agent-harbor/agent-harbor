// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The recorder's driver of overload-resume episodes (HD-AREQ6,
//! `specs/Halt-Discovery.md` § "The recorder resumes the session").
//!
//! The episode rule and its schedule are pure state in
//! [`ah_recorder::overload_resume::OverloadResumeTracker`]; this driver owns
//! the clock and the side effects. It lives in the recorder's main loop as
//! one `select!` arm ([`OverloadResumeDriver::next_step`]) and never blocks
//! it: the provider probe runs in a task of its own and its answer comes
//! back through that same arm.
//!
//! - **Wake.** When the open episode's next wake is due, the driver takes it
//!   ([`OverloadResumeTracker::wake_at`]) and asks the capture proxy to probe
//!   the provider ([`OverloadProbeLink::probe`]).
//! - **Probe answered.** The answer goes to the tracker
//!   ([`OverloadResumeTracker::probe_result_at`]), whose `wake` event is
//!   recorded. Only a recovered probe types the prompt: pasted (bracketed
//!   when the agent turned bracketed paste on), then the submit key after the
//!   recorder's submit delay, both as
//!   [`super::InjectedInputOrigin::OverloadResume`] input, Agent Harbor's
//!   own. The last attempt's other outcomes record the episode's close.
//! - **Human input** ends the episode ([`OverloadResumeDriver::observe_attention`]):
//!   the session's attended clock, which only a human's input moves
//!   (`observe_operator_input` stamps it for
//!   [`super::OperatorInputSource::Human`] alone), moved after the episode
//!   opened.
//! - **Session end** closes the episode as `session_ended`
//!   ([`OverloadResumeDriver::session_ended`]).
//! - **A new turn** (the prompt pasted, a human's input) is told to the
//!   capture while a held sequence is open, so its cap on one turn's hold
//!   restarts for that turn (HD-AREQ7 per turn,
//!   [`OverloadProbeLink::turn_started`]).
//! - **Abandoned.** An episode still open when its schedule's span has
//!   passed closes as `abandoned`
//!   ([`ah_recorder::overload_resume::OverloadResumeTracker::abandon_overdue_at`]).
//!
//! The headless passthrough recorder (`--passthrough --headless`) runs the
//! episode rule but no driver: it has no way to type into the agent, so its
//! episodes open and close only (see the spec's "The recorder resumes the
//! session").
//!
//! [`OverloadResumeTracker::wake_at`]: ah_recorder::overload_resume::OverloadResumeTracker::wake_at
//! [`OverloadResumeTracker::probe_result_at`]: ah_recorder::overload_resume::OverloadResumeTracker::probe_result_at

use std::time::Duration;

use ah_core::expected_events_client::OverloadProbeReply;
use ah_recorder::overload_resume::{
    EpisodeCloseReason, OverloadResumeMonitor, ProbeDecision, ProbeOutcome, WakeProbe,
};
use ah_rest_api_contract::types::SessionEvent;
use tracing::{debug, info};

use super::overload_probe::OverloadProbeLink;
use super::own_input::OwnFrame;

/// The key that submits the pasted prompt: a carriage return, as a terminal
/// sends for Enter, and as the `--initial-input` replay submits.
const SUBMIT_KEY: &[u8] = b"\r";

/// What this recorder declares to the command it records about the cap on
/// one turn's total overload hold (HD-AREQ7, `specs/Halt-Discovery.md` →
/// "One turn's hold is capped"): the cap of `config` (the launcher's
/// `[anti_halting.overload_resume]`, else the defaults), for the capture
/// proxy that command starts. Only this recorder declares it, because only
/// it runs the resume schedule that takes over a turn the cap ended (the
/// headless passthrough recorder does not), and only when the capture can
/// reach it (`has_endpoint`: a notification socket or sink, without which
/// it never learns of a hand-off) and it is not nested in an enclosing
/// capture, whose own recorder declared what applies.
pub(crate) fn max_turn_hold_declaration(
    has_endpoint: bool,
    nested: bool,
    config: Option<&ah_recorder::overload_resume::OverloadResumeConfig>,
) -> Option<(String, String)> {
    if !has_endpoint || nested {
        return None;
    }
    match config {
        Some(config) => config.max_turn_hold_declaration(),
        None => ah_recorder::overload_resume::OverloadResumeConfig::default()
            .max_turn_hold_declaration(),
    }
}

/// Wall-clock now, in ms since the Unix epoch: the tracker's clock, which
/// the proxy's notices and the AHR events share, and the `now_ms` the loop
/// passes the driver.
pub(crate) fn now_ms() -> u64 {
    u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or(0)
}

/// A probe's answer, as its task hands it back to the loop.
#[derive(Debug)]
pub(crate) struct ProbeAnswer {
    /// The wake that asked.
    pub(crate) wake: WakeProbe,
    /// What the probe found.
    pub(crate) outcome: ProbeOutcome,
    /// The capture's reply (status and description), for the log.
    pub(crate) reply: OverloadProbeReply,
}

/// What woke the driver's arm of the loop.
#[derive(Debug)]
pub(crate) enum ResumeStep {
    /// An observed event changed the schedule; nothing to do but read it
    /// again on the next round.
    ScheduleChanged,
    /// The open episode's next wake is due.
    WakeDue,
    /// A probe answered.
    ProbeAnswered(ProbeAnswer),
    /// The pasted prompt's submit key is due.
    SubmitDue,
    /// The open episode has outlived its schedule's span.
    AbandonDue,
}

/// What the loop does for the driver: record an event in the AHR, or type
/// bytes into the agent as [`super::InjectedInputOrigin::OverloadResume`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ResumeAction {
    /// Record this session event. Boxed: a session event is far larger
    /// than the bytes the other variant carries.
    Record(Box<SessionEvent>),
    /// Type this frame into the agent, through
    /// [`super::own_input::OwnInput::type_frame`]: nothing else can read it.
    Type(OwnFrame),
}

/// The overload-resume driver of one recording. See the module docs.
pub(crate) struct OverloadResumeDriver {
    monitor: OverloadResumeMonitor,
    link: OverloadProbeLink,
    schedule: tokio::sync::watch::Receiver<u64>,
    /// The probe in flight (one at most: a wake waits for its answer). A
    /// set, so dropping the driver aborts it.
    probes: tokio::task::JoinSet<ProbeAnswer>,
    /// How long after the paste the submit key is typed.
    submit_delay: Duration,
    /// When the submit key is due, while a pasted prompt waits for it.
    submit_due: Option<tokio::time::Instant>,
    /// The attended clock's value last seen ([`Self::observe_attention`]).
    attention_seen_ns: u64,
}

impl OverloadResumeDriver {
    /// Drive the episodes `monitor` tracks, probing through `link`, typing
    /// the submit key `submit_delay` after the prompt's paste.
    pub(crate) fn new(
        monitor: OverloadResumeMonitor,
        link: OverloadProbeLink,
        submit_delay: Duration,
    ) -> Self {
        let schedule = monitor.subscribe_schedule();
        Self {
            monitor,
            link,
            schedule,
            probes: tokio::task::JoinSet::new(),
            submit_delay,
            submit_due: None,
            attention_seen_ns: 0,
        }
    }

    /// Wait for the driver's next step. Cancel-safe: the loop's `select!`
    /// drops it whenever another arm wins, and calls it again next round,
    /// when the next wake is read afresh.
    pub(crate) async fn next_step(&mut self) -> ResumeStep {
        let (wake_at, abandon_at) = self.monitor.with_tracker(|tracker| {
            // A time too far ahead to represent is never reached.
            let at = |at_ms: u64| {
                tokio::time::Instant::now()
                    .checked_add(Duration::from_millis(at_ms.saturating_sub(now_ms())))
            };
            (
                tracker.next_wake().and_then(at),
                tracker.abandon_due_at().and_then(at),
            )
        });
        let submit_due = self.submit_due;
        let probing = !self.probes.is_empty();
        tokio::select! {
            // The monitor holds the sender for as long as the driver holds
            // the monitor, so this never resolves to an error.
            Ok(()) = self.schedule.changed() => ResumeStep::ScheduleChanged,
            Some(joined) = self.probes.join_next(), if probing => match joined {
                Ok(answer) => ResumeStep::ProbeAnswered(answer),
                // The probe task panicked: the wake stays in flight, and the
                // episode waits for a human, the sequence's answer or the
                // session's end. Not expected; the link returns, it does not
                // panic.
                Err(error) => {
                    tracing::warn!(%error, "the overload-resume probe task failed");
                    ResumeStep::ScheduleChanged
                }
            },
            () = sleep_until(wake_at) => ResumeStep::WakeDue,
            () = sleep_until(submit_due) => ResumeStep::SubmitDue,
            () = sleep_until(abandon_at) => ResumeStep::AbandonDue,
        }
    }

    /// Act on `step` at `now_ms`; `bracketed_paste` is whether the agent
    /// turned bracketed paste on. Returns what the loop records and types,
    /// in order.
    pub(crate) fn on_step(
        &mut self,
        step: ResumeStep,
        now_ms: u64,
        bracketed_paste: bool,
    ) -> Vec<ResumeAction> {
        match step {
            ResumeStep::ScheduleChanged => Vec::new(),
            ResumeStep::WakeDue => {
                if let Some(wake) = self.monitor.with_tracker(|tracker| tracker.wake_at(now_ms)) {
                    debug!(
                        attempt = wake.attempt,
                        probe_id = wake.probe_id,
                        sequence = %wake.sequence_id,
                        "overload resume: probing the provider"
                    );
                    let link = self.link.clone();
                    let config = self.monitor.with_tracker(|tracker| tracker.config().clone());
                    self.probes.spawn(async move {
                        let (outcome, reply) = link.probe(&wake, &config).await;
                        ProbeAnswer {
                            wake,
                            outcome,
                            reply,
                        }
                    });
                }
                Vec::new()
            }
            ResumeStep::ProbeAnswered(answer) => {
                let ProbeAnswer {
                    wake,
                    outcome,
                    reply,
                } = answer;
                info!(
                    attempt = wake.attempt,
                    outcome = outcome.as_str(),
                    status = reply.status,
                    detail = %reply.detail,
                    "overload resume: the provider probe answered"
                );
                let Some((event, decision)) = self.monitor.with_tracker(|tracker| {
                    tracker.probe_result_at(wake.probe_id, outcome, now_ms)
                }) else {
                    // The episode closed while the probe was out.
                    return Vec::new();
                };
                let mut actions = vec![ResumeAction::Record(Box::new(event))];
                match decision {
                    ProbeDecision::TypePrompt => {
                        // The prompt starts a new turn: the capture's cap
                        // restarts for it, before the submit key sends it.
                        let (prompt, held) = self.monitor.with_tracker(|tracker| {
                            (tracker.config().prompt.clone(), tracker.new_turn_at(now_ms))
                        });
                        if let Some(sequence) = held {
                            self.link.turn_started(sequence);
                        }
                        actions.push(ResumeAction::Type(OwnFrame::new(
                            super::build_paste_payload(&prompt, bracketed_paste),
                        )));
                        self.submit_due = Some(tokio::time::Instant::now() + self.submit_delay);
                    }
                    ProbeDecision::WaitAgain => {}
                    ProbeDecision::Exhausted(closed) => actions.push(ResumeAction::Record(closed)),
                }
                actions
            }
            ResumeStep::SubmitDue => {
                self.submit_due = None;
                // Only while the episode still waits for this prompt: one a
                // human ended meanwhile has their text in the composer now.
                if self.monitor.with_tracker(|tracker| tracker.prompt_sent_at(now_ms)) {
                    vec![ResumeAction::Type(OwnFrame::new(SUBMIT_KEY.to_vec()))]
                } else {
                    Vec::new()
                }
            }
            ResumeStep::AbandonDue => match self.monitor.abandon_overdue_at(now_ms) {
                Some(closed) => {
                    info!("overload resume: the episode outlived its schedule; abandoned");
                    self.probes.abort_all();
                    self.submit_due = None;
                    vec![ResumeAction::Record(Box::new(closed))]
                }
                None => Vec::new(),
            },
        }
    }

    /// Read the session's attended clock, `attended_at_ns` (ns since the
    /// Unix epoch, stamped by a human's input alone): when it moved since
    /// the last read, a human typed into the session. That begins a new
    /// turn, which the capture is told of while a held sequence is open
    /// (HD-AREQ7 per turn), and, at or after the open episode opened, ends
    /// the episode ([`EpisodeCloseReason::HumanInput`]). Returns the close
    /// to record.
    ///
    /// The loop reads it at the top of every round, so the input a round's
    /// arm wrote is read the next round.
    pub(crate) fn observe_attention(
        &mut self,
        attended_at_ns: u64,
        now_ms: u64,
    ) -> Option<SessionEvent> {
        if attended_at_ns == self.attention_seen_ns {
            return None;
        }
        self.attention_seen_ns = attended_at_ns;
        let typed_at_ms = attended_at_ns / 1_000_000;
        let (closed, held) = self.monitor.with_tracker(|tracker| {
            let typed_in_episode = tracker
                .open_episode()
                .is_some_and(|episode| typed_at_ms >= episode.opened_at_ms);
            let closed = if typed_in_episode {
                tracker.close_for_human_input(now_ms)
            } else {
                None
            };
            (closed, tracker.new_turn_at(typed_at_ms))
        });
        if let Some(sequence) = held {
            self.link.turn_started(sequence);
        }
        closed
    }

    /// Whether an episode is open. A resume prompt typed for one that closed
    /// has no purpose any more.
    pub(crate) fn episode_open(&self) -> bool {
        self.monitor.with_tracker(|tracker| tracker.open_episode().is_some())
    }

    /// The session ended (the agent exited, or the recorder is closing the
    /// session): close the open episode as
    /// [`EpisodeCloseReason::SessionEnded`], and stop any probe in flight.
    /// Returns the close to record.
    pub(crate) fn session_ended(&mut self, now_ms: u64) -> Option<SessionEvent> {
        self.probes.abort_all();
        self.submit_due = None;
        self.monitor
            .with_tracker(|tracker| tracker.close_at(EpisodeCloseReason::SessionEnded, now_ms))
    }
}

/// Sleep until `at`, or forever without one.
async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
pub(super) mod tests {
    //! The driver over a real tracker, real tokio timers (scaled down
    //! through the configuration, never mocked) and a real
    //! `ExpectedEventsClient` connection to a scripted capture.
    //!
    //! Mock, justified: the capture's end of the notification connection is
    //! scripted in the test over an in-memory stream, answering each probe
    //! frame it reads with the outcome the test needs. That is all a proxy
    //! does with that frame on this connection; the real proxy's probing is
    //! covered by `llm-api-proxy`'s `tests/overload_probe.rs`, and the whole
    //! chain by the `codex_overload_resume_episode.rs` end-to-end cells.

    use super::*;
    use ah_core::expected_events_client::{
        ExpectedEventRequest, ExpectedEventResponse, ExpectedEventsClient, OverloadProbeResultData,
        overload_probe_outcomes,
    };
    use ah_recorder::overload_resume::OverloadResumeConfig;
    use ah_rest_api_contract::types::{
        AwaitingInputKind, OVERLOAD_HOLD_PHASE_HANDED_OFF, SessionOverloadResumeEvent,
        SessionProxyOverloadHoldEvent,
    };
    use ssz::{Decode as _, Encode as _};
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    const PROMPT: &str = "Please resume.";

    /// The cap reaches the recorded command's capture only from a recorder
    /// that can resume the turn: one the capture reaches, not nested, with
    /// the resume on; the launcher's cap, else the 60m default.
    #[test]
    fn the_max_turn_hold_is_declared_by_a_recorder_that_resumes() {
        let env = ah_domain_types::overload_timing::OVERLOAD_MAX_TURN_HOLD_ENV.to_string();
        let scaled = OverloadResumeConfig {
            max_hold: Duration::from_millis(2_500),
            ..config(3)
        };
        assert_eq!(
            max_turn_hold_declaration(true, false, Some(&scaled)),
            Some((env.clone(), "2500".to_string()))
        );
        assert_eq!(
            max_turn_hold_declaration(true, false, None),
            Some((env, "3600000".to_string())),
            "no launcher configuration: the default"
        );
        assert_eq!(max_turn_hold_declaration(false, false, Some(&scaled)), None);
        assert_eq!(max_turn_hold_declaration(true, true, Some(&scaled)), None);
        assert_eq!(
            max_turn_hold_declaration(true, false, Some(&config(0))),
            None
        );
    }

    pub(in super::super) fn config(max_attempts: u32) -> OverloadResumeConfig {
        OverloadResumeConfig {
            max_attempts,
            first_interval: Duration::from_millis(200),
            max_interval: Duration::from_millis(400),
            prompt: PROMPT.to_string(),
            ..OverloadResumeConfig::default()
        }
    }

    /// A monitor under `config` whose episode for `seq` has just opened.
    pub(in super::super) fn opened(config: OverloadResumeConfig) -> OverloadResumeMonitor {
        let monitor = OverloadResumeMonitor::new(config);
        monitor.observe(&SessionEvent::ProxyOverloadHold(
            SessionProxyOverloadHoldEvent {
                sequence_id: b"seq".to_vec(),
                phase: OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes().to_vec(),
                outcome: Vec::new(),
                transport: b"rewriting-http".to_vec(),
                attempts: 1,
                waited_ms: 10,
                retry_after_secs: 1,
                handoffs: 1,
                held_ms: 10,
                timestamp: 1,
            },
        ));
        assert!(
            monitor
                .observe(&SessionEvent::session_awaiting_input_kind(
                    "codex-task-complete",
                    AwaitingInputKind::TurnEnded,
                    2,
                ))
                .is_some(),
            "the episode opened"
        );
        monitor
    }

    /// A link to a capture that answers the probes it reads with `answers`,
    /// in order, then stays silent.
    pub(in super::super) fn scripted_capture(
        answers: Vec<u8>,
    ) -> (OverloadProbeLink, tokio::task::JoinHandle<()>) {
        let (capture, recorder) = tokio::io::duplex(64 * 1024);
        let mut client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let link = OverloadProbeLink::default();
        link.attach(client.overload_prober());
        let task = tokio::spawn(async move {
            // The recorder's listener keeps reading the connection, which
            // delivers the answers to the waiting probe.
            let _reader = tokio::spawn(async move { while client.recv_request().await.is_ok() {} });
            let (mut read, mut write) = tokio::io::split(capture);
            let mut answers = std::collections::VecDeque::from(answers);
            while let Some(&outcome) = answers.front() {
                let mut len = [0u8; 4];
                if read.read_exact(&mut len).await.is_err() {
                    break;
                }
                let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
                read.read_exact(&mut frame).await.expect("probe frame");
                let probe = match ExpectedEventResponse::from_ssz_bytes(&frame).expect("decode") {
                    ExpectedEventResponse::OverloadProbe(probe) => {
                        answers.pop_front();
                        probe
                    }
                    // A new turn the driver reports (a human's input, the
                    // typed prompt): nothing answers it.
                    ExpectedEventResponse::OverloadTurnStarted(_) => continue,
                    other => panic!("expected a probe frame, got {other:?}"),
                };
                let bytes = ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
                    sequence_id: probe.sequence_id,
                    probe_id: probe.probe_id,
                    outcome,
                    status: 200,
                    detail: Vec::new(),
                })
                .as_ssz_bytes();
                write.write_all(&(bytes.len() as u32).to_le_bytes()).await.expect("write");
                write.write_all(&bytes).await.expect("write");
            }
            // Hold the connection open, silent, until the test ends.
            std::future::pending::<()>().await;
        });
        (link, task)
    }

    fn resume_event(action: &ResumeAction) -> &SessionOverloadResumeEvent {
        match action {
            ResumeAction::Record(event) => match event.as_ref() {
                SessionEvent::OverloadResume(event) => event,
                other => panic!("expected an overload-resume event, got {other:?}"),
            },
            other => panic!("expected an overload-resume event, got {other:?}"),
        }
    }

    /// Run the driver as the loop's arm does until `until` says stop or
    /// `limit` passes; returns every action with when it was taken.
    pub(in super::super) async fn drive(
        driver: &mut OverloadResumeDriver,
        limit: Duration,
        mut until: impl FnMut(&[ResumeAction]) -> bool,
    ) -> Vec<(tokio::time::Instant, ResumeAction)> {
        let deadline = tokio::time::Instant::now() + limit;
        let mut taken = Vec::new();
        loop {
            let step = tokio::select! {
                step = driver.next_step() => step,
                () = tokio::time::sleep_until(deadline) => break,
            };
            let actions = driver.on_step(step, now_ms(), true);
            let stop = until(&actions);
            let at = tokio::time::Instant::now();
            taken.extend(actions.into_iter().map(|action| (at, action)));
            if stop {
                break;
            }
        }
        taken
    }

    /// The capture finds the provider overloaded, then recovered: the first
    /// wake records `overloaded` and types nothing; the second records
    /// `recovered` with `prompted`, pastes the prompt bracketed, and types
    /// the submit key after the submit delay.
    #[tokio::test]
    async fn a_recovered_probe_pastes_the_prompt_then_submits_it() {
        let monitor = opened(config(5));
        let (link, capture) = scripted_capture(vec![
            overload_probe_outcomes::OVERLOADED,
            overload_probe_outcomes::RECOVERED,
        ]);
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(150));
        let started = tokio::time::Instant::now();
        let taken = drive(&mut driver, Duration::from_secs(10), |actions| {
            actions
                .iter()
                .any(|action| action == &ResumeAction::Type(OwnFrame::new(b"\r".to_vec())))
        })
        .await;
        capture.abort();
        let actions: Vec<&ResumeAction> = taken.iter().map(|(_, action)| action).collect();
        assert_eq!(actions.len(), 4, "{actions:?}");
        let first = resume_event(actions[0]);
        assert_eq!(
            (
                first.state.as_slice(),
                first.attempt,
                first.probe.as_slice(),
                first.prompted
            ),
            (&b"wake"[..], 1, &b"overloaded"[..], false)
        );
        let second = resume_event(actions[1]);
        assert_eq!(
            (
                second.state.as_slice(),
                second.attempt,
                second.probe.as_slice(),
                second.prompted
            ),
            (&b"wake"[..], 2, &b"recovered"[..], true)
        );
        assert_eq!(
            actions[2],
            &ResumeAction::Type(OwnFrame::new(
                format!("\x1b[200~{PROMPT}\x1b[201~").into_bytes()
            )),
            "the prompt, pasted"
        );
        assert_eq!(
            actions[3],
            &ResumeAction::Type(OwnFrame::new(b"\r".to_vec()))
        );
        let submit_gap = taken[3].0 - taken[2].0;
        assert!(
            submit_gap >= Duration::from_millis(150),
            "the submit key waits the submit delay: {submit_gap:?}"
        );
        // Wake 1 after 200 ms, wake 2 400 ms after wake 1's answer.
        assert!(
            taken[1].0 - started >= Duration::from_millis(600),
            "the second wake waited its doubled interval: {:?}",
            taken[1].0 - started
        );
        assert_eq!(
            monitor.with_tracker(|tracker| tracker.next_wake()),
            None,
            "the resumed turn runs; its end re-arms"
        );
    }

    /// The capture never finds the provider answering: exactly
    /// `max_attempts` wakes, then the close, and nothing is typed.
    #[tokio::test]
    async fn exhausted_wakes_type_nothing() {
        let monitor = opened(config(3));
        let (link, capture) = scripted_capture(vec![overload_probe_outcomes::OVERLOADED; 10]);
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(50));
        let taken = drive(&mut driver, Duration::from_secs(10), |actions| {
            actions.iter().any(|action| {
                matches!(action, ResumeAction::Record(event)
                    if matches!(event.as_ref(), SessionEvent::OverloadResume(event)
                        if event.state == b"closed"))
            })
        })
        .await;
        capture.abort();
        let actions: Vec<&ResumeAction> = taken.iter().map(|(_, action)| action).collect();
        assert!(
            actions.iter().all(|action| matches!(action, ResumeAction::Record(_))),
            "nothing typed: {actions:?}"
        );
        let states: Vec<(String, u32, String)> = actions
            .iter()
            .map(|action| {
                let event = resume_event(action);
                (
                    String::from_utf8_lossy(&event.state).into_owned(),
                    event.attempt.max(event.attempts),
                    String::from_utf8_lossy(&event.reason).into_owned(),
                )
            })
            .collect();
        assert_eq!(
            states,
            vec![
                ("wake".to_string(), 1, String::new()),
                ("wake".to_string(), 2, String::new()),
                ("wake".to_string(), 3, String::new()),
                ("closed".to_string(), 3, "attempts_exhausted".to_string()),
            ]
        );
        // Nothing more: the episode is closed.
        let after = drive(&mut driver, Duration::from_millis(600), |_| false).await;
        assert!(after.is_empty(), "{after:?}");
    }

    /// A human's input, read off the attended clock, closes the open
    /// episode, also while its probe is out, whose answer then types
    /// nothing; input from before the episode opened does not.
    #[tokio::test]
    async fn a_human_closes_the_episode_and_the_probe_types_nothing() {
        let before_ns = (now_ms() - 5_000) * 1_000_000;
        let monitor = opened(config(5));
        let (link, capture) = scripted_capture(vec![overload_probe_outcomes::RECOVERED]);
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(50));
        assert_eq!(
            driver.observe_attention(before_ns, now_ms()),
            None,
            "a keystroke before the episode opened"
        );
        assert_eq!(driver.observe_attention(before_ns, now_ms()), None);
        // Take the wake, then the human types before its answer is read.
        let step = driver.next_step().await;
        assert!(matches!(step, ResumeStep::WakeDue), "{step:?}");
        assert!(driver.on_step(step, now_ms(), true).is_empty());
        let typed_ns = now_ms() * 1_000_000;
        let closed = driver.observe_attention(typed_ns, now_ms()).expect("the human closed it");
        let closed = resume_event(&ResumeAction::Record(Box::new(closed))).clone();
        assert_eq!(
            (
                closed.state.as_slice(),
                closed.reason.as_slice(),
                closed.attempts
            ),
            (&b"closed"[..], &b"human_input"[..], 1)
        );
        assert_eq!(
            driver.observe_attention(typed_ns + 1, now_ms()),
            None,
            "closed once"
        );
        let taken = drive(&mut driver, Duration::from_millis(800), |_| false).await;
        capture.abort();
        assert!(
            taken.is_empty(),
            "the recovered answer types nothing: {taken:?}"
        );
    }

    /// A human who types between the paste and its submit key ends the
    /// episode, and the submit key is not typed: the composer holds the
    /// human's text too.
    #[tokio::test]
    async fn a_human_typing_before_the_submit_key_stops_it() {
        let monitor = opened(config(5));
        let (link, capture) = scripted_capture(vec![overload_probe_outcomes::RECOVERED]);
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(300));
        let pasted = drive(&mut driver, Duration::from_secs(10), |actions| {
            actions.iter().any(|action| matches!(action, ResumeAction::Type(_)))
        })
        .await;
        assert!(
            matches!(pasted.last(), Some((_, ResumeAction::Type(frame))) if *frame != OwnFrame::new(b"\r".to_vec())),
            "the prompt was pasted: {pasted:?}"
        );
        let closed = driver.observe_attention(now_ms() * 1_000_000, now_ms());
        assert!(closed.is_some(), "the human ended the episode");
        let taken = drive(&mut driver, Duration::from_millis(800), |_| false).await;
        capture.abort();
        assert!(taken.is_empty(), "no submit key after the human: {taken:?}");
    }

    /// A link to a capture that answers the probes it reads with `answers`,
    /// in order (later ones go unanswered), and reports the sequence each
    /// `OverloadTurnStarted` frame names on the returned channel.
    fn turn_reporting_capture(
        answers: Vec<u8>,
    ) -> (
        OverloadProbeLink,
        tokio::task::JoinHandle<()>,
        tokio::sync::mpsc::UnboundedReceiver<String>,
    ) {
        let (capture, recorder) = tokio::io::duplex(64 * 1024);
        let mut client = ExpectedEventsClient::from_stream(Box::new(recorder));
        let link = OverloadProbeLink::default();
        link.attach(client.overload_prober());
        let (turns_tx, turns) = tokio::sync::mpsc::unbounded_channel();
        let task = tokio::spawn(async move {
            let _reader = tokio::spawn(async move { while client.recv_request().await.is_ok() {} });
            let (mut read, mut write) = tokio::io::split(capture);
            let mut answers = answers.into_iter();
            loop {
                let mut len = [0u8; 4];
                if read.read_exact(&mut len).await.is_err() {
                    break;
                }
                let mut frame = vec![0u8; u32::from_le_bytes(len) as usize];
                read.read_exact(&mut frame).await.expect("frame");
                match ExpectedEventResponse::from_ssz_bytes(&frame).expect("decode") {
                    ExpectedEventResponse::OverloadTurnStarted(started) => {
                        let _ = turns_tx
                            .send(String::from_utf8_lossy(&started.sequence_id).into_owned());
                    }
                    ExpectedEventResponse::OverloadProbe(probe) => {
                        let Some(outcome) = answers.next() else {
                            continue;
                        };
                        let bytes =
                            ExpectedEventRequest::OverloadProbeResult(OverloadProbeResultData {
                                sequence_id: probe.sequence_id,
                                probe_id: probe.probe_id,
                                outcome,
                                status: 200,
                                detail: Vec::new(),
                            })
                            .as_ssz_bytes();
                        write.write_all(&(bytes.len() as u32).to_le_bytes()).await.expect("write");
                        write.write_all(&bytes).await.expect("write");
                    }
                    other => panic!("unexpected frame {other:?}"),
                }
            }
        });
        (link, task, turns)
    }

    /// The next sequence a new-turn frame named, within 5 s.
    async fn next_turn(turns: &mut tokio::sync::mpsc::UnboundedReceiver<String>) -> String {
        tokio::time::timeout(Duration::from_secs(5), turns.recv())
            .await
            .expect("a new-turn frame within 5 s")
            .expect("the capture is running")
    }

    /// D6b (HD-AREQ7 per turn): typing the resume prompt begins a new turn,
    /// so the driver tells the capture, naming the held sequence, before
    /// the submit key sends the turn's request: the capture's cap then
    /// restarts for it.
    #[tokio::test]
    async fn a_typed_prompt_tells_the_capture_its_turn_began() {
        let monitor = opened(config(5));
        let (link, capture, mut turns) =
            turn_reporting_capture(vec![overload_probe_outcomes::RECOVERED]);
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(300));
        let pasted = drive(&mut driver, Duration::from_secs(10), |actions| {
            actions.iter().any(|action| matches!(action, ResumeAction::Type(_)))
        })
        .await;
        assert!(
            matches!(pasted.last(), Some((_, ResumeAction::Type(frame))) if *frame != OwnFrame::new(b"\r".to_vec())),
            "the prompt was pasted: {pasted:?}"
        );
        assert_eq!(next_turn(&mut turns).await, "seq");
        capture.abort();
    }

    /// D6b: a human's input begins a new turn too: with a held sequence
    /// open, the driver tells the capture, whether or not an episode is
    /// open.
    #[tokio::test]
    async fn a_human_input_tells_the_capture_a_new_turn_began() {
        let monitor = OverloadResumeMonitor::new(config(5));
        let (link, capture, mut turns) = turn_reporting_capture(Vec::new());
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(50));
        assert_eq!(
            driver.observe_attention(now_ms() * 1_000_000, now_ms()),
            None
        );
        monitor.observe(&SessionEvent::ProxyOverloadHold(
            SessionProxyOverloadHoldEvent {
                sequence_id: b"held".to_vec(),
                phase: OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes().to_vec(),
                outcome: Vec::new(),
                transport: b"rewriting-http".to_vec(),
                attempts: 1,
                waited_ms: 10,
                retry_after_secs: 1,
                handoffs: 1,
                held_ms: 10,
                timestamp: now_ms(),
            },
        ));
        assert_eq!(
            driver.observe_attention(now_ms() * 1_000_000 + 1, now_ms()),
            None,
            "no episode to close"
        );
        assert_eq!(next_turn(&mut turns).await, "held");
        capture.abort();
    }

    /// D6b: an episode nothing closes (here the resumed turn never ends)
    /// closes as `abandoned` once its schedule's span has passed:
    /// `first_interval` 200 ms, one wake whose probe may wait 200 ms and
    /// whose turn may be held 100 ms, and a 400 ms margin, 900 ms after it
    /// opened.
    #[tokio::test]
    async fn an_episode_past_its_schedule_closes_abandoned() {
        let config = OverloadResumeConfig {
            max_hold: Duration::from_millis(100),
            ..config(1)
        };
        assert_eq!(config.abandon_after(), Duration::from_millis(900));
        let monitor = opened(config);
        let opened_at = monitor
            .with_tracker(|tracker| tracker.open_episode().map(|episode| episode.opened_at_ms))
            .expect("open");
        let (link, capture, _turns) =
            turn_reporting_capture(vec![overload_probe_outcomes::RECOVERED]);
        let mut driver =
            OverloadResumeDriver::new(monitor.clone(), link, Duration::from_millis(50));
        let taken = drive(&mut driver, Duration::from_secs(10), |actions| {
            actions.iter().any(|action| {
                matches!(action, ResumeAction::Record(event)
                    if matches!(event.as_ref(), SessionEvent::OverloadResume(event)
                        if event.state == b"closed"))
            })
        })
        .await;
        capture.abort();
        let closed = resume_event(&taken.last().expect("the close").1).clone();
        assert_eq!(
            (
                closed.state.as_slice(),
                closed.reason.as_slice(),
                closed.attempts
            ),
            (&b"closed"[..], &b"abandoned"[..], 1)
        );
        assert!(
            closed.timestamp >= opened_at + 900,
            "not before the span: opened {opened_at}, closed {}",
            closed.timestamp
        );
        assert!(monitor.with_tracker(|tracker| tracker.open_episode().is_none()));
    }

    /// The session's end closes the open episode once.
    #[tokio::test]
    async fn the_session_end_closes_the_episode() {
        let monitor = opened(config(5));
        let mut driver = OverloadResumeDriver::new(
            monitor,
            OverloadProbeLink::default(),
            Duration::from_millis(50),
        );
        let closed = driver.session_ended(now_ms()).expect("closed");
        let closed = resume_event(&ResumeAction::Record(Box::new(closed))).clone();
        assert_eq!(
            (closed.state.as_slice(), closed.reason.as_slice()),
            (&b"closed"[..], &b"session_ended"[..])
        );
        assert_eq!(driver.session_ended(now_ms()), None);
    }
}
