// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A Codex turn that a provider overload stopped opens one overload-resume
//! episode in the session's AHR file, end to end: the real Codex CLI,
//! recorded by `ah agent record` as a Codex session, runs through each proxy
//! path against the scenario LLM mock; the proxy's overload budget runs out,
//! it hands the overload back to Codex, and publishes the delivered hand-off;
//! the recorder writes it, and when Codex's turn then ends without an answer
//! it opens one `OverloadResume` episode naming the held sequence. When Codex
//! re-sends and the provider answers, the sequence ends `answered` and the
//! turn's end opens nothing. With `[anti_halting.overload_resume]
//! max_attempts = 0` in the recorder's configuration, the stopped turn opens
//! nothing either. With Codex's interactive TUI, whose title call is
//! answered while the main turn is handed back, the stopped turn still opens
//! one episode, and the title call's answer does not close it.
//!
//! The resume itself runs against Codex's interactive TUI, which stays at
//! its composer after the stopped turn as a person's session does, and a
//! provider that stays overloaded for a set time (`repeatForMs`): each
//! scheduled wake probes the provider through the proxy, a wake inside the
//! overload types nothing, and the first one after it types the configured
//! prompt; Codex continues, and the resumed turn's answer closes the
//! episode. Further cells cover a human keystroke during the wait, a
//! provider that never recovers (exactly `max_attempts` wakes), the
//! doubling schedule and its cap, and `max_attempts = 0`. The schedule is
//! scaled down through `[anti_halting.overload_resume]`, never by mocking
//! the clock, and each bound is derived from that configuration.
//!
//! This is `specs/Halt-Discovery.md` § "The recorder resumes the session"
//! (HD-AREQ6), proven through every layer: proxy → notification socket →
//! recorder → AHR file, and back through the probe to the provider and the
//! prompt to the agent. The proxy-side notices
//! themselves (one per hand-off on every transport, the sequence's end) are
//! covered by `crates/llm-api-proxy/tests/codex_overload_absorption.rs`; the
//! episode rule's corner cases by `ah_recorder::overload_resume`'s unit
//! tests.
//!
//! Codex's own retries are configured down (`request_max_retries`,
//! `stream_max_retries`) so a turn ends after one or two requests instead of
//! the 30 re-sends its defaults make (`specs/Halt-Discovery.md` § "The proxy
//! gives up before the agent does"); the rule does not depend on how many
//! re-sends came before the turn ended. The recorded command lingers a few
//! seconds after `codex exec` exits, so the recorder sees the turn end while
//! the session is alive, as it does in an interactive session waiting for
//! its next prompt.
//!
//! ## Mocks, justified
//!
//! The LLM is the scenario mock (`llm-api-proxy test-server`): a provider
//! overload cannot be produced on demand from a live provider. Codex, every
//! proxy path, the recorder and its turn-end detection are the production
//! code.

#![cfg(unix)]

#[path = "support/capture_ahr.rs"]
mod capture_ahr;
use capture_ahr::*;
#[path = "support/codex_proxy_record.rs"]
mod codex_proxy_record;
use codex_proxy_record::*;

use std::time::Duration;

use ah_rest_api_contract::types::{AwaitingInputKind, SessionEvent, SessionOverloadResumeEvent};

/// The key Codex sends; the request-rewriting proxy routes it to the mock.
const SESSION_KEY: &str = "test-key-main_agent";

/// The proxy's overload policy in these runs: one 50 ms retry, then the
/// hand-off (the next backoff, 100 ms, would pass the 120 ms budget). Each
/// request Codex sends therefore takes two overloads.
const PROXY_POLICY: [&str; 4] = [
    "--overload-retry-budget-ms",
    "120",
    "--overload-initial-backoff-ms",
    "50",
];

const OVERLOAD: &str = r#"
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          statusCode: 503
          message: "Selected model is at capacity. Please try a different model."
"#;

const PONG: &str = r#"
  - llmResponse:
      - assistant:
          - [0, "pong"]
"#;

/// `overloads` overloads, then the answer.
fn scenario(overloads: usize) -> String {
    format!(
        "name: \"overload-resume\"\ntimeline:{}{PONG}",
        OVERLOAD.repeat(overloads)
    )
}

/// What the AHR file says about the held sequence and its episodes.
#[derive(Debug, Default)]
struct Recorded {
    /// `ProxyOverloadHold` events: (sequence id, phase, outcome, hand-offs).
    holds: Vec<(String, String, String, u32)>,
    /// `OverloadResume` events: (episode id, state, reason, sequence id).
    episodes: Vec<(String, String, String, String)>,
    /// The same events whole: their wakes' attempts, probes and prompts,
    /// and their timestamps.
    resumes: Vec<SessionOverloadResumeEvent>,
    /// `TurnEnded` waits recorded.
    turn_ends: usize,
    /// The prevented halts the session's events count, by leaf key,
    /// one entry per episode: `ah_analytics::PreventedHaltsDerivation`, the
    /// one rule every surface's count comes from.
    prevented: Vec<&'static str>,
}

fn recorded(events: &[SessionEvent]) -> Recorded {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut recorded = Recorded::default();
    let derivation = ah_analytics::PreventedHaltsDerivation::new();
    let session = ah_analytics::SessionContext::new("session");
    for event in events {
        recorded
            .prevented
            .extend(derivation.first_sighting(&session, event).map(|leaf| leaf.key));
        match event {
            SessionEvent::ProxyOverloadHold(hold) => recorded.holds.push((
                text(&hold.sequence_id),
                text(&hold.phase),
                text(&hold.outcome),
                hold.handoffs,
            )),
            SessionEvent::OverloadResume(episode) => {
                recorded.episodes.push((
                    text(&episode.episode_id),
                    text(&episode.state),
                    text(&episode.reason),
                    text(&episode.sequence_id),
                ));
                recorded.resumes.push(episode.clone());
            }
            SessionEvent::SessionAwaitingInputKind(wait)
                if wait.kind == AwaitingInputKind::TurnEnded =>
            {
                recorded.turn_ends += 1
            }
            _ => {}
        }
    }
    recorded
}

