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
//! This is the **Trigger** of `specs/Halt-Discovery.md` § "The recorder
//! resumes the session" (HD-AREQ6), proven through every layer: proxy →
//! notification socket → recorder → AHR file. The proxy-side notices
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

use ah_rest_api_contract::types::{AwaitingInputKind, SessionEvent};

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
    /// `TurnEnded` waits recorded.
    turn_ends: usize,
}

fn recorded(events: &[SessionEvent]) -> Recorded {
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
    let mut recorded = Recorded::default();
    for event in events {
        match event {
            SessionEvent::ProxyOverloadHold(hold) => recorded.holds.push((
                text(&hold.sequence_id),
                text(&hold.phase),
                text(&hold.outcome),
                hold.handoffs,
            )),
            SessionEvent::OverloadResume(episode) => recorded.episodes.push((
                text(&episode.episode_id),
                text(&episode.state),
                text(&episode.reason),
                text(&episode.sequence_id),
            )),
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
    assert_eq!(
        recorded.episodes.len(),
        1,
        "exactly one episode for the stop: {recorded:?}; {context}"
    );
    let (episode_id, state, reason, sequence) = &recorded.episodes[0];
    assert_eq!(
        (state.as_str(), reason.as_str()),
        ("opened", "turn_ended_after_handoff"),
        "{context}"
    );
    assert_eq!(
        sequence, &handed[0].0,
        "the episode names the held sequence; {context}"
    );
    assert_eq!(episode_id, &format!("{sequence}#1"), "{context}");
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
per_path!(assert_title_call_answer_leaves_the_tui_episode_open:
    title_call_answer_leaves_the_tui_episode_open_rewriting => ProxyPath::Rewriting,
    title_call_answer_leaves_the_tui_episode_open_mitm_http => ProxyPath::MitmHttp,
);