/// Record one Codex turn over `path` against `overloads` overloads and an
/// answer, with Codex re-sending a failed request `resends` times.
async fn record(path: ProxyPath, name: &str, overloads: usize, resends: u32) -> CodexRecordOutcome {
    record_configured(path, name, overloads, resends, None).await
}

/// [`record`], with `ah_config` as the recorder's Agent Harbor
/// configuration.
async fn record_configured(
    path: ProxyPath,
    name: &str,
    overloads: usize,
    resends: u32,
    ah_config: Option<&str>,
) -> CodexRecordOutcome {
    record_codex_through_proxy_with(
        CodexRecordRun {
            path,
            name: name.to_string(),
            scenario_yaml: scenario(overloads),
            proxy_args: PROXY_POLICY.map(str::to_string).to_vec(),
            prompt: "say pong".to_string(),
            api_key: SESSION_KEY.to_string(),
            work_files: Vec::new(),
        },
        CodexRecordOptions {
            watch_codex_session: true,
            provider_fields: vec![
                format!("request_max_retries = {resends}"),
                format!("stream_max_retries = {resends}"),
            ],
            linger_after_codex: Some(Duration::from_secs(4)),
            ah_config: ah_config.map(str::to_string),
            ..CodexRecordOptions::default()
        },
    )
    .await
}

/// The provider never recovers within the turn: Codex gets the hand-off,
/// gives up, and its turn ends. The AHR file holds the hand-off and one
/// opened episode naming the hand-off's sequence, recorded after the turn's
/// end.
async fn assert_stopped_turn_opens_one_episode(path: ProxyPath) {
    // Two overloads per request and no re-send: on HTTP one hand-off ends
    // the turn. Over the Responses WebSocket Codex answers the hand-off by
    // falling back to HTTPS once (measured on 0.154.0 and 0.167.1: "Falling
    // back from WebSockets to HTTPS transport"), so that turn ends after a
    // second hand-off of the same sequence. The timeline's answer is never
    // reached.
    let run = record(path, "hd-resume-stop", 8, 0).await;
    let context = &run.context;
    let events = session_events_from_ahr(&run.ahr);
    let recorded = recorded(&events);
    let handed: Vec<_> = recorded.holds.iter().filter(|hold| hold.1 == "handed_off").collect();
    let expected_handoffs = if path == ProxyPath::MitmWebSocket {
        2
    } else {
        1
    };
    assert_eq!(
        handed.iter().map(|hold| hold.3).collect::<Vec<_>>(),
        (1..=expected_handoffs).collect::<Vec<u32>>(),
        "every delivered hand-off, counted in its sequence: {recorded:?}; {context}"
    );
    assert!(
        handed.iter().all(|hold| hold.0 == handed[0].0),
        "the turn's hand-offs are one held sequence: {recorded:?}; {context}"
    );
    assert!(
        recorded.holds.iter().all(|hold| hold.1 != "ended"),
        "no answer ended the sequence: {recorded:?}; {context}"
    );
    assert!(
        recorded.turn_ends >= 1,
        "the recorder saw Codex's turn end: {recorded:?}; {context}"
    );
    // One episode for the stop. The default schedule's first wake is two
    // minutes away, so the session (Codex exits, the command lingers a few
    // seconds) ends first and closes it (`specs/Halt-Discovery.md` →
    // Stop).
    assert_eq!(
        recorded
            .episodes
            .iter()
            .map(|(_, state, reason, _)| (state.as_str(), reason.as_str()))
            .collect::<Vec<_>>(),
        vec![
            ("opened", "turn_ended_after_handoff"),
            ("closed", "session_ended")
        ],
        "exactly one episode for the stop, closed with the session: {recorded:?}; {context}"
    );
    for (episode_id, _, _, sequence) in &recorded.episodes {
        assert_eq!(
            sequence, &handed[0].0,
            "the episode names the held sequence; {context}"
        );
        assert_eq!(episode_id, &format!("{sequence}#1"), "{context}");
    }
    assert_eq!(
        recorded.resumes[1].attempts, 0,
        "no wake was due; {context}"
    );
    run.cleanup();
}

/// The provider recovers after the hand-off: Codex re-sends, the answer
/// ends the held sequence, and the turn that then ends opens no episode.
async fn assert_answer_after_handoff_opens_no_episode(path: ProxyPath) {
    // Request one is handed back after two overloads; Codex's one re-send
    // gets the answer.
    let run = record(path, "hd-resume-answer", 2, 1).await;
    let context = &run.context;
    assert!(
        run.output.status.success(),
        "the recorded Codex turn did not complete; {context}"
    );
    let events = session_events_from_ahr(&run.ahr);
    let recorded = recorded(&events);
    let handed: Vec<_> = recorded.holds.iter().filter(|hold| hold.1 == "handed_off").collect();
    assert_eq!(
        handed.len(),
        1,
        "one delivered hand-off: {recorded:?}; {context}"
    );
    let ended: Vec<_> = recorded.holds.iter().filter(|hold| hold.1 == "ended").collect();
    assert_eq!(
        ended
            .iter()
            .map(|hold| (hold.0.as_str(), hold.2.as_str(), hold.3))
            .collect::<Vec<_>>(),
        vec![(handed[0].0.as_str(), "answered", 1)],
        "the answer ended the sequence: {recorded:?}; {context}"
    );
    assert!(
        recorded.turn_ends >= 1,
        "the recorder saw Codex's turn end: {recorded:?}; {context}"
    );
    assert!(
        recorded.episodes.is_empty(),
        "an answered turn opens no episode: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// `max_attempts = 0` disables overload resume (HD-AREQ6,
/// `specs/Halt-Discovery.md` § "Resuming after an overload the proxy could
/// not absorb" → Configuration), set through the recorder's configuration:
/// the same stopped turn as [`assert_stopped_turn_opens_one_episode`]
/// records its hand-off and its turn end, and opens no episode.
async fn assert_disabled_resume_opens_no_episode(path: ProxyPath) {
    let run = record_configured(
        path,
        "hd-resume-off",
        8,
        0,
        Some("[anti_halting.overload_resume]\nmax_attempts = 0\n"),
    )
    .await;
    let context = &run.context;
    let events = session_events_from_ahr(&run.ahr);
    let recorded = recorded(&events);
    assert!(
        recorded.holds.iter().any(|hold| hold.1 == "handed_off"),
        "the hand-off is still recorded: {recorded:?}; {context}"
    );
    assert!(
        recorded.holds.iter().all(|hold| hold.1 != "ended"),
        "no answer ended the sequence: {recorded:?}; {context}"
    );
    assert!(
        recorded.turn_ends >= 1,
        "the recorder saw Codex's turn end: {recorded:?}; {context}"
    );
    assert!(
        recorded.episodes.is_empty(),
        "max_attempts = 0 opens no episode: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// The cap on one turn's total overload hold in the HD-AREQ7 cells, ms:
/// short of what the policy below holds one request for alone.
const MAX_TURN_HOLD_MS: u64 = 2_500;

/// The proxy's overload policy in the HD-AREQ7 cells: backoff from 200 ms,
/// doubling, within a 20 s budget. Alone it holds each request for six
/// retries (0.2 + 0.4 + … + 6.4 = 12.6 s of backoff; the next, 12.8 s,
/// would pass the budget). Under the 2.5 s cap the first request is handed
/// back after three (1.4 s; the next, 1.6 s, would carry the turn past the
/// cap), and a re-send once the turn has been held 2.5 s at its first
/// overload.
const CAPPED_PROXY_POLICY: [&str; 4] = [
    "--overload-retry-budget-ms",
    "20000",
    "--overload-initial-backoff-ms",
    "200",
];

/// One turn's total hold is capped (HD-AREQ7, `specs/Halt-Discovery.md` →
/// "One turn's hold is capped"): with `[anti_halting.overload_resume]
/// max_hold` scaled down to 2.5 s and a provider that stays overloaded,
/// the proxy hands the first request back once the next backoff would
/// carry the turn past the cap — well before its own budget would — and a
/// request Codex re-sends after the cap is handed back at its first
/// overload, with no retry. Codex's turn ends on the hand-offs, and the
/// recorder opens the resume episode for it.
///
/// On the MITM paths the proxy is the command the recorder records, so the
/// cap travels as it does in a session: the recorder's configuration,
/// floored, declared by the recorder to the capture it starts
/// (`AH_OVERLOAD_MAX_TURN_HOLD_MS`). The request-rewriting proxy is started
/// by this harness outside the recorder, so the cap is given on its command
/// line (`--overload-max-turn-hold-ms`), as the overload-notice declaration
/// is.
async fn assert_turn_hold_cap_hands_back_and_opens_an_episode(path: ProxyPath) {
    let mut proxy_args = CAPPED_PROXY_POLICY.map(str::to_string).to_vec();
    if path.is_rewriting() {
        proxy_args.extend([
            "--overload-max-turn-hold-ms".to_string(),
            MAX_TURN_HOLD_MS.to_string(),
        ]);
    }
    let run = record_codex_through_proxy_with(
        CodexRecordRun {
            path,
            name: "hd-turn-cap".to_string(),
            // More overloads than every request of the turn can take: the
            // answer is never reached.
            scenario_yaml: scenario(120),
            proxy_args,
            prompt: "say pong".to_string(),
            api_key: SESSION_KEY.to_string(),
            work_files: Vec::new(),
        },
        CodexRecordOptions {
            watch_codex_session: true,
            // One re-send per stream attempt and one further stream attempt:
            // over HTTP four requests in the turn, each a hand-off.
            provider_fields: vec![
                "request_max_retries = 1".to_string(),
                "stream_max_retries = 1".to_string(),
            ],
            linger_after_codex: Some(Duration::from_secs(4)),
            ah_config: Some(format!(
                "[anti_halting.overload_resume]\nmax_hold = \"{MAX_TURN_HOLD_MS}ms\"\n"
            )),
            ..CodexRecordOptions::default()
        },
    )
    .await;
    let context = &run.context;
    let events = session_events_from_ahr(&run.ahr);
    let handoffs: Vec<_> = events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ProxyOverloadHold(hold) if hold.phase == b"handed_off" => Some(hold),
            _ => None,
        })
        .collect();
    let shown: Vec<_> = handoffs
        .iter()
        .map(|hold| (hold.attempts, hold.waited_ms, hold.held_ms))
        .collect();
    assert!(
        handoffs.len() >= 2,
        "Codex re-sent the handed-back request (attempts, waited ms, held ms): {shown:?}; \
         {context}"
    );
    let first = handoffs[0];
    assert!(
        first.waited_ms <= MAX_TURN_HOLD_MS && first.held_ms < MAX_TURN_HOLD_MS + 1_000,
        "the first request is handed back at the cap, not after the policy's 12.6 s of \
         backoff (attempts, waited ms, held ms): {shown:?}; {context}"
    );
    assert!(
        handoffs[1..].iter().any(|hold| hold.attempts == 0 && hold.waited_ms == 0),
        "a re-send of the turn held past the cap is handed back at its first overload: \
         {shown:?}; {context}"
    );
    assert!(
        handoffs.iter().all(|hold| hold.sequence_id == first.sequence_id),
        "one held sequence: {shown:?}; {context}"
    );
    let recorded = recorded(&events);
    assert!(
        recorded.turn_ends >= 1,
        "Codex's turn ended on the hand-offs: {recorded:?}; {context}"
    );
    let opened: Vec<_> =
        recorded.episodes.iter().filter(|(_, state, _, _)| state == "opened").collect();
    assert_eq!(
        opened
            .iter()
            .map(|(_, _, reason, sequence)| (reason.as_str(), sequence.as_bytes()))
            .collect::<Vec<_>>(),
        vec![("turn_ended_after_handoff", first.sequence_id.as_slice())],
        "the resume episode opened for the capped turn: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// The proxy's overload policy for the interactive cells: one 10 ms retry,
/// then the hand-off (the next backoff, 20 ms, would end past the 25 ms
/// budget, which counts from the first overload). The main turn's request
/// therefore takes the timeline's two overloads within a few tens of
/// milliseconds, before Codex's title call (sent 100 ms or more after it,
/// measured on 0.154.0 and 0.167.1) reaches the mock and takes the answer.
const TUI_PROXY_POLICY: [&str; 4] = [
    "--overload-retry-budget-ms",
    "25",
    "--overload-initial-backoff-ms",
    "10",
];

/// Codex's interactive TUI sends a title call beside the session's first
/// turn: a thread of its own, marked only by the `thread_source` of its
/// `x-codex-turn-metadata` header (`system` on 0.154.0, `thread_title` on
/// 0.167.1), with no `x-openai-subagent`. Here the main turn is handed
/// back and ends, while the title call is answered. The title call is not
/// the main conversation, so its answer neither disarms the trigger nor
/// ends the held sequence: the turn's end opens one episode, and a few
/// seconds later it is still open and the sequence has not ended
/// (`specs/Halt-Discovery.md` → "What the proxy publishes").
async fn assert_title_call_answer_leaves_the_tui_episode_open(path: ProxyPath) {
    let snapshot = std::sync::Arc::new(std::sync::Mutex::new(None::<Vec<SessionEvent>>));
    let slot = snapshot.clone();
    let run = record_codex_interactive(
        CodexRecordRun {
            path,
            name: "hd-resume-tui".to_string(),
            scenario_yaml: format!(
                "name: \"overload-resume-tui\"\ntimeline:{}{}",
                OVERLOAD.repeat(2),
                PONG.repeat(3)
            ),
            proxy_args: TUI_PROXY_POLICY.map(str::to_string).to_vec(),
            prompt: "say pong".to_string(),
            api_key: SESSION_KEY.to_string(),
            work_files: Vec::new(),
        },
        CodexRecordOptions {
            watch_codex_session: true,
            provider_fields: vec![
                "request_max_retries = 0".to_string(),
                "stream_max_retries = 0".to_string(),
            ],
            ..CodexRecordOptions::default()
        },
        move |session| {
            Box::pin(async move {
                // Wait for the turn's end, then for the title call's answer
                // and any notice it causes to land, and read the record.
                let deadline = std::time::Instant::now() + Duration::from_secs(90);
                while std::time::Instant::now() < deadline {
                    let ended = session
                        .events_so_far()
                        .is_some_and(|events| recorded(&events).turn_ends >= 1);
                    if ended {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                *slot.lock().expect("snapshot slot") = session.events_so_far();
            })
        },
    )
    .await;
    let context = &run.context;
    let events =
        snapshot.lock().expect("snapshot slot").take().unwrap_or_else(|| {
            panic!("the AHR file could not be read during the session; {context}")
        });
    let recorded = recorded(&events);
    let answered = count_upstream_requests(&run.request_log);
    assert!(
        answered >= 3,
        "the mock answered the main turn's two overloads and the title call ({answered} answers); {context}"
    );
    assert!(
        recorded.turn_ends >= 1,
        "the recorder saw Codex's turn end: {recorded:?}; {context}"
    );
    let handed: Vec<_> = recorded.holds.iter().filter(|hold| hold.1 == "handed_off").collect();
    assert!(
        !handed.is_empty() && handed.iter().all(|hold| hold.0 == handed[0].0),
        "the main turn's hand-off is one held sequence: {recorded:?}; {context}"
    );
    assert!(
        recorded.holds.iter().all(|hold| hold.1 == "handed_off"),
        "the title call's answer did not end the main turn's sequence: {recorded:?}; {context}"
    );
    assert_eq!(
        recorded
            .episodes
            .iter()
            .map(|(id, state, reason, sequence)| (
                id.as_str(),
                state.as_str(),
                reason.as_str(),
                sequence.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![(
            format!("{}#1", handed[0].0).as_str(),
            "opened",
            "turn_ended_after_handoff",
            handed[0].0.as_str()
        )],
        "one episode opened for the stop, still open seconds later: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// The resume prompt the interactive cells configure: distinctive, so the
/// mock's request log tells the resumed turn's request from Codex's own.
const RESUME_PROMPT: &str = "Resume the work after the overload (hd-resume-e2e).";

/// `[anti_halting.overload_resume]` for a cell: the schedule scaled down
/// through the configuration (`specs/Halt-Discovery.md` → Configuration).
fn resume_config(max_attempts: u32, first_interval: &str, max_interval: &str) -> String {
    format!(
        "[anti_halting.overload_resume]\nmax_attempts = {max_attempts}\n\
         first_interval = \"{first_interval}\"\nmax_interval = \"{max_interval}\"\n\
         prompt = \"{RESUME_PROMPT}\"\n"
    )
}

/// A provider overloaded until `window_ms` after a request first meets the
/// overload (`repeatForMs`), then answering every request: Codex's turn, its
/// title call and every probe inside the window are overloaded, and the
/// probe and the resumed turn after it are answered.
fn overloaded_for(window_ms: u64) -> String {
    format!(
        "name: \"overload-resume-window\"\ntimeline:{}          repeatForMs: {window_ms}\n{}",
        OVERLOAD.trim_end_matches(' '),
        PONG.repeat(6)
    )
}

/// The distinct requests (by request id) in the mock's log whose body `pick`
/// chooses.
fn mock_requests(log: &std::path::Path, pick: impl Fn(&serde_json::Value) -> bool) -> usize {
    let mut seen = std::collections::HashSet::new();
    upstream_requests(log)
        .iter()
        .filter(|entry| pick(&entry["body"]))
        .filter(|entry| seen.insert(entry["request_id"].to_string()))
        .count()
}

/// The provider probes the mock received: the proxy's probe sends one user
/// input, `ping` (`specs/Halt-Discovery.md` → "The probe request").
fn probe_requests(log: &std::path::Path) -> usize {
    mock_requests(log, |body| body["input"][0]["content"][0]["text"] == "ping")
}

/// The requests that carry the resume prompt: the resumed turn, and any
/// later request whose conversation holds it.
fn prompt_requests(log: &std::path::Path) -> usize {
    mock_requests(log, |body| body.to_string().contains(RESUME_PROMPT))
}

/// One interactive cell: Codex's TUI recorded through `path` against
/// `scenario_yaml`, with `ah_config` as the recorder's configuration. The
/// cell watches the AHR file until `done` says the scenario played out (at
/// most `limit`; a cell that runs out fails on its own assertions), sends
/// one human keystroke through the session socket as soon as an episode
/// opens when `keystroke_on_open`, waits `settle` more for anything that
/// should not happen to show, and returns the run and the events recorded
/// by then.
// Each cell states its whole scenario at the call, one argument per knob,
// as the other test helpers of this workspace that take many do.
#[allow(clippy::too_many_arguments)]
async fn record_tui(
    path: ProxyPath,
    name: &str,
    scenario_yaml: String,
    ah_config: String,
    keystroke_on_open: bool,
    notification_queue: bool,
    done: fn(&Recorded) -> bool,
    limit: Duration,
    settle: Duration,
) -> (CodexRecordOutcome, Recorded) {
    record_tui_with_policy(
        path,
        name,
        scenario_yaml,
        ah_config,
        TUI_PROXY_POLICY.map(str::to_string).to_vec(),
        keystroke_on_open,
        notification_queue,
        done,
        limit,
        settle,
    )
    .await
}

/// [`record_tui`] with `proxy_args` as the proxy's overload policy.
#[allow(clippy::too_many_arguments)]
async fn record_tui_with_policy(
    path: ProxyPath,
    name: &str,
    scenario_yaml: String,
    ah_config: String,
    proxy_args: Vec<String>,
    keystroke_on_open: bool,
    notification_queue: bool,
    done: fn(&Recorded) -> bool,
    limit: Duration,
    settle: Duration,
) -> (CodexRecordOutcome, Recorded) {
    let snapshot = std::sync::Arc::new(std::sync::Mutex::new(None::<Vec<SessionEvent>>));
    let slot = snapshot.clone();
    let run = record_codex_interactive(
        CodexRecordRun {
            path,
            name: name.to_string(),
            scenario_yaml,
            proxy_args,
            prompt: "say pong".to_string(),
            api_key: SESSION_KEY.to_string(),
            work_files: Vec::new(),
        },
        CodexRecordOptions {
            watch_codex_session: true,
            provider_fields: vec![
                "request_max_retries = 0".to_string(),
                "stream_max_retries = 0".to_string(),
            ],
            ah_config: Some(ah_config),
            notification_queue,
            ..CodexRecordOptions::default()
        },
        move |session| {
            Box::pin(async move {
                let deadline = std::time::Instant::now() + limit;
                let mut typed = false;
                while std::time::Instant::now() < deadline {
                    let so_far = session.events_so_far().map(|events| recorded(&events));
                    if let Some(so_far) = so_far {
                        if keystroke_on_open
                            && !typed
                            && so_far.episodes.iter().any(|episode| episode.1 == "opened")
                        {
                            // A person typing at a follower's terminal: the
                            // session socket's input counts as a human's.
                            session
                                .send(&[
                                    ah_core::task_manager_wire::TaskManagerMessage::InjectInput(
                                        b"x".to_vec(),
                                    ),
                                ])
                                .await;
                            typed = true;
                        }
                        if done(&so_far) {
                            break;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                tokio::time::sleep(settle).await;
                *slot.lock().expect("snapshot slot") = session.events_so_far();
            })
        },
    )
    .await;
    let context = run.context.clone();
    let events =
        snapshot.lock().expect("snapshot slot").take().unwrap_or_else(|| {
            panic!("the AHR file could not be read during the session; {context}")
        });
    (run, recorded(&events))
}

/// The wakes recorded, in order.
fn wakes(recorded: &Recorded) -> Vec<&SessionOverloadResumeEvent> {
    recorded.resumes.iter().filter(|event| event.state == b"wake").collect()
}

/// The one episode's event in `state`.
fn the_event<'a>(recorded: &'a Recorded, state: &str) -> &'a SessionOverloadResumeEvent {
    let found: Vec<_> = recorded
        .resumes
        .iter()
        .filter(|event| event.state == state.as_bytes())
        .collect();
    assert_eq!(found.len(), 1, "one {state} event: {recorded:?}");
    found[0]
}

fn closed_episode(recorded: &Recorded) -> bool {
    recorded.episodes.iter().any(|episode| episode.1 == "closed")
}

/// HD-AREQ6 end to end: the provider stays overloaded for a while after
/// the turn's hand-off, so the turn ends and an episode opens. Each wake
/// probes the provider; the wakes inside the overload find it `overloaded`
/// and type nothing; the first wake after it finds it `recovered`, and the
/// recorder types the prompt into Codex's TUI as Agent Harbor's input. Codex
/// continues: the mock receives the resumed turn with the prompt and answers
/// it, the answer ends the held sequence, and the episode closes as
/// `llm_traffic_succeeded`, its one prompt recorded.
async fn assert_resume_after_recovery(path: ProxyPath) {
    let (run, recorded) = record_tui(
        path,
        "hd-resume-recover",
        overloaded_for(4_000),
        resume_config(10, "1s", "2s"),
        false,
        false,
        closed_episode,
        Duration::from_secs(90),
        Duration::from_secs(2),
    )
    .await;
    let context = &run.context;
    let wakes = wakes(&recorded);
    let (last, earlier) = wakes
        .split_last()
        .unwrap_or_else(|| panic!("at least one wake: {recorded:?}; {context}"));
    assert_eq!(
        (last.probe.as_slice(), last.prompted),
        (&b"recovered"[..], true),
        "the last wake found the provider answering and typed the prompt: {recorded:?}; {context}"
    );
    for wake in earlier {
        assert_eq!(
            (wake.probe.as_slice(), wake.prompted),
            (&b"overloaded"[..], false),
            "a wake inside the overload types nothing: {recorded:?}; {context}"
        );
    }
    assert_eq!(
        wakes.iter().map(|wake| wake.attempt).collect::<Vec<_>>(),
        (1..=u32::try_from(wakes.len()).expect("few wakes")).collect::<Vec<_>>(),
        "{context}"
    );
    let closed = the_event(&recorded, "closed");
    assert_eq!(
        (closed.reason.as_slice(), closed.attempts as usize),
        (&b"llm_traffic_succeeded"[..], wakes.len()),
        "the resumed turn's answer closed the episode: {recorded:?}; {context}"
    );
    assert!(
        recorded.holds.iter().any(|hold| hold.1 == "ended" && hold.2 == "answered"),
        "the resumed turn's answer ended the held sequence: {recorded:?}; {context}"
    );
    assert_eq!(
        probe_requests(&run.request_log),
        wakes.len(),
        "one provider probe per wake; {context}"
    );
    assert!(
        prompt_requests(&run.request_log) >= 1,
        "Codex sent the resumed turn with the prompt; {context}"
    );
    // H7 D6, Verification bullet 1: the episode is one prevented halt,
    // counted once from the AHR's events by the metric's own rule, and
    // nothing else in the session counts (the hand-offs reached Codex).
    assert_eq!(
        recorded.prevented,
        vec![ah_analytics::prevented_halts::leaf::PROXY_OVERLOAD_RESUME],
        "the resumed session is counted once: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// The proxy's overload policy in the per-turn cap cells: backoff from 200
/// ms, doubling, within a 3 s budget. Under the 2.5 s cap the main turn's
/// request is handed back after 1.4 s of backoff (the next wait, 1.6 s,
/// would carry the turn past the cap); Codex's title call, a side call the
/// cap does not count, is handed back once the budget is spent, after 3 s.
const PER_TURN_CAP_PROXY_POLICY: [&str; 4] = [
    "--overload-retry-budget-ms",
    "3000",
    "--overload-initial-backoff-ms",
    "200",
];

/// A provider overloaded for the first 6 s of the session (the turn, its
/// title call and the wakes inside it), then answering one request (the
/// first wake's probe after the window), then overloaded again for 300 ms
/// (the resumed turn's first request meets it), then answering.
fn overloaded_again_after_the_probe() -> String {
    format!(
        "name: \"overload-resume-per-turn\"\ntimeline:{}          repeatForMs: 6000\n{PONG}{}          repeatForMs: 300\n{}",
        OVERLOAD.trim_end_matches(' '),
        OVERLOAD.trim_end_matches(' '),
        PONG.repeat(6)
    )
}

/// HD-AREQ7 per turn (`specs/Halt-Discovery.md` → "One turn's hold is
/// capped" → "Each turn has the whole cap"): the cap ends the first turn's
/// hold and the episode opens; the held sequence stays open while the
/// provider is overloaded. Once it answers, the recorder types the resume
/// prompt and tells the proxy a new turn began; the resumed turn's request
/// meets the provider's second overload, and the proxy absorbs it under the
/// new turn's own cap instead of handing it back at once because the
/// sequence began long ago. Its answer closes the episode, counted once,
/// the absorbed overload folded into it.
///
/// HTTP only, as the title-call cells: over the Responses WebSocket Codex
/// answers the hand-off by falling back to HTTPS, and which request takes
/// the timeline's single answer between the overloads would depend on
/// timing.
async fn assert_turn_hold_cap_restarts_for_the_resumed_turn(path: ProxyPath) {
    let mut proxy_args = PER_TURN_CAP_PROXY_POLICY.map(str::to_string).to_vec();
    if path.is_rewriting() {
        proxy_args.extend([
            "--overload-max-turn-hold-ms".to_string(),
            MAX_TURN_HOLD_MS.to_string(),
        ]);
    }
    let (run, recorded) = record_tui_with_policy(
        path,
        "hd-turn-cap-resumed",
        overloaded_again_after_the_probe(),
        format!(
            "{}max_hold = \"{MAX_TURN_HOLD_MS}ms\"\n",
            resume_config(10, "3s", "3s")
        ),
        proxy_args,
        false,
        false,
        closed_episode,
        Duration::from_secs(90),
        Duration::from_secs(2),
    )
    .await;
    let context = &run.context;
    let wakes = wakes(&recorded);
    let prompted: Vec<_> = wakes.iter().filter(|wake| wake.prompted).collect();
    assert_eq!(
        prompted.len(),
        1,
        "one wake found the provider answering and typed the prompt: {recorded:?}; {context}"
    );
    // What the AHR holds after the prompted wake, in the order recorded.
    let events = session_events_from_ahr(&run.ahr);
    let typed = events
        .iter()
        .position(|event| {
            matches!(event, SessionEvent::OverloadResume(wake) if wake.state == b"wake" && wake.prompted)
        })
        .unwrap_or_else(|| panic!("the prompted wake is in the AHR; {context}"));
    let after_prompt: Vec<String> = events[typed..]
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ProxyOverloadHold(hold) => Some(format!(
                "{} attempts={} waited={}",
                String::from_utf8_lossy(&hold.phase),
                hold.attempts,
                hold.waited_ms
            )),
            _ => None,
        })
        .collect();
    assert!(
        after_prompt.iter().all(|hold| !hold.starts_with("handed_off")),
        "the resumed turn was not handed back for the first turn's cap: {after_prompt:?}; \
         {recorded:?}; {context}"
    );
    assert!(
        events[typed..]
            .iter()
            .any(|event| matches!(event, SessionEvent::ProxyRateLimitAbsorbed(_))),
        "the resumed turn met the second overload and the proxy absorbed it: \
         {after_prompt:?}; {recorded:?}; {context}"
    );
    let closed = the_event(&recorded, "closed");
    assert_eq!(
        closed.reason.as_slice(),
        b"llm_traffic_succeeded",
        "the resumed turn's answer closed the episode: {recorded:?}; {context}"
    );
    assert_eq!(
        recorded.prevented,
        vec![ah_analytics::prevented_halts::leaf::PROXY_OVERLOAD_RESUME],
        "one prevented halt, the absorbed overload folded into it: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// A human who types into the session while the episode waits for its
/// first wake ends it as `human_input`: no wake follows, no probe is sent
/// and the prompt is never typed.
async fn assert_human_keystroke_ends_the_episode(path: ProxyPath) {
    const FIRST_INTERVAL: Duration = Duration::from_secs(5);
    let (run, recorded) = record_tui(
        path,
        "hd-resume-human",
        overloaded_for(600_000),
        resume_config(10, "5s", "10s"),
        true,
        false,
        closed_episode,
        Duration::from_secs(90),
        // Past the first wake the episode would have taken.
        FIRST_INTERVAL + Duration::from_secs(2),
    )
    .await;
    let context = &run.context;
    let opened = the_event(&recorded, "opened");
    let closed = the_event(&recorded, "closed");
    assert_eq!(
        (closed.reason.as_slice(), closed.attempts),
        (&b"human_input"[..], 0),
        "the keystroke ended the episode: {recorded:?}; {context}"
    );
    assert!(
        closed.timestamp - opened.timestamp < FIRST_INTERVAL.as_millis() as u64,
        "the keystroke landed while the episode waited for its first wake: {recorded:?}; {context}"
    );
    assert!(
        wakes(&recorded).is_empty(),
        "no wake: {recorded:?}; {context}"
    );
    assert_eq!(probe_requests(&run.request_log), 0, "no probe; {context}");
    assert_eq!(prompt_requests(&run.request_log), 0, "no prompt; {context}");
    run.cleanup();
}

/// A provider that never recovers: exactly `max_attempts` wakes, each
/// probe `overloaded`, then the episode closes as `attempts_exhausted`. No
/// prompt is typed.
async fn assert_exhausted_wakes_send_no_prompt(path: ProxyPath) {
    let (run, recorded) = record_tui(
        path,
        "hd-resume-exhaust",
        overloaded_for(600_000),
        resume_config(3, "500ms", "1s"),
        false,
        true,
        closed_episode,
        Duration::from_secs(90),
        Duration::from_secs(2),
    )
    .await;
    let context = &run.context;
    let wakes = wakes(&recorded);
    assert_eq!(
        wakes
            .iter()
            .map(|wake| (wake.attempt, wake.probe.as_slice(), wake.prompted))
            .collect::<Vec<_>>(),
        vec![
            (1, &b"overloaded"[..], false),
            (2, &b"overloaded"[..], false),
            (3, &b"overloaded"[..], false),
        ],
        "exactly max_attempts wakes: {recorded:?}; {context}"
    );
    let closed = the_event(&recorded, "closed");
    assert_eq!(
        (closed.reason.as_slice(), closed.attempts),
        (&b"attempts_exhausted"[..], 3),
        "{recorded:?}; {context}"
    );
    assert_eq!(
        probe_requests(&run.request_log),
        3,
        "one probe per wake; {context}"
    );
    assert_eq!(prompt_requests(&run.request_log), 0, "no prompt; {context}");
    // H7 D6, Verification bullet 4: the exhaustion is published as exactly
    // one class-1 line on the session's notification queue, and the
    // episode prevented no halt.
    let lines = class_one_lines(&run.dir, &run.session_id).await;
    let exhausted: Vec<_> = lines
        .iter()
        .filter(|line| line.kind.as_str() == ah_notification_routing::OVERLOAD_RESUME_EXHAUSTED)
        .collect();
    assert_eq!(
        exhausted.len(),
        1,
        "one class-1 line for the exhausted episode: {lines:#?}; {context}"
    );
    assert!(
        exhausted[0].summary.contains(&run.session_id)
            && exhausted[0].summary.contains("3 wakes")
            && exhausted[0].trust == ah_notification_routing::Trust::Substrate,
        "the line names the session and its wakes: {lines:#?}; {context}"
    );
    assert!(
        recorded.prevented.is_empty(),
        "an exhausted episode prevented nothing: {recorded:?}; {context}"
    );
    run.cleanup();
}

/// The schedule: the wait before each wake doubles from `first_interval`
/// (0.5 s) to `max_interval` (2 s) and stays there: 0.5, 1, 2, 2, 2, 2 s.
/// A wake is recorded once its probe answers and the next wait starts then,
/// so each gap between consecutive events is the interval plus one probe's
/// round trip to the local mock: at least the interval, and under it plus
/// 400 ms.
async fn assert_wake_times_double_to_the_cap(path: ProxyPath) {
    let (run, recorded) = record_tui(
        path,
        "hd-resume-schedule",
        overloaded_for(600_000),
        resume_config(6, "500ms", "2s"),
        false,
        false,
        closed_episode,
        Duration::from_secs(90),
        Duration::from_secs(1),
    )
    .await;
    let context = &run.context;
    let opened = the_event(&recorded, "opened");
    let wakes = wakes(&recorded);
    let times: Vec<u64> = std::iter::once(opened.timestamp)
        .chain(wakes.iter().map(|wake| wake.timestamp))
        .collect();
    let gaps: Vec<u64> = times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    let intervals = [500u64, 1_000, 2_000, 2_000, 2_000, 2_000];
    assert_eq!(
        gaps.len(),
        intervals.len(),
        "six wakes: gaps {gaps:?}; {recorded:?}; {context}"
    );
    for (gap, interval) in gaps.iter().zip(intervals) {
        assert!(
            *gap >= interval && *gap < interval + 400,
            "each wake waits its interval: gaps {gaps:?}, intervals {intervals:?}; {context}"
        );
    }
    assert_eq!(
        the_event(&recorded, "closed").reason,
        b"attempts_exhausted",
        "{context}"
    );
    run.cleanup();
}

/// `max_attempts = 0` turns the resume off: the stopped turn opens no
/// episode, and with a schedule that would wake every half second no probe
/// is sent and no prompt typed.
async fn assert_disabled_resume_sends_no_probe(path: ProxyPath) {
    let (run, recorded) = record_tui(
        path,
        "hd-resume-disabled",
        overloaded_for(600_000),
        resume_config(0, "500ms", "1s"),
        false,
        false,
        |recorded| {
            recorded.turn_ends >= 1 && recorded.holds.iter().any(|hold| hold.1 == "handed_off")
        },
        Duration::from_secs(90),
        // Six first intervals: several wakes, were the resume on.
        Duration::from_secs(3),
    )
    .await;
    let context = &run.context;
    assert!(
        recorded.turn_ends >= 1 && recorded.holds.iter().any(|hold| hold.1 == "handed_off"),
        "the turn was handed the overload and ended: {recorded:?}; {context}"
    );
    assert!(
        recorded.resumes.is_empty(),
        "no episode: {recorded:?}; {context}"
    );
    assert_eq!(probe_requests(&run.request_log), 0, "no probe; {context}");
    assert_eq!(prompt_requests(&run.request_log), 0, "no prompt; {context}");
    run.cleanup();
}

macro_rules! per_path {
    ($check:ident: $($name:ident => $path:expr),+ $(,)?) => {
        $(
            /// See the assertion helper this cell runs on its proxy path.
            ///
            /// @tag halt-discovery
            /// @spec specs/Halt-Discovery.md#the-recorder-resumes-the-session
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() -> anyhow::Result<()> {
                ci_skip_tracker::skip_if_binary_unavailable!(
                    "codex",
                    "the HD-AREQ6 overload-resume tests record the real Codex CLI"
                );
                $check($path).await;
                Ok(())
            }
        )+
    };
}

per_path!(assert_stopped_turn_opens_one_episode:
    stopped_turn_opens_one_resume_episode_rewriting => ProxyPath::Rewriting,
    stopped_turn_opens_one_resume_episode_mitm_http => ProxyPath::MitmHttp,
    stopped_turn_opens_one_resume_episode_mitm_websocket => ProxyPath::MitmWebSocket,
);
per_path!(assert_answer_after_handoff_opens_no_episode:
    answer_after_handoff_opens_no_resume_episode_rewriting => ProxyPath::Rewriting,
    answer_after_handoff_opens_no_resume_episode_mitm_http => ProxyPath::MitmHttp,
    answer_after_handoff_opens_no_resume_episode_mitm_websocket => ProxyPath::MitmWebSocket,
);
// The switch is read by the recorder, after the transport: one path proves
// that the configuration reaches it.
per_path!(assert_disabled_resume_opens_no_episode:
    disabled_resume_opens_no_episode_rewriting => ProxyPath::Rewriting,
);
// HTTP only: over the Responses WebSocket Codex answers the hand-off by
// falling back to HTTPS and re-sending, which needs further overloads in a
// timeline the title call shares, so which request takes which answer
// would depend on timing. The WebSocket paths keep the handshake's
// `x-codex-turn-metadata` for the role decision like the HTTP paths keep
// the request's (`codex_turn_metadata_reaches_the_role_decision` in the
// MITM, `responses_websocket_keeps_the_role_headers_of_its_handshake` in
// the request-rewriting proxy).
// The resume on every path: on the Responses WebSocket, Codex answers the
// hand-off by falling back to HTTPS and re-sending, which the overload's
// window answers with the same overload, so the turn still ends.
per_path!(assert_resume_after_recovery:
    resume_after_recovery_rewriting => ProxyPath::Rewriting,
    resume_after_recovery_mitm_http => ProxyPath::MitmHttp,
    resume_after_recovery_mitm_websocket => ProxyPath::MitmWebSocket,
);
// The stop conditions and the schedule are the recorder's, after the
// transport: one path each.
per_path!(assert_human_keystroke_ends_the_episode:
    human_keystroke_during_the_wait_ends_the_episode_rewriting => ProxyPath::Rewriting,
);
per_path!(assert_exhausted_wakes_send_no_prompt:
    exhausted_wakes_send_no_prompt_rewriting => ProxyPath::Rewriting,
);
per_path!(assert_wake_times_double_to_the_cap:
    wake_times_double_to_the_cap_rewriting => ProxyPath::Rewriting,
);
per_path!(assert_disabled_resume_sends_no_probe:
    disabled_resume_sends_no_probe_rewriting => ProxyPath::Rewriting,
);
// HD-AREQ7 on every path: the cap is enforced where each path decides a
// retry, and on the MITM paths it reaches the proxy from the recorder.
per_path!(assert_turn_hold_cap_hands_back_and_opens_an_episode:
    turn_hold_cap_hands_back_and_opens_an_episode_rewriting => ProxyPath::Rewriting,
    turn_hold_cap_hands_back_and_opens_an_episode_mitm_http => ProxyPath::MitmHttp,
    turn_hold_cap_hands_back_and_opens_an_episode_mitm_websocket => ProxyPath::MitmWebSocket,
);
per_path!(assert_turn_hold_cap_restarts_for_the_resumed_turn:
    turn_hold_cap_restarts_for_the_resumed_turn_rewriting => ProxyPath::Rewriting,
    turn_hold_cap_restarts_for_the_resumed_turn_mitm_http => ProxyPath::MitmHttp,
);
per_path!(assert_title_call_answer_leaves_the_tui_episode_open:
    title_call_answer_leaves_the_tui_episode_open_rewriting => ProxyPath::Rewriting,
    title_call_answer_leaves_the_tui_episode_open_mitm_http => ProxyPath::MitmHttp,
);
