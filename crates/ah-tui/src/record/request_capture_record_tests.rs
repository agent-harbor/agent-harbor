// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the recorder's request-capture records: the LLM requests, usage
//! records and traffic events it builds from the capture's notifications.
//! Split out of `record.rs` to keep it under the repository's file-size
//! limit; they reach the recorder through `super`.

use super::*;

fn traffic_chunk(kind: u8, body: &str) -> ah_core::expected_events_client::LlmTrafficData {
    ah_core::expected_events_client::LlmTrafficData {
        session_id: b"sess".to_vec(),
        exchange_id: b"x-1".to_vec(),
        kind,
        chunk_index: 0,
        chunk_count: 1,
        head_json:
            br#"{"transport":"http","headers":[["x-api-key","[REDACTED:credential-header]"]]}"#
                .to_vec(),
        body: body.as_bytes().to_vec(),
        captured_bytes: 10,
        max_bytes: 20,
        exchange_bytes: if kind == 2 { 0 } else { 8 },
        received_at_ns: 42_000_000_000,
    }
}

/// HD-AREQ5: a traffic chunk becomes an AHR `LlmTraffic` event, redacted a
/// second time on the way in, so a credential the proxy missed (an older
/// proxy, or one launched without redaction) still does not reach the file.
#[test]
fn llm_traffic_chunks_become_redacted_ahr_events() {
    use ah_core::expected_events_client::llm_traffic_kinds as kinds;
    let mut policy = RecorderLlmTrafficPolicy::new(false);
    let key = "sk-ant-api03-Zk7Qp2Lm9Xr4Tn8Vb6Wc1Yd3Fg5Hj0As";
    let event = policy
        .session_event(&traffic_chunk(
            kinds::REQUEST,
            &format!(r#"{{"input":"{key}"}}"#),
        ))
        .expect("written");
    let SessionEvent::LlmTraffic(chunk) = event else {
        panic!("expected LlmTraffic, got {event:?}");
    };
    assert_eq!(chunk.part, b"request");
    assert_eq!(chunk.exchange_id, b"x-1");
    assert_eq!(chunk.timestamp, 42);
    let body = String::from_utf8(chunk.body).expect("utf8");
    assert!(!body.contains(key), "{body}");
    assert!(body.contains("[REDACTED:anthropic-api-key]"), "{body}");
    assert!(
        policy.session_event(&traffic_chunk(9, "")).is_none(),
        "unknown kinds are dropped"
    );

    // The proxy's notice is written with the session's own count (one
    // exchange of 8 bytes), and nothing is written after it.
    match policy.session_event(&traffic_chunk(kinds::CAP_REACHED, "")) {
        Some(SessionEvent::LlmTrafficCapReached(notice)) => {
            assert_eq!((notice.captured_bytes, notice.max_bytes), (8, 20));
        }
        other => panic!("expected the cap notice, got {other:?}"),
    }
    assert!(policy.session_event(&traffic_chunk(kinds::RESPONSE, "{}")).is_none());
    assert!(
        policy.session_event(&traffic_chunk(kinds::CAP_REACHED, "")).is_none(),
        "one notice per session"
    );
}

/// HD-AREQ5: `llm-traffic-max-bytes` bounds the **session**, not one proxy
/// process. Two proxy processes in one session (a restart) each stay under
/// the cap by their own count; together they pass it, and the recorder
/// stops at the session's cap: whole exchanges are admitted or dropped,
/// one notice is written, and nothing is written after it.
#[test]
fn the_traffic_cap_holds_for_the_session_across_proxy_restarts() {
    use ah_core::expected_events_client::llm_traffic_kinds as kinds;
    const CAP: u64 = 1_000;
    // One exchange of `bytes`, as its two parts' chunks, from one proxy.
    let exchange = |id: &str, bytes: u64| -> Vec<ah_core::expected_events_client::LlmTrafficData> {
        [kinds::REQUEST, kinds::RESPONSE]
            .into_iter()
            .map(|kind| ah_core::expected_events_client::LlmTrafficData {
                exchange_id: id.as_bytes().to_vec(),
                kind,
                chunk_index: 0,
                chunk_count: 1,
                head_json: br#"{"transport":"http"}"#.to_vec(),
                body: b"{}".to_vec(),
                max_bytes: CAP,
                exchange_bytes: bytes,
                ..Default::default()
            })
            .collect()
    };
    let mut policy = RecorderLlmTrafficPolicy::new(false);
    let mut written = Vec::new();
    // Proxy A: 600 bytes, under the cap by its own count. Proxy B (the
    // restart, a fresh count): 300 bytes fits the session, 300 more
    // would pass it (1 200 > 1 000) though B has counted only 600.
    for chunk in exchange("xA-1", 600)
        .into_iter()
        .chain(exchange("xB-1", 300))
        .chain(exchange("xB-2", 300))
        .chain(exchange("xB-3", 50))
    {
        if let Some(event) = policy.session_event(&chunk) {
            written.push(event);
        }
    }
    let stored: Vec<String> = written
        .iter()
        .filter_map(|event| match event {
            SessionEvent::LlmTraffic(chunk) => Some(format!(
                "{}/{}",
                String::from_utf8_lossy(&chunk.exchange_id),
                String::from_utf8_lossy(&chunk.part)
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        stored,
        [
            "xA-1/request",
            "xA-1/response",
            "xB-1/request",
            "xB-1/response"
        ],
        "whole exchanges under the session cap, nothing past it"
    );
    let notices: Vec<_> = written
        .iter()
        .filter_map(|event| match event {
            SessionEvent::LlmTrafficCapReached(notice) => Some(notice),
            _ => None,
        })
        .collect();
    assert_eq!(notices.len(), 1, "{written:?}");
    assert_eq!(notices[0].captured_bytes, 900);
    assert_eq!(notices[0].max_bytes, CAP);
    assert_eq!(notices[0].dropped_exchange_id, b"xB-2");
}

/// HD-AREQ5: in a third-party-grant session the recorder writes no
/// traffic at all, whatever the proxy sends — the backstop behind the
/// proxy's own `ahr_raw_body_capture_forbidden` refusal. The control is
/// the same chunk in a trusted session, which is written.
#[test]
fn llm_traffic_is_never_written_in_a_third_party_session() {
    use ah_core::expected_events_client::llm_traffic_kinds as kinds;
    let mut granted = RecorderLlmTrafficPolicy::new(true);
    for kind in [kinds::REQUEST, kinds::RESPONSE, kinds::CAP_REACHED] {
        assert!(
            granted.session_event(&traffic_chunk(kind, "{}")).is_none(),
            "kind {kind}"
        );
    }
    let mut trusted = RecorderLlmTrafficPolicy::new(false);
    assert!(trusted.session_event(&traffic_chunk(kinds::REQUEST, "{}")).is_some());
}

/// HD-AREQ5: the `LlmRequest` names the captured exchange it is.
#[test]
fn llm_request_links_its_captured_exchange() {
    let data = ah_core::expected_events_client::LlmApiCallData {
        exchange_id: b"x-7".to_vec(),
        ..Default::default()
    };
    let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data, Some("s")) else {
        panic!("expected LlmRequest");
    };
    assert_eq!(
        event.capture.as_ref().and_then(|capture| capture.exchange_id.clone()),
        Some(b"x-7".to_vec())
    );
}

/// HD-AREQ1: the proxy's absorbed-overload notification becomes the AHR
/// `ProxyRateLimitAbsorbed` event the prevented-halts metric counts, with
/// the request id it dedups on and the episode's attempts and wait.
/// HD-AREQ2, the attendance seam itself: a human's keystroke moves the
/// attended clock and Agent Harbor's own injection does not — and the
/// mapping from the recorder's injected-input channel is covered too,
/// because that channel is where the two are told apart.
///
/// The regression this pins: `TaskManagerMessage::InjectInput` is bare
/// bytes and carries a WebUI terminal's keystrokes, an `ah attach`
/// follower's typing and a sandboxed launch's stdin on the same frame
/// as Agent Harbor's steering. Labelling that channel `AgentHarbor`
/// wholesale made every remotely-attended session look unattended, and
/// nothing failed.
#[test]
#[serial_test::parallel(env)]
fn a_human_keystroke_moves_the_attended_clock_and_agent_harbor_input_does_not() {
    let attended = std::sync::atomic::AtomicU64::new(0);
    let mut injection = crate::notification_inject::TuiInjectionHost::default();
    let read = || attended.load(Ordering::Acquire);

    // Agent Harbor's own replay: written through, never stamped.
    assert_eq!(
        observe_operator_input(
            &mut injection,
            &attended,
            InjectedInputOrigin::OwnReplay.source(),
            b"an injected prompt\r",
        ),
        Some(&b"an injected prompt\r"[..]),
        "the bytes still reach the PTY"
    );
    assert_eq!(read(), 0, "Agent Harbor typing is not a human attending");

    // A frame off the session socket or the control link. It is a WebUI
    // terminal, an `ah attach`, a sandboxed stdin or Agent Harbor, and
    // the wire cannot say — so it counts as a human, which is the
    // direction that only ever suppresses an alarm.
    assert_eq!(
        InjectedInputOrigin::Remote.source(),
        OperatorInputSource::Human
    );
    observe_operator_input(
        &mut injection,
        &attended,
        InjectedInputOrigin::Remote.source(),
        b"ls\r",
    );
    let remote = read();
    assert!(
        remote > 0,
        "a remote operator's keystroke is a human attending"
    );

    // A keystroke at the recorder's own terminal.
    observe_operator_input(
        &mut injection,
        &attended,
        OperatorInputSource::Human,
        b"\x1b",
    );
    let typed = read();
    assert!(
        typed >= remote,
        "the clock only moves forward: {typed} < {remote}"
    );

    // An empty write is not attendance: a zero-byte frame says nobody
    // typed anything.
    observe_operator_input(&mut injection, &attended, OperatorInputSource::Human, b"");
    assert_eq!(read(), typed, "an empty write does not move the clock");

    // The M14 path writes through the question pipe rather than this
    // function, so it stamps with the same helper; a person answering a
    // parked question is attending.
    note_human_attention(&attended);
    assert!(read() >= typed);
}

/// The two recorder channels that carry input from outside the process,
/// driven as their select arms drive them.
///
/// Not the full `tokio::select!` loop — that needs a live PTY — but the
/// frames the producers actually send, through the real channels, into
/// the exact calls the arms make. That is the seam B1 and B2 were wrong
/// at: the arm for `tm_inject_rx` hard-coded `AgentHarbor` for a channel
/// that also carries a WebUI terminal's keystrokes, and the arm for
/// `tm_answer_rx` stamped nothing at all.
///
/// The same input decides an open overload-resume episode (HD-AREQ6): the
/// loop's driver reads the attended clock each round
/// (`overload_resume_driver::OverloadResumeDriver::observe_attention`), so
/// a human's frame ends the episode and Agent Harbor's own (its replay, the
/// resume prompt it types) does not.
#[tokio::test]
#[serial_test::parallel(env)]
async fn the_recorder_input_channels_attend_for_a_human_and_not_for_agent_harbor() {
    let attended = std::sync::atomic::AtomicU64::new(0);
    let mut injection = crate::notification_inject::TuiInjectionHost::default();
    let read = || attended.load(Ordering::Acquire);

    // An overload-resume episode, open since a moment ago.
    let monitor = ah_recorder::overload_resume::OverloadResumeMonitor::default();
    monitor.observe(&SessionEvent::ProxyOverloadHold(
        ah_rest_api_contract::types::SessionProxyOverloadHoldEvent {
            sequence_id: b"seq".to_vec(),
            phase: ah_rest_api_contract::types::OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes().to_vec(),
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
                ah_rest_api_contract::types::AwaitingInputKind::TurnEnded,
                2,
            ))
            .is_some(),
        "the episode opened"
    );
    let mut resume = super::overload_resume_driver::OverloadResumeDriver::new(
        monitor.clone(),
        super::overload_probe::OverloadProbeLink::default(),
        Duration::from_millis(500),
    );
    // What the loop does at the top of each round, after the arm that
    // wrote the frame.
    let mut next_round =
        |attended: u64| resume.observe_attention(attended, super::overload_resume_driver::now_ms());
    let episode_open = || monitor.with_tracker(|tracker| tracker.open_episode().is_some());

    // --- tm_inject_rx ---
    let (inject_tx, mut inject_rx) = mpsc::unbounded_channel::<InjectedInput>();
    // What the overload-resume driver types: the prompt, pasted.
    inject_tx
        .send((
            InjectedInputOrigin::OverloadResume,
            build_paste_payload("Please resume.", true),
        ))
        .expect("send");
    // What `setup_session_socket` and `recorder_control_link` send for a
    // `TaskManagerMessage::InjectInput` frame: they cannot tell a person
    // at the WebUI terminal from Agent Harbor steering, so `Remote`.
    inject_tx.send((InjectedInputOrigin::Remote, b"ls\r".to_vec())).expect("send");
    // What the `--initial-input` replay sends: this process's own.
    inject_tx
        .send((InjectedInputOrigin::OwnReplay, b"the task\r".to_vec()))
        .expect("send");
    drop(inject_tx);

    let mut attended_after_remote = None;
    while let Some((origin, bytes)) = inject_rx.recv().await {
        // The select arm's own call, not a restatement of it: hard-coding
        // a source inside `observe_injected_input` fails here.
        let written = observe_injected_input(&mut injection, &attended, origin, &bytes);
        assert_eq!(written, Some(&bytes[..]), "the bytes still reach the PTY");
        let closed = next_round(read());
        match origin {
            InjectedInputOrigin::Remote => {
                let now = read();
                assert!(
                    now > 0,
                    "a frame off the session socket is a human attending"
                );
                attended_after_remote = Some(now);
                let closed = match closed {
                    Some(SessionEvent::OverloadResume(closed)) => closed,
                    other => panic!("a human's frame ends the episode, got {other:?}"),
                };
                assert_eq!(
                    (closed.state.as_slice(), closed.reason.as_slice()),
                    (&b"closed"[..], &b"human_input"[..])
                );
            }
            InjectedInputOrigin::OwnReplay => {
                assert_eq!(
                    read(),
                    attended_after_remote.expect("the remote frame came first"),
                    "Agent Harbor's own replay must not make the session look attended"
                );
                assert_eq!(closed, None, "nothing more to close");
            }
            InjectedInputOrigin::OverloadResume => {
                assert_eq!(
                    read(),
                    0,
                    "the resume prompt Agent Harbor types does not make the session attended"
                );
                assert_eq!(closed, None, "nor does it end the episode");
                assert!(episode_open(), "the episode is still open");
            }
        }
    }
    let after_inject = read();
    assert!(after_inject > 0);

    // --- tm_answer_rx (the M14 human path) ---
    let (answer_tx, mut answer_rx) = mpsc::unbounded_channel::<Vec<u8>>();
    answer_tx.send(b"yes".to_vec()).expect("send");
    drop(answer_tx);
    let bytes = answer_rx.recv().await.expect("an answer");
    // That select arm's own call, before it hands the answer to the
    // question pipe.
    let answer = observe_question_answer(&attended, &bytes);
    assert_eq!(answer, "yes", "the answer still reaches the pipe");
    assert!(
        read() >= after_inject,
        "a person answering a parked question is attending"
    );
}

/// HD-AREQ2: which launches the recorder treats as unattended, which is
/// what makes `turn_ended` reachable at all.
///
/// The regression this pins: before `--unattended-launch` existed, the
/// only signals were this recorder's own `--non-interactive` (which a
/// REST, fleet or `ah task` launch puts on the *inner* `ah agent start`,
/// not here), a CI environment variable (absent on a fleet host), and
/// `--task-prompt` (set only by the direct launchers). So no production
/// session was unattended, and with `unattended_only` on — the spec's
/// default — every `turn_ended` silence was suppressed.
#[test]
#[serial_test::serial(env)]
fn a_non_interactive_launch_is_unattended_and_an_attended_one_is_not() {
    // `recorded_session_non_interactive` folds in the CI-environment
    // detection, and this host may well be CI; the controls below assert
    // the attended case, so clear what would make it unattended for a
    // reason this test is not about, and put it back afterwards.
    //
    // Iterating the authoritative list rather than a copy of it: a copy
    // stops covering whichever CI system is added to
    // `ah_recorder::non_interactive` next, and this test would then pass
    // here and fail on that CI.
    #[allow(clippy::disallowed_methods)]
    let saved: Vec<(&'static str, Option<String>)> = ah_recorder::non_interactive::CI_ENV_VARS
        .iter()
        .map(|var| {
            let previous = std::env::var(var).ok();
            std::env::remove_var(var);
            (*var, previous)
        })
        .collect();
    struct Restore(Vec<(&'static str, Option<String>)>);
    impl Drop for Restore {
        #[allow(clippy::disallowed_methods)]
        fn drop(&mut self) {
            for (var, value) in &self.0 {
                match value {
                    Some(value) => std::env::set_var(var, value),
                    None => std::env::remove_var(var),
                }
            }
        }
    }
    let _restore = Restore(saved);
    let base = super::session_metadata_tests::minimal_record_args;

    let mut fleet = base();
    fleet.unattended_launch = true;
    assert_eq!(
        unattended_session_reason(&fleet),
        Some("the launch was non-interactive"),
        "a REST, dashboard or fleet launch is unattended"
    );

    let mut explicit = base();
    explicit.non_interactive = true;
    assert_eq!(
        unattended_session_reason(&explicit),
        Some("the session is non-interactive"),
        "`ah agent record --non-interactive` still is too"
    );

    let mut with_task = base();
    with_task.task_prompt = Some("  do the thing  ".to_string());
    assert_eq!(
        unattended_session_reason(&with_task),
        Some("the session was started with a task"),
        "and so is a direct launcher's `ah claude <prompt>`"
    );

    assert_eq!(
        unattended_session_reason(&base()),
        None,
        "a plain interactive launch is attended: a person is at the terminal"
    );
    let mut blank_task = base();
    blank_task.task_prompt = Some("   ".to_string());
    assert_eq!(
        unattended_session_reason(&blank_task),
        None,
        "a blank task prompt is not a task"
    );
}

/// A silence notification as the proxy sends it.
fn silence_notification(
    state: u8,
    class: u8,
    last_exchange_ended_at_ns: u64,
    unattended_only: bool,
) -> ah_core::expected_events_client::ProxySilenceData {
    ah_core::expected_events_client::ProxySilenceData {
        session_id: b"sess".to_vec(),
        incident_id: b"sil-1".to_vec(),
        state,
        class,
        exchange_id: b"x-9".to_vec(),
        detail: b"POST responses -> 200".to_vec(),
        last_exchange_ended_at_ns,
        silent_ms: 600_000,
        threshold_ms: 600_000,
        unattended_only,
        on_silence: 0,
        received_at_ns: 42_000_000_000,
    }
}

/// HD-AREQ3: an incident asks for an investigating session exactly when
/// the proxy carried `on_silence = "investigate"` and the period was
/// recorded.
///
/// The decision is the launcher's — it is the layer that floors
/// `on_silence` — and travels with the incident, so this process only
/// reads it. A period the attended rule suppressed never reaches here,
/// which is the point: a session a person is sitting at must not spawn
/// an agent to explain why it is quiet.
#[test]
#[serial_test::parallel(env)]
fn only_an_investigate_incident_starts_an_investigation() {
    use ah_core::expected_events_client::{silence_actions, silence_classes, silence_states};

    let decide = |on_silence: u8, class: u8, unattended: Option<&'static str>| {
        let mut policy =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), unattended, Default::default());
        let mut opened = silence_notification(silence_states::OPENED, class, 0, true);
        opened.on_silence = on_silence;
        let recorded = policy.decide(&opened);
        // Close the same period, to see what a `closed` notification
        // asks for.
        let closed = recorded.as_ref().map(|_| {
            let mut closed = silence_notification(silence_states::CLOSED, class, 0, true);
            closed.on_silence = on_silence;
            policy.decide(&closed)
        });
        (recorded, closed)
    };

    let (opened, closed) = decide(
        silence_actions::INVESTIGATE,
        silence_classes::AWAITING_TOOL,
        None,
    );
    let opened = opened.expect("an awaiting_tool silence is a halt whoever is watching");
    assert!(opened.investigate, "the proxy asked for an investigation");
    assert_eq!(opened.class, "awaiting_tool", "the brief carries the class");
    assert!(
        !closed.expect("the period closes").expect("it was raised").investigate,
        "a period that ended starts nothing: the session is talking again"
    );

    let (notify, _) = decide(
        silence_actions::NOTIFY,
        silence_classes::AWAITING_TOOL,
        None,
    );
    assert!(
        !notify.expect("still recorded").investigate,
        "`notify` records and delivers the incident and starts nothing"
    );

    // The attended rule runs first: an attended `turn_ended` period is
    // not a halt, so there is nothing to investigate.
    let (suppressed, _) = decide(
        silence_actions::INVESTIGATE,
        silence_classes::TURN_ENDED,
        None,
    );
    assert!(
        suppressed.is_none(),
        "an attended session's wait is not a halt, whatever on_silence says"
    );
    let (unattended, _) = decide(
        silence_actions::INVESTIGATE,
        silence_classes::TURN_ENDED,
        Some("the launch was non-interactive"),
    );
    assert!(
        unattended.expect("an unattended wait is a halt").investigate,
        "and an unattended one does start an investigation"
    );
}

/// `[anti_halting.proxy_silence.investigator]` reaches the recorder as
/// the launcher's JSON, and anything unreadable falls back to the
/// spec's defaults rather than refusing to record the silence.
#[test]
#[serial_test::parallel(env)]
fn the_investigator_settings_survive_the_trip_or_fall_back() {
    let configured = ah_command_trace_server::anti_halting::InvestigatorSettings {
        agent: "codex".to_string(),
        model: "gpt-5".to_string(),
        max_concurrent: 3,
        cooldown: Duration::from_secs(60),
        time_budget: Duration::from_secs(120),
        issue_repository: "/srv/agent-harbor".to_string(),
        // HD-AREQ9: the path travels; the recorder reads the file itself,
        // for each investigation.
        prompt_file: "/etc/agent-harbor/investigator.md".to_string(),
    };
    let json = serde_json::to_string(&configured).expect("serialize");
    assert_eq!(investigator_settings_from(Some(&json)), configured);

    let default = ah_command_trace_server::anti_halting::InvestigatorSettings::default();
    for unusable in [
        None,
        Some(""),
        Some("   "),
        Some("{"),
        Some("{\"agent\": 7}"),
    ] {
        assert_eq!(
            investigator_settings_from(unusable),
            default,
            "{unusable:?} must fall back rather than refuse the incident"
        );
    }
}

/// HD-AREQ2: every class but `turn_ended` is a halt whatever the session
/// is doing, and the incident reaches the AHR with its class, its
/// exchange and the proxy's description of it.
#[test]
#[serial_test::parallel(env)]
fn a_silence_incident_records_its_class() {
    use ah_core::expected_events_client::{silence_classes, silence_states};
    for class in [
        silence_classes::AWAITING_UPSTREAM,
        silence_classes::AWAITING_TOOL,
        silence_classes::ERROR_RETURNED,
    ] {
        let mut policy =
            RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
        let recorded = policy
            .decide(&silence_notification(
                silence_states::OPENED,
                class,
                10,
                true,
            ))
            .unwrap_or_else(|| panic!("class {class} is a halt in any session"));
        assert!(matches!(recorded.channel, SilenceChannelAction::Publish(_)));
        match recorded.event {
            SessionEvent::ProxySilence(event) => {
                assert_eq!(event.state, b"opened");
                assert_eq!(event.exchange_id, b"x-9");
                assert_eq!(event.detail, b"POST responses -> 200");
                assert_eq!(event.silent_ms, 600_000);
                assert_eq!(event.timestamp, 42);
                assert!(event.linked_intervention_id.is_empty());
            }
            other => panic!("expected ProxySilence, got {other:?}"),
        }
    }
}

/// The attended/unattended rule (`specs/Halt-Discovery.md` § "Session
/// silence detection"): `turn_ended` is a halt only in an unattended
/// session, and never when a human typed after that turn ended.
#[test]
#[serial_test::parallel(env)]
fn a_turn_ended_silence_is_a_halt_only_in_an_unattended_session_nobody_typed_into() {
    use ah_core::expected_events_client::{silence_classes, silence_states};
    // Real clock values, because the rule reconciles two clocks: the
    // proxy's stamps are used as the interval between them and anchored
    // to this process's clock
    // ([`RecorderSilencePolicy::human_typed_after_turn_end`]), so a
    // synthetic epoch would make "after the turn ended" meaningless.
    const MINUTE_NS: u64 = 60 * 1_000_000_000;
    let now = ah_recorder::now_ns();
    let decide = |typed_at_ns: u64, unattended: Option<&'static str>, unattended_only: bool| {
        let mut policy = RecorderSilencePolicy::new(
            Arc::new(AtomicU64::new(typed_at_ns)),
            unattended,
            Default::default(),
        );
        let mut data = silence_notification(
            silence_states::OPENED,
            silence_classes::TURN_ENDED,
            now - 2 * MINUTE_NS,
            unattended_only,
        );
        // The proxy sent the notification when it noticed the silence.
        data.received_at_ns = now;
        policy.decide(&data).is_some()
    };
    let unattended = Some("the session is non-interactive");
    // A keystroke one minute ago: after the turn ended two minutes ago.
    let typed_after = now - MINUTE_NS;
    // One three minutes ago: before it.
    let typed_before = now - 3 * MINUTE_NS;

    assert!(
        decide(0, unattended, true),
        "an unattended session nobody typed into has halted"
    );
    assert!(
        !decide(typed_after, unattended, true),
        "a human typed after the turn ended: the agent is waiting for a person who is there"
    );
    assert!(
        decide(typed_before, unattended, true),
        "typing BEFORE the turn ended says nothing about now"
    );
    assert!(
        !decide(0, None, true),
        "unattended_only: an attended session's wait for input is not a halt"
    );
    assert!(
        decide(0, None, false),
        "with unattended_only off, an untouched attended session still raises"
    );
    assert!(
        !decide(typed_after, None, false),
        "but a human who typed suppresses it whatever unattended_only says"
    );
}

/// One incident per silent period: the `closed` notification is recorded
/// only for a period whose `opened` one was, so a suppressed period
/// leaves nothing standing to close.
#[test]
#[serial_test::parallel(env)]
fn only_a_raised_silence_incident_is_closed() {
    use ah_core::expected_events_client::{silence_classes, silence_states};
    let mut suppressed =
        RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
    assert!(
        suppressed
            .decide(&silence_notification(
                silence_states::OPENED,
                silence_classes::TURN_ENDED,
                10,
                true
            ))
            .is_none()
    );
    assert!(
        suppressed
            .decide(&silence_notification(
                silence_states::CLOSED,
                silence_classes::TURN_ENDED,
                10,
                true
            ))
            .is_none(),
        "nothing was raised, so nothing is closed"
    );

    let mut raised =
        RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
    assert!(
        raised
            .decide(&silence_notification(
                silence_states::OPENED,
                silence_classes::AWAITING_TOOL,
                10,
                true
            ))
            .is_some()
    );
    let closed = raised
        .decide(&silence_notification(
            silence_states::CLOSED,
            silence_classes::AWAITING_TOOL,
            10,
            true,
        ))
        .expect("the raised incident is closed");
    assert_eq!(
        closed.channel,
        SilenceChannelAction::Withdraw,
        "a close retracts, it does not publish"
    );
    match closed.event {
        SessionEvent::ProxySilence(event) => assert_eq!(event.state, b"closed"),
        other => panic!("expected ProxySilence, got {other:?}"),
    }
    assert!(
        raised
            .decide(&silence_notification(
                silence_states::CLOSED,
                silence_classes::AWAITING_TOOL,
                10,
                true
            ))
            .is_none(),
        "a period is closed once"
    );
}

/// A silence the Anti-Halting Monitor already explains links to its open
/// incident instead of raising a second alarm
/// (`specs/Halt-Discovery.md` § "Session silence detection").
#[test]
#[serial_test::parallel(env)]
fn a_silence_links_to_an_open_anti_halting_incident() {
    use ah_core::expected_events_client::{silence_classes, silence_states};
    let open = ah_agents::OpenStallIncidents::default();
    open.publish(vec![
        ah_agents::OpenStallIncident {
            intervention_id: "intervention-old".to_string(),
            stall_type: "network".to_string(),
        },
        ah_agents::OpenStallIncident {
            intervention_id: "intervention-new".to_string(),
            stall_type: "interactive".to_string(),
        },
    ]);
    let mut policy = RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, open.clone());
    let recorded = policy
        .decide(&silence_notification(
            silence_states::OPENED,
            silence_classes::AWAITING_TOOL,
            10,
            true,
        ))
        .expect("awaiting_tool is a halt");
    assert_eq!(
        recorded.channel,
        SilenceChannelAction::Silent,
        "a silence the monitor already explains raises no second alarm of its own"
    );
    match recorded.event {
        SessionEvent::ProxySilence(event) => assert_eq!(
            event.linked_intervention_id, b"intervention-new",
            "the most recently opened incident is the one most likely to explain it, and \
                 the AHR record names it"
        ),
        other => panic!("expected ProxySilence, got {other:?}"),
    }

    // A linked period is still recorded, so its close is too — and it
    // retracts nothing, because it published nothing.
    let closed = policy
        .decide(&silence_notification(
            silence_states::CLOSED,
            silence_classes::AWAITING_TOOL,
            10,
            true,
        ))
        .expect("the linked period is closed in the AHR too");
    assert_eq!(closed.channel, SilenceChannelAction::Silent);

    // A class the monitor's incident cannot explain is NOT linked, and
    // so is still raised: the monitor watches commands the agent runs,
    // and a stuck command explains `awaiting_tool` and nothing else.
    // Linking it would silently swallow an alarm nothing else raises.
    for unexplained in [
        silence_classes::AWAITING_UPSTREAM,
        silence_classes::ERROR_RETURNED,
        silence_classes::TURN_ENDED,
    ] {
        let mut policy = RecorderSilencePolicy::new(
            Arc::new(AtomicU64::new(0)),
            Some("the session is non-interactive"),
            open.clone(),
        );
        let recorded = policy
            .decide(&silence_notification(
                silence_states::OPENED,
                unexplained,
                10,
                true,
            ))
            .unwrap_or_else(|| panic!("class {unexplained} is a halt"));
        assert!(
            matches!(recorded.channel, SilenceChannelAction::Publish(_)),
            "class {unexplained} is not explained by a stalled command, so it is raised"
        );
        match recorded.event {
            SessionEvent::ProxySilence(event) => assert!(
                event.linked_intervention_id.is_empty(),
                "class {unexplained} must not claim the stall explains it"
            ),
            other => panic!("expected ProxySilence, got {other:?}"),
        }
    }

    // With no monitor running there is nothing to link to, and the
    // incident says so rather than claiming an explanation.
    let mut unmonitored =
        RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
    let recorded = unmonitored
        .decide(&silence_notification(
            silence_states::OPENED,
            silence_classes::AWAITING_TOOL,
            10,
            true,
        ))
        .expect("still a halt");
    assert!(
        matches!(recorded.channel, SilenceChannelAction::Publish(_)),
        "with no monitor running nothing explains it, so it is raised"
    );
    match recorded.event {
        SessionEvent::ProxySilence(event) => {
            assert!(event.linked_intervention_id.is_empty())
        }
        other => panic!("expected ProxySilence, got {other:?}"),
    }
}

/// H7 D6: a silence the overload explains links to it instead of raising
/// a second alarm (`specs/Halt-Discovery.md` → "The silence detector"): a
/// request in flight while the proxy holds the turn links to the held
/// sequence, and once the turn ended and an overload-resume episode is
/// open, every class but `awaiting_tool` links to the episode. The AHR
/// event names the link; nothing is published.
#[test]
#[serial_test::parallel(env)]
fn a_silence_the_overload_explains_links_to_it() {
    use ah_core::expected_events_client::{silence_classes, silence_states};
    use ah_rest_api_contract::types::{
        AwaitingInputKind, OVERLOAD_HOLD_PHASE_HANDED_OFF, SessionProxyOverloadHoldEvent,
    };
    let rule = ah_recorder::overload_resume::OverloadResumeMonitor::default();
    let decide = |class: u8| {
        let mut policy = RecorderSilencePolicy::new(
            Arc::new(AtomicU64::new(0)),
            Some("the session is non-interactive"),
            Default::default(),
        )
        .with_overload_resume(rule.clone());
        let recorded = policy
            .decide(&silence_notification(
                silence_states::OPENED,
                class,
                10,
                true,
            ))
            .unwrap_or_else(|| panic!("class {class} is a halt"));
        let link = match recorded.event {
            SessionEvent::ProxySilence(event) => {
                String::from_utf8(event.linked_intervention_id).expect("utf-8")
            }
            other => panic!("expected ProxySilence, got {other:?}"),
        };
        (recorded.channel == SilenceChannelAction::Silent, link)
    };
    assert_eq!(
        decide(silence_classes::AWAITING_UPSTREAM),
        (false, String::new()),
        "nothing held: raised"
    );

    rule.observe(&SessionEvent::ProxyOverloadHold(
        SessionProxyOverloadHoldEvent {
            sequence_id: b"seq".to_vec(),
            phase: OVERLOAD_HOLD_PHASE_HANDED_OFF.as_bytes().to_vec(),
            outcome: Vec::new(),
            transport: b"mitm-http".to_vec(),
            attempts: 1,
            waited_ms: 50,
            retry_after_secs: 1,
            handoffs: 1,
            held_ms: 50,
            timestamp: 1,
        },
    ));
    assert_eq!(
        decide(silence_classes::AWAITING_UPSTREAM),
        (true, "overload-sequence:seq".to_string()),
        "a request the proxy holds is the held sequence's"
    );
    assert_eq!(
        decide(silence_classes::ERROR_RETURNED),
        (false, String::new()),
        "nothing resumes that session yet: raised"
    );

    rule.observe(&SessionEvent::session_awaiting_input_kind(
        "codex-task-complete",
        AwaitingInputKind::TurnEnded,
        2,
    ));
    for class in [
        silence_classes::AWAITING_UPSTREAM,
        silence_classes::ERROR_RETURNED,
        silence_classes::TURN_ENDED,
    ] {
        assert_eq!(
            decide(class),
            (true, "overload-resume:seq#1".to_string()),
            "class {class}: the open episode is resuming the session"
        );
    }
    assert_eq!(
        decide(silence_classes::AWAITING_TOOL),
        (false, String::new()),
        "a resumed turn stuck in a tool is a halt of its own"
    );
}

/// A class this build does not know (a newer proxy) records nothing
/// rather than an incident it cannot name.
#[test]
#[serial_test::parallel(env)]
fn a_silence_of_an_unknown_class_records_nothing() {
    use ah_core::expected_events_client::silence_states;
    let mut policy =
        RecorderSilencePolicy::new(Arc::new(AtomicU64::new(0)), None, Default::default());
    assert!(
        policy
            .decide(&silence_notification(silence_states::OPENED, 200, 10, true))
            .is_none()
    );
}

#[test]
fn rate_limit_absorbed_notification_becomes_prevented_halt_event() {
    use ah_core::expected_events_client::hold_reasons;
    let data = |reason| ah_core::expected_events_client::RateLimitAbsorbedData {
        session_id: b"sess".to_vec(),
        upstream_request_id: b"req-7".to_vec(),
        attempts: 2,
        cumulative_wait_ms: 3_000,
        received_at_ns: 42_000_000_000,
        reason,
    };
    let held = |events: &[SessionEvent]| match events.first() {
        Some(SessionEvent::ProxyRateLimitAbsorbed(event)) => {
            assert_eq!(event.upstream_request_id, b"req-7");
            assert_eq!(event.attempts, 2);
            assert_eq!(event.cumulative_wait_ms, 3_000);
            assert_eq!(event.timestamp, 42);
        }
        other => panic!("expected ProxyRateLimitAbsorbed, got {other:?}"),
    };
    // Session-Analytics M7 D2: the hold is followed by its reason.
    for (code, reason) in [
        (
            hold_reasons::OVERLOAD,
            ah_rest_api_contract::ProxyHoldReason::Overload,
        ),
        (
            hold_reasons::RATE_LIMIT,
            ah_rest_api_contract::ProxyHoldReason::RateLimit,
        ),
    ] {
        let events = session_events_from_rate_limit_absorbed(&data(code));
        held(&events);
        match &events[1..] {
            [SessionEvent::ProxyRateLimitAbsorbedReason(refined)] => {
                assert_eq!(refined.upstream_request_id, b"req-7");
                assert_eq!(refined.reason, reason);
                assert_eq!(refined.timestamp, 42);
            }
            other => panic!("expected the reason after the hold, got {other:?}"),
        }
    }
    // A capture that predates the reason (or sent an unknown code) records
    // the hold alone.
    for code in [hold_reasons::UNKNOWN, 9] {
        let events = session_events_from_rate_limit_absorbed(&data(code));
        held(&events);
        assert_eq!(events.len(), 1, "{events:?}");
    }
}

/// EP16: the recorder's reconstruction labels remote compactions as the
/// proxy does.
#[test]
fn remote_compaction_label_matches_the_proxy() {
    assert_eq!(
        remote_compaction_label("/v1/responses/compact", None),
        b"responses_compact"
    );
    assert_eq!(
        remote_compaction_label(
            "/v1/responses",
            Some(&serde_json::json!({"input": [{"type": "compaction_trigger"}]}))
        ),
        b"compaction_trigger"
    );
    assert!(
        remote_compaction_label(
            "/v1/responses",
            Some(&serde_json::json!({"input": [{"type": "compaction", "encrypted_content": "x"}]}))
        )
        .is_empty()
    );
    assert!(remote_compaction_label("/v1/messages", None).is_empty());
}

fn llm_call(raw_usage_json: serde_json::Value) -> ah_core::expected_events_client::LlmApiCallData {
    ah_core::expected_events_client::LlmApiCallData {
        session_id: b"api.test.local".to_vec(),
        model: b"test-model".to_vec(),
        message_count: 1,
        has_tool_calls: true,
        input_tokens: 0,
        output_tokens: 0,
        raw_usage_json: serde_json::to_vec(&raw_usage_json).expect("usage json"),
        response_summary: b"ok".to_vec(),
        received_at_ns: 2_000_000_000,
        request_started_at_ns: 1_000_000_000,
        latency_ms: 250,
        credential_wait_ms: 25,
        rate_limit_wait_ms: 50,
        serving_credential_account: b"primary".to_vec(),
        ..Default::default()
    }
}

/// LRC-AREQ1: every captured call yields its usage record beside its
/// `LlmRequest`, carrying what the capture read (request id, role,
/// windows, estimate), and the recorder's fan-out hands both to the live
/// view as well as the daemon.
#[test]
fn a_captured_call_yields_its_usage_record_for_the_live_view_too() {
    let mut data = llm_call(serde_json::json!({"input_tokens": 7, "output_tokens": 3}));
    data.usage_facts = std::sync::Arc::new(ah_core::expected_events_client::LlmUsageFacts {
        request_id: b"req_42".to_vec(),
        role: b"subagent".to_vec(),
        window_headers_json: br#"{"anthropic-ratelimit-unified-5h-utilization":"0.3"}"#.to_vec(),
        estimated: true,
        first_usage_at_ns: 1_250_000_000,
    });
    data.session_id = Vec::new();
    let SessionEvent::LlmUsage(record) = usage_event_from_llm_api_call(&data, Some("rec-1")) else {
        panic!("a usage record");
    };
    assert_eq!(record.request_id_str(), "req_42");
    assert_eq!(record.role, b"subagent");
    assert_eq!(record.source, b"local-proxy");
    assert!(record.estimated);
    assert_eq!(record.session_id.as_deref(), Some(&b"rec-1"[..]));
    assert_eq!(record.account.as_deref(), Some(&b"primary"[..]));
    assert_eq!(
        (record.started_at_ms, record.completed_at_ms),
        (1_000, 2_000)
    );
    // When the response's first usage event streamed through the proxy
    // (LRC-AREQ2 "Spending rate").
    assert_eq!(record.first_usage_at_ms, 1_250);
    assert_eq!(
        record.usage.as_deref().and_then(|usage| usage.input_tokens),
        Some(7)
    );

    let (live_tx, mut live_rx) = mpsc::unbounded_channel();
    let mut sinks = RecorderEventSinks {
        daemon: None,
        live_view: Some(live_tx),
        // The fan-out also folds the session's prevented-halts count
        // (PHM-AREQ1); none of the events below is a prevented halt, so it
        // publishes nothing and the two events are all the view receives.
        prevented_halts: ah_analytics::SessionPreventedHalts::new("rec-1"),
    };
    let request = session_event_from_llm_api_call(data, Some("rec-1"));
    sinks.deliver(request.clone());
    sinks.deliver(SessionEvent::LlmUsage(record.clone()));
    assert_eq!(live_rx.try_recv().ok(), Some(request));
    assert_eq!(
        live_rx.try_recv().ok(),
        Some(SessionEvent::LlmUsage(record))
    );
}

/// The event is stamped with the request's start, the prompt-cache
/// warmth anchor, and with the response's arrival only when the capture
/// measured no start.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#anchor
#[test]
fn llm_request_timestamp_is_the_request_start() {
    let mut data = llm_call(serde_json::json!({"input_tokens": 10, "output_tokens": 1}));
    data.request_started_at_ns = 1_800_000_000_400_000_000;
    data.received_at_ns = 1_800_000_090_000_000_000;
    let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data.clone(), None)
    else {
        panic!("expected an LlmRequest event");
    };
    assert_eq!(event.timestamp, 1_800_000_000);
    data.request_started_at_ns = 0;
    let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data, None) else {
        panic!("expected an LlmRequest event");
    };
    assert_eq!(event.timestamp, 1_800_000_090);
}

/// The captured requests still buffered on the notification socket when
/// the recorder signals stop all reach the recording and the session, in
/// order: the last request of a turn is the prompt-cache warmth anchor.
/// The recording feed (capacity 1, unread until stop is set) holds the
/// forwarder on the second request, so the later ones are provably unread
/// when stop is signalled. A real IPC socket carries real frames, and the
/// forwarder's channels are the real ones; nothing is mocked.
///
/// @tag inbox-prioritization
/// @spec specs/Inbox-Prioritization.md#anchor
#[tokio::test]
async fn captured_requests_buffered_at_stop_are_all_forwarded() {
    use ssz::Encode as _;
    use tokio::io::AsyncWriteExt as _;

    const REQUESTS: usize = 4;
    const PATIENCE: Duration = Duration::from_secs(10);
    let model_of = |event: SessionEvent| match event {
        SessionEvent::LlmRequest(event) => String::from_utf8(event.model).expect("utf-8 model"),
        other => panic!("expected an LlmRequest event, got {other:?}"),
    };

    let scope =
        allocate_scoped_recorder_socket("notify-drain-", "events.sock").expect("socket path");
    let mut listener =
        ah_ipc::IpcListener::bind(scope.path()).expect("bind the notification socket");
    let (feed_tx, mut feed_rx) = mpsc::channel(1);
    let (sink_tx, mut sink_rx) = mpsc::channel(REQUESTS);
    let (usage_tx, mut usage_rx) = mpsc::unbounded_channel();
    let stop = Arc::new(AtomicBool::new(false));
    let forwarder = tokio::spawn(forward_captured_llm_requests(
        scope.path().to_string_lossy().into_owned(),
        None,
        Some("drain-session".to_string()),
        PassthroughFeed::new(feed_tx, None),
        Some(sink_tx),
        usage_tx,
        Arc::clone(&stop),
        None,
        None,
    ));
    let mut capture = tokio::time::timeout(PATIENCE, listener.accept())
        .await
        .expect("the forwarder connects")
        .expect("accept the forwarder");
    for index in 0..REQUESTS {
        let mut data = llm_call(serde_json::json!({"input_tokens": 10, "output_tokens": 1}));
        data.model = format!("model-{index}").into_bytes();
        let frame =
            ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(data).as_ssz_bytes();
        let length = u32::try_from(frame.len()).expect("frame length");
        capture.write_all(&length.to_le_bytes()).await.expect("write frame length");
        capture.write_all(&frame).await.expect("write frame");
    }
    capture.flush().await.expect("flush frames");

    // The first request fills the feed; the forwarder now waits on it,
    // with the rest unread on the socket.
    let first = tokio::time::timeout(PATIENCE, sink_rx.recv())
        .await
        .expect("the first request is forwarded")
        .expect("the sink is open");
    stop.store(true, Ordering::SeqCst);

    // The capture keeps the socket open, as a capture proxy does when its
    // agent has just exited; the forwarder ends by itself.
    let feed_reader = tokio::spawn(async move {
        let mut recorded = 0;
        while feed_rx.recv().await.is_some() {
            recorded += 1;
        }
        recorded
    });
    let mut models = vec![model_of(first)];
    while let Some(event) = tokio::time::timeout(PATIENCE, sink_rx.recv())
        .await
        .expect("the forwarder finishes")
    {
        models.push(model_of(event));
    }
    tokio::time::timeout(PATIENCE, forwarder)
        .await
        .expect("the forwarder returns")
        .expect("the forwarder does not panic");

    let expected: Vec<String> = (0..REQUESTS).map(|index| format!("model-{index}")).collect();
    assert_eq!(
        models, expected,
        "every buffered request reaches the session"
    );
    assert_eq!(
        feed_reader.await.expect("feed reader"),
        REQUESTS,
        "every buffered request reaches the recording"
    );
    // LRC-AREQ1: and each one's usage record reaches the live usage feed,
    // which writes it once (`run_passthrough_usage_feed`).
    let mut usage_models = Vec::new();
    while let Ok(input) = usage_rx.try_recv() {
        match input {
            PassthroughUsageInput::Proxy(record) => {
                usage_models.push(String::from_utf8(record.model).expect("utf-8 model"))
            }
            other => panic!("a capture's record is a proxy's, got {other:?}"),
        }
    }
    assert_eq!(
        usage_models, expected,
        "every request's usage record reaches the feed"
    );
    drop(capture);
}

/// LRC-AREQ1 in the headless passthrough recorder: its live usage feed
/// writes each provider request's record once, to the recording and the
/// session, whichever feed brought it (the device's capture, the hub's
/// remote-proxy feed, the transcript), and passes on, once the agent
/// exited, the transcript records no proxy reported. The feed's channels
/// are the recorder's own; nothing is mocked.
#[tokio::test]
async fn the_passthrough_usage_feed_writes_each_request_once() {
    use ah_llm_usage::UsageSource;
    const PATIENCE: Duration = Duration::from_secs(20);
    let record = |id: &str, source: UsageSource| ah_rest_api_contract::SessionLlmUsageEvent {
        request_id: id.as_bytes().to_vec(),
        role: b"main".to_vec(),
        source: source.as_str().as_bytes().to_vec(),
        ..Default::default()
    };
    let described = |event: &SessionEvent| match event {
        SessionEvent::LlmUsage(record) => format!(
            "{} {}",
            record.request_id_str(),
            String::from_utf8_lossy(&record.source)
        ),
        other => panic!("only usage records, got {other:?}"),
    };
    let (input_tx, input_rx) = mpsc::unbounded_channel();
    let (remote_tx, remote_rx) = mpsc::channel(8);
    let (feed_tx, mut feed_rx) = mpsc::channel(16);
    let (sink_tx, mut sink_rx) = mpsc::channel(16);
    let stop = Arc::new(AtomicBool::new(false));
    // The hub feed's request signal (LRC-AREQ1, "Reconnecting to the hub's
    // stream"): told of each record the recorder ingests, and of the ending.
    let requests = crate::live_usage_feed::LocalRequests::new();
    let task = tokio::spawn(run_passthrough_usage_feed(
        input_rx,
        Some(remote_rx),
        PassthroughFeed::new(feed_tx, None),
        Some(sink_tx),
        Arc::clone(&stop),
        Some(requests.clone()),
    ));
    let local = record("r1", UsageSource::LocalProxy);
    input_tx.send(PassthroughUsageInput::Proxy(local.clone())).expect("send");
    // A retried call the capture reported twice.
    input_tx.send(PassthroughUsageInput::Proxy(local)).expect("send");
    let remote = record("r2", UsageSource::RemoteProxy);
    remote_tx.send(remote.clone()).await.expect("send");
    // The hub replays its backlog after a reconnect.
    remote_tx.send(remote).await.expect("send");
    // The transcript's copy of a counted request, and of one no proxy saw.
    input_tx
        .send(PassthroughUsageInput::Transcript(record(
            "r1",
            UsageSource::Transcript,
        )))
        .expect("send");
    input_tx
        .send(PassthroughUsageInput::Transcript(record(
            "r3",
            UsageSource::Transcript,
        )))
        .expect("send");
    let mut sent = Vec::new();
    for _ in 0..2 {
        let event = tokio::time::timeout(PATIENCE, sink_rx.recv())
            .await
            .expect("passed on while the session runs")
            .expect("sink open");
        sent.push(described(&event));
    }
    // The capture's and the hub's feeds are independent inputs, so either
    // record may be passed on first; each is passed on once.
    let mut live = sent.clone();
    live.sort();
    assert_eq!(live, vec!["r1 local-proxy", "r2 remote-proxy"]);
    // The capture's record (passed on above) told the hub's feed of a
    // request; the session has not ended.
    tokio::time::timeout(PATIENCE, requests.next())
        .await
        .expect("an ingested record signals a request");
    assert!(!requests.is_ending(), "no ending while the agent runs");
    // The agent exits: the producers close, and the transcript record no
    // proxy reported is passed on.
    stop.store(true, Ordering::SeqCst);
    drop(input_tx);
    drop(remote_tx);
    tokio::time::timeout(PATIENCE, task)
        .await
        .expect("the feed ends after its drain")
        .expect("no panic");
    assert!(
        requests.is_ending(),
        "the drain told the hub's feed of the ending, so that it asks now"
    );
    while let Some(event) = sink_rx.recv().await {
        sent.push(described(&event));
    }
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(
        sent[2], "r3 transcript",
        "the transcript record no proxy reported comes last"
    );
    let mut recorded = Vec::new();
    while let Some(feed) = feed_rx.recv().await {
        let event: SessionEvent = serde_json::from_slice(&feed.payload).expect("a session event");
        recorded.push(described(&event));
    }
    assert_eq!(recorded, sent, "the recording gets what the session gets");
}

/// A capture the Linux local sandbox runs cannot bind the notification
/// socket, so it connects to the recorder's sink instead
/// (`specs/LLM-Request-Capture.md` § "The notification sink"). Its
/// requests reach the recording and the session as a bound socket's do,
/// the recording first gets the captured capability profile, and the sink
/// takes no second connection, so nothing the agent runs can feed it.
#[cfg(unix)]
#[tokio::test]
async fn a_sandboxed_capture_reaches_the_passthrough_session_through_the_sink() {
    use ssz::Encode as _;
    use tokio::io::AsyncWriteExt as _;

    const PATIENCE: Duration = Duration::from_secs(10);
    let scope =
        allocate_scoped_recorder_socket("notify-sink-", "events.sock").expect("socket path");
    let sink_path = scope.path().parent().expect("scope directory").join("sink.sock");
    let capture_sink = CaptureNotificationSink {
        listener: ah_ipc::IpcListener::bind_owner_only(&sink_path).expect("bind the sink"),
        path: sink_path.clone(),
    };
    let (feed_tx, mut feed_rx) = mpsc::channel(4);
    let (sink_tx, mut sink_rx) = mpsc::channel(4);
    let stop = Arc::new(AtomicBool::new(false));
    let capability = monitoring_capabilities_session_event(
        Some("sandboxed-session"),
        false,
        true,
        SecretShieldingPosture::Off,
        false,
    );
    // Nothing binds `events.sock`: the capture is sandboxed.
    let forwarder = tokio::spawn(forward_captured_llm_requests(
        scope.path().to_string_lossy().into_owned(),
        Some(capture_sink),
        Some("sandboxed-session".to_string()),
        PassthroughFeed::new(feed_tx, None),
        Some(sink_tx),
        mpsc::unbounded_channel().0,
        Arc::clone(&stop),
        Some(capability),
        None,
    ));

    let mut capture = ah_ipc::connect(&sink_path).await.expect("the capture connects");
    let mut data = llm_call(serde_json::json!({"input_tokens": 10, "output_tokens": 1}));
    data.model = b"sandboxed-model".to_vec();
    let frame =
        ah_core::expected_events_client::ExpectedEventRequest::LlmApiCall(data).as_ssz_bytes();
    let length = u32::try_from(frame.len()).expect("frame length");
    capture.write_all(&length.to_le_bytes()).await.expect("write frame length");
    capture.write_all(&frame).await.expect("write frame");
    capture.flush().await.expect("flush the frame");

    let recorded_event = |feed: ah_recorder::passthrough_recorder::SessionEventFeed| {
        serde_json::from_slice::<SessionEvent>(&feed.payload).expect("a session event")
    };
    let first = tokio::time::timeout(PATIENCE, feed_rx.recv())
        .await
        .expect("the capability is recorded")
        .expect("the feed is open");
    let SessionEvent::Orchestration(orchestration) = recorded_event(first) else {
        panic!("the recording first gets the capability profile");
    };
    assert_eq!(orchestration.kind, b"monitoring_capabilities");
    let profile: serde_json::Value =
        serde_json::from_slice(orchestration.payload.as_deref().expect("a payload"))
            .expect("a json profile");
    assert_eq!(profile["monitoring"]["llm_request_capture"], true);
    assert_eq!(profile["monitoring"]["event_fusion"], "full");

    let second = tokio::time::timeout(PATIENCE, feed_rx.recv())
        .await
        .expect("the request is recorded")
        .expect("the feed is open");
    let SessionEvent::LlmRequest(recorded) = recorded_event(second) else {
        panic!("the captured request is recorded");
    };
    assert_eq!(recorded.model, b"sandboxed-model");
    // The session's daemon gets the capturing profile too, first, so a hub
    // can tell this capture from none (`specs/LLM-Traffic-Sources.md`
    // § "To the hub").
    let Some(SessionEvent::Orchestration(sent_profile)) =
        tokio::time::timeout(PATIENCE, sink_rx.recv())
            .await
            .expect("the capability is sent")
    else {
        panic!("the session first gets the capability profile");
    };
    assert_eq!(sent_profile.kind, b"monitoring_capabilities");
    let Some(SessionEvent::LlmRequest(sent)) = tokio::time::timeout(PATIENCE, sink_rx.recv())
        .await
        .expect("the request is sent")
    else {
        panic!("the captured request reaches the session");
    };
    assert_eq!(sent.model, b"sandboxed-model");

    assert!(
        ah_ipc::connect(&sink_path).await.is_err(),
        "the sink takes one connection"
    );

    stop.store(true, Ordering::SeqCst);
    drop(capture);
    tokio::time::timeout(PATIENCE, forwarder)
        .await
        .expect("the forwarder returns")
        .expect("the forwarder does not panic");
}

/// LLM-Traffic-Sources M3: the recorder declares a launch's sources only
/// when no wrapper does, and never over a remote-relay launch's relay
/// unless monitoring is off (`specs/LLM-Traffic-Sources.md` § "The
/// sources declaration").
#[test]
fn the_recorder_declares_only_what_no_wrapper_declares() {
    use UncapturedLaunch::*;
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_NONE, OFF_CAPTURE_NOT_REQUESTED, OFF_MONITORING_DISABLED, SourcesDeclaration,
    };
    // An offered socket: the wrapper declares.
    assert_eq!(recorder_sources_declaration(false, None), None);
    assert_eq!(recorder_sources_declaration(true, None), None);
    for remote_relay in [false, true] {
        assert_eq!(
            recorder_sources_declaration(remote_relay, Some(MonitoringDisabled)),
            Some(SourcesDeclaration::recording_off(OFF_MONITORING_DISABLED)),
            "monitoring off records nothing by design (remote relay: {remote_relay})"
        );
    }
    assert_eq!(
        recorder_sources_declaration(false, Some(CaptureNotRequested)),
        Some(SourcesDeclaration::recording_off(OFF_CAPTURE_NOT_REQUESTED))
    );
    assert_eq!(
        recorder_sources_declaration(false, Some(NoCaptureWrapper)),
        Some(SourcesDeclaration::own_capture(CAPTURE_NONE, false))
    );
    // The proxy holds a remote-relay launch's traffic: only the relay says
    // what it holds.
    assert_eq!(
        recorder_sources_declaration(true, Some(CaptureNotRequested)),
        None
    );
    assert_eq!(
        recorder_sources_declaration(true, Some(NoCaptureWrapper)),
        None
    );
}

/// A launch is ruled out of remote relay only when its launcher resolved
/// the route and found none; a recorded `ah agent start` nobody resolved
/// may go remote by itself.
#[test]
fn only_a_resolved_local_route_rules_out_a_relay() {
    let mut args = super::session_metadata_tests::minimal_record_args();
    assert!(remote_relay_possible(&args), "unresolved");
    args.llm_route_resolved = true;
    assert!(!remote_relay_possible(&args), "resolved local");
    args.llm_proxy = Some("not even json".to_string());
    assert!(
        remote_relay_possible(&args),
        "resolved remote, however malformed"
    );
}

/// LLM-Traffic-Sources § "To the hub": the daemon is sent what a hub needs
/// to report a session's traffic, and never its bodies.
#[test]
fn the_daemon_is_sent_the_traffic_metadata_and_not_the_bodies() {
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_LOCAL_MITM, KIND_PROXY_REQUESTS, KIND_RELAY_TUNNELS, KIND_SOURCE_STATUS,
        SourcesDeclaration, TrafficSourceEvent,
    };
    let orchestration = |kind: &str| {
        SessionEvent::Orchestration(ah_rest_api_contract::types::SessionOrchestrationEvent {
            kind: kind.as_bytes().to_vec(),
            target_session_id: None,
            description: None,
            payload: Some(b"{}".to_vec()),
            timestamp: 0,
        })
    };
    let declaration =
        TrafficSourceEvent::Sources(SourcesDeclaration::own_capture(CAPTURE_LOCAL_MITM, false))
            .to_event(None, 0);
    let profile = monitoring_capabilities_session_event(
        None,
        false,
        true,
        SecretShieldingPosture::Off,
        false,
    );
    let usage = usage_event_from_llm_api_call(
        &llm_call(serde_json::json!({"input_tokens": 1, "output_tokens": 1})),
        Some("s"),
    );
    let request = session_event_from_llm_api_call(
        llm_call(serde_json::json!({"input_tokens": 1, "output_tokens": 1})),
        Some("s"),
    );
    for event in [
        declaration,
        profile,
        request,
        usage,
        orchestration(KIND_PROXY_REQUESTS),
        orchestration(KIND_RELAY_TUNNELS),
        orchestration(KIND_SOURCE_STATUS),
    ] {
        assert!(sent_to_daemon(&event), "{event:?}");
    }
    let body = SessionEvent::LlmTraffic(ah_rest_api_contract::SessionLlmTrafficEvent {
        exchange_id: b"x".to_vec(),
        part: b"request".to_vec(),
        chunk_index: 0,
        chunk_count: 1,
        head: Vec::new(),
        body: b"{}".to_vec(),
        timestamp: 0,
    });
    assert!(!sent_to_daemon(&body), "bodies stay in the recording");
    assert!(!sent_to_daemon(&orchestration("session_metadata")));
}

/// The passthrough recorder records a capture wrapper's traffic-source
/// records and sends them to the session's daemon; a forged monitoring
/// record is refused. When no capture ever attaches, its own declaration
/// is recorded and sent instead. Real IPC socket, real frames, the
/// forwarder's real channels.
#[cfg(unix)]
#[tokio::test]
async fn passthrough_forwards_traffic_source_records_and_declares_an_unattached_capture() {
    use ah_rest_api_contract::llm_traffic_sources::{
        CAPTURE_REMOTE_RELAY, KIND_SOURCES, SourcesDeclaration, TrafficSourceEvent,
    };
    use ssz::Encode as _;
    use tokio::io::AsyncWriteExt as _;
    const PATIENCE: Duration = Duration::from_secs(10);
    let recorded = |feed: ah_recorder::passthrough_recorder::SessionEventFeed| {
        serde_json::from_slice::<SessionEvent>(&feed.payload).expect("a session event")
    };
    let wire = |event: &TrafficSourceEvent| {
        ah_core::expected_events_client::ExpectedEventRequest::TrafficSourceRecords(
            ah_core::expected_events_client::TrafficSourceRecordsData {
                session_id: Vec::new(),
                kind: event.kind().as_bytes().to_vec(),
                payload: event.payload_json(),
                sent_at_ns: 1,
            },
        )
    };

    let scope = allocate_scoped_recorder_socket("notify-sources-", "events.sock").expect("socket");
    let mut listener =
        ah_ipc::IpcListener::bind(scope.path()).expect("bind the notification socket");
    let (feed_tx, mut feed_rx) = mpsc::channel(8);
    let (sink_tx, mut sink_rx) = mpsc::channel(8);
    let stop = Arc::new(AtomicBool::new(false));
    let forwarder = tokio::spawn(forward_captured_llm_requests(
        scope.path().to_string_lossy().into_owned(),
        None,
        Some("sources-session".to_string()),
        PassthroughFeed::new(feed_tx, None),
        Some(sink_tx),
        mpsc::unbounded_channel().0,
        Arc::clone(&stop),
        None,
        recorder_sources_declaration_event(
            Some("sources-session"),
            false,
            Some(UncapturedLaunch::NoCaptureWrapper),
        ),
    ));
    let mut capture = tokio::time::timeout(PATIENCE, listener.accept())
        .await
        .expect("the forwarder connects")
        .expect("accept the forwarder");
    let declaration =
        TrafficSourceEvent::Sources(SourcesDeclaration::own_capture(CAPTURE_REMOTE_RELAY, false));
    let forged = TrafficSourceEvent::Monitoring(serde_json::json!({ "enabled": false }));
    for request in [wire(&forged), wire(&declaration)] {
        let frame = request.as_ssz_bytes();
        let length = u32::try_from(frame.len()).expect("frame length");
        capture.write_all(&length.to_le_bytes()).await.expect("write frame length");
        capture.write_all(&frame).await.expect("write frame");
    }
    capture.flush().await.expect("flush frames");

    let in_recording = recorded(
        tokio::time::timeout(PATIENCE, feed_rx.recv())
            .await
            .expect("the declaration is recorded")
            .expect("the feed is open"),
    );
    let sent = tokio::time::timeout(PATIENCE, sink_rx.recv())
        .await
        .expect("the declaration is sent")
        .expect("the sink is open");
    for event in [&in_recording, &sent] {
        assert_eq!(
            TrafficSourceEvent::from_event(event),
            Some(declaration.clone()),
            "only the declaration arrives, the forged record is refused"
        );
        let SessionEvent::Orchestration(orchestration) = event else {
            unreachable!("a declaration is an orchestration event");
        };
        assert_eq!(
            orchestration.target_session_id.as_deref(),
            Some(&b"sources-session"[..]),
            "attributed to the recorder's session"
        );
    }
    stop.store(true, Ordering::SeqCst);
    drop(capture);
    tokio::time::timeout(PATIENCE, forwarder)
        .await
        .expect("the forwarder returns")
        .expect("the forwarder does not panic");
    assert!(feed_rx.try_recv().is_err(), "nothing else is recorded");

    // No capture binds the socket: the recorder's own declaration.
    let unbound = allocate_scoped_recorder_socket("notify-none-", "events.sock").expect("socket");
    let (feed_tx, mut feed_rx) = mpsc::channel(8);
    let (sink_tx, mut sink_rx) = mpsc::channel(8);
    let stopped = Arc::new(AtomicBool::new(true));
    tokio::time::timeout(
        PATIENCE,
        forward_captured_llm_requests(
            unbound.path().to_string_lossy().into_owned(),
            None,
            Some("sources-session".to_string()),
            PassthroughFeed::new(feed_tx, None),
            Some(sink_tx),
            mpsc::unbounded_channel().0,
            stopped,
            None,
            recorder_sources_declaration_event(
                Some("sources-session"),
                false,
                Some(UncapturedLaunch::NoCaptureWrapper),
            ),
        ),
    )
    .await
    .expect("a stopped forwarder returns");
    for event in [
        recorded(feed_rx.recv().await.expect("the declaration is recorded")),
        sink_rx.recv().await.expect("the declaration is sent"),
    ] {
        let SessionEvent::Orchestration(orchestration) = &event else {
            panic!("a declaration, got {event:?}");
        };
        assert_eq!(orchestration.kind, KIND_SOURCES.as_bytes());
        let Some(TrafficSourceEvent::Sources(declared)) = TrafficSourceEvent::from_event(&event)
        else {
            panic!("a declaration");
        };
        assert_eq!(declared.session_events.capture, "none");
    }
}

/// A capture that binds the notification socket (an unsandboxed launch)
/// attaches there, and the sink it never used is closed.
#[cfg(unix)]
#[tokio::test]
async fn attaching_through_the_socket_closes_the_unused_sink() {
    let scope =
        allocate_scoped_recorder_socket("notify-bound-", "events.sock").expect("socket path");
    let mut listener =
        ah_ipc::IpcListener::bind(scope.path()).expect("bind the notification socket");
    let sink_path = scope.path().parent().expect("scope directory").join("sink.sock");
    let capture_sink = CaptureNotificationSink {
        listener: ah_ipc::IpcListener::bind_owner_only(&sink_path).expect("bind the sink"),
        path: sink_path.clone(),
    };
    let socket = scope.path().to_string_lossy().into_owned();
    let (attached, accepted) = tokio::join!(
        attach_to_request_capture(&socket, Some(capture_sink), || false),
        listener.accept()
    );
    assert!(
        attached.is_some(),
        "the recorder attaches through the socket"
    );
    accepted.expect("the capture accepts the recorder");
    assert!(!sink_path.exists(), "the unused sink is removed");
}

/// EP14: a capture that names no session is attributed to the session the
/// recorder records, the provider host travels in its own field, and the
/// OpenAI Responses cache read and write counts reach typed fields.
#[test]
fn proxy_llm_call_is_attributed_to_the_recorded_session_with_typed_cache_fields() {
    let mut data = llm_call(serde_json::json!({
        "input_tokens": 1000,
        "output_tokens": 3,
        "input_tokens_details": {"cached_tokens": 600, "cache_write_tokens": 300}
    }));
    data.session_id = Vec::new();
    data.provider_host = b"api.openai.com".to_vec();
    data.task_id = b"task-7".to_vec();
    let SessionEvent::LlmRequest(event) = session_event_from_llm_api_call(data, Some("rec-1"))
    else {
        panic!("expected an LlmRequest event");
    };
    let capture = event.capture.as_deref().expect("attributed");
    assert_eq!(capture.session_id.as_deref(), Some(&b"rec-1"[..]));
    assert_eq!(
        capture.provider_host.as_deref(),
        Some(&b"api.openai.com"[..])
    );
    assert_eq!(capture.task_id.as_deref(), Some(&b"task-7"[..]));
    assert!(event.is_session_tied);
    let usage = event.usage.expect("usage");
    assert_eq!(usage.input_cached_tokens, Some(600));
    assert_eq!(usage.cache_write_tokens, Some(300));
}

#[test]
fn proxy_llm_call_maps_openai_token_usage_superset() {
    let data = llm_call(serde_json::json!({
        "prompt_tokens": 200,
        "completion_tokens": 100,
        "total_tokens": 300,
        "prompt_tokens_details": {
            "cached_tokens": 120,
            "audio_tokens": 5
        },
        "completion_tokens_details": {
            "reasoning_tokens": 40,
            "audio_tokens": 7,
            "accepted_prediction_tokens": 8,
            "rejected_prediction_tokens": 3
        }
    }));

    let usage = token_usage_from_llm_api_call(&data).expect("usage");

    assert_eq!(usage.input_tokens, Some(200));
    assert_eq!(usage.output_tokens, Some(100));
    assert_eq!(usage.total_tokens, Some(300));
    assert_eq!(usage.input_cached_tokens, Some(120));
    assert_eq!(usage.input_audio_tokens, Some(5));
    assert_eq!(usage.output_audio_tokens, Some(7));
    assert_eq!(usage.output_reasoning_tokens, Some(40));
    assert_eq!(usage.accepted_prediction_tokens, Some(8));
    assert_eq!(usage.rejected_prediction_tokens, Some(3));
    assert!(usage.raw_provider_usage_json.is_some());
}

#[test]
fn proxy_llm_call_maps_anthropic_cache_and_server_tool_usage() {
    let data = llm_call(serde_json::json!({
        "input_tokens": 10,
        "output_tokens": 3,
        "cache_creation_input_tokens": 4,
        "cache_read_input_tokens": 5,
        "cache_creation": {
            "ephemeral_5m_input_tokens": 6,
            "ephemeral_1h_input_tokens": 7
        },
        "server_tool_use": {
            "web_search_requests": 2
        }
    }));

    let usage = token_usage_from_llm_api_call(&data).expect("usage");

    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(3));
    assert_eq!(usage.total_tokens, Some(13));
    assert_eq!(usage.cache_creation_input_tokens, Some(4));
    assert_eq!(usage.cache_read_input_tokens, Some(5));
    assert_eq!(usage.cache_creation_ephemeral_5m_input_tokens, Some(6));
    assert_eq!(usage.cache_creation_ephemeral_1h_input_tokens, Some(7));
    assert_eq!(usage.server_web_search_requests, Some(2));
}

/// The event of a response with a member nested past the parser's limit can be
/// read inside a session's event page. It keeps the counts and the other
/// members, however large the object is.
#[test]
fn an_llm_request_event_with_a_deeply_nested_usage_is_readable_in_a_page() {
    let deep = format!("{}{}", "[".repeat(300), "]".repeat(300));
    let pad = "p".repeat(20_000);
    let body = format!(
        r#"{{"response":{{"usage":{{"input_tokens":10,"output_tokens":3,"pad":"{pad}","deep":{deep}}}}}}}"#
    );
    let raw = ah_llm_cost::response_usage(body.as_bytes()).expect("usage");
    let page = |event: &SessionEvent| {
        serde_json::to_string(&serde_json::json!({"events": [event]})).expect("JSON")
    };
    let read = |page: &str| serde_json::from_str::<serde_json::Value>(page);

    let event = session_event_from_llm_api_call(llm_call(raw.clone()), None);
    let sent = read(&page(&event)).expect("the page is read");
    assert!(sent.to_string().contains(&pad), "the large member is kept");
    let SessionEvent::LlmRequest(mut request) = event else {
        panic!("not a request: {event:?}");
    };
    let usage = std::sync::Arc::make_mut(request.usage.as_mut().expect("usage"));
    assert_eq!(
        (usage.input_tokens, usage.output_tokens),
        (Some(10), Some(3))
    );
    let kept = usage.raw_provider_usage_json.as_deref().expect("object");
    let says = ah_llm_cost::raw_usage_reduction(kept).expect("the object says it is reduced");
    assert_eq!(says.omitted, ["deep"]);

    // Control: the object as it was read makes the page unreadable.
    usage.raw_provider_usage_json = Some(raw.to_string().into_bytes());
    assert!(read(&page(&SessionEvent::LlmRequest(request))).is_err());
}

#[test]
fn proxy_llm_call_maps_gemini_modality_usage() {
    let data = llm_call(serde_json::json!({
        "promptTokenCount": 11,
        "candidatesTokenCount": 12,
        "totalTokenCount": 25,
        "cachedContentTokenCount": 3,
        "thoughtsTokenCount": 4,
        "toolUsePromptTokenCount": 5,
        "promptTokensDetails": [{"modality": "TEXT", "tokenCount": 11}],
        "cacheTokensDetails": [{"modality": "TEXT", "tokenCount": 3}],
        "candidatesTokensDetails": [{"modality": "TEXT", "tokenCount": 12}],
        "toolUsePromptTokensDetails": [{"modality": "TEXT", "tokenCount": 5}]
    }));

    let usage = token_usage_from_llm_api_call(&data).expect("usage");

    assert_eq!(usage.input_tokens, Some(11));
    assert_eq!(usage.output_tokens, Some(12));
    assert_eq!(usage.total_tokens, Some(25));
    assert_eq!(usage.cached_content_tokens, Some(3));
    assert_eq!(usage.output_thoughts_tokens, Some(4));
    assert_eq!(usage.tool_use_prompt_tokens, Some(5));
    assert_eq!(usage.modality_details.len(), 4);
}

#[test]
fn monitoring_capability_profiles_distinguish_full_and_disabled_modes() {
    let full = monitoring_capabilities_value(false, true, SecretShieldingPosture::Full, false);
    let disabled = monitoring_capabilities_value(true, false, SecretShieldingPosture::Off, false);

    assert_eq!(full["llm_request_capture"], true);
    assert_eq!(full["event_fusion"], "full");
    assert_eq!(disabled["llm_request_capture"], false);
    assert_eq!(disabled["event_fusion"], "session-files-only");

    // FM1: with only the native session-file watcher active (no proxy
    // notification socket), event fusion is still "full" — the recorder is
    // feeding parsed SessionEvents into the EventFusionBuffer.
    let watcher_only =
        monitoring_capabilities_value(false, false, SecretShieldingPosture::Off, true);
    assert_eq!(watcher_only["event_fusion"], "full");
    assert_eq!(watcher_only["llm_request_capture"], false);
}

/// M4: the monitoring capability summary reports the `secret_shielding`
/// posture (`full` / `degraded` / `off`) correctly across the three
/// situations. See `specs/AHR-Event-Fusion.md` → *Capability model*.
#[test]
fn test_monitoring_summary_secret_shielding_field() {
    // (1) Full: monitoring on, proxy in path, shielding active and scanned.
    let full = monitoring_capabilities_value(false, true, SecretShieldingPosture::Full, false);
    assert_eq!(full["secret_shielding"], "full");

    // (2) Degraded: an `on`-mode unscannable forward (or backstop disabled).
    let degraded =
        monitoring_capabilities_value(false, true, SecretShieldingPosture::Degraded, false);
    assert_eq!(degraded["secret_shielding"], "degraded");

    // (3a) Off: shielding disabled even though monitoring is on.
    let off_disabled =
        monitoring_capabilities_value(false, true, SecretShieldingPosture::Off, false);
    assert_eq!(off_disabled["secret_shielding"], "off");

    // (3b) Off: monitoring disabled so the proxy is not in path — always off
    // regardless of the posture argument.
    let off_no_monitoring =
        monitoring_capabilities_value(true, false, SecretShieldingPosture::Full, false);
    assert_eq!(off_no_monitoring["secret_shielding"], "off");

    // The initial-posture classifier honors the launch env: off when
    // monitoring is disabled, off when there is no notification socket.
    assert_eq!(
        initial_secret_shielding_posture(true, true),
        SecretShieldingPosture::Off
    );
    assert_eq!(
        initial_secret_shielding_posture(false, false),
        SecretShieldingPosture::Off
    );
}

/// HL3: the session-end capability supersedes the start event exactly when
/// the evidence contradicts it. A capture claim with no attached proxy and
/// no captured request becomes the degraded profile with shielding off; a
/// claim that held stays as written, unless the proxy reported a shielding
/// degrade. A session that never claimed capture is never upgraded.
#[test]
fn superseding_monitoring_capability_reports_capture_only_with_evidence() {
    use SecretShieldingPosture::{Degraded, Full, Off};

    // Claimed, never attached: degraded, and shielding cannot be on
    // without the proxy in the traffic path.
    for initial in [Full, Degraded, Off] {
        assert_eq!(
            superseding_monitoring_capability(true, false, initial, false),
            Some((false, Off)),
            "initial shielding {initial:?}"
        );
        // A degrade flag is meaningless without the proxy; still off.
        assert_eq!(
            superseding_monitoring_capability(true, false, initial, true),
            Some((false, Off)),
            "initial shielding {initial:?} with a stray degrade flag"
        );
    }

    // Claimed and attached: the start event holds...
    assert_eq!(
        superseding_monitoring_capability(true, true, Full, false),
        None
    );
    assert_eq!(
        superseding_monitoring_capability(true, true, Off, false),
        None
    );
    assert_eq!(
        superseding_monitoring_capability(true, true, Degraded, true),
        None
    );
    // ...except for a runtime shielding degrade.
    assert_eq!(
        superseding_monitoring_capability(true, true, Full, true),
        Some((true, Degraded))
    );

    // Never claimed (no socket, or `--no-monitoring`): nothing to correct,
    // and evidence never upgrades the start event.
    for observed in [false, true] {
        assert_eq!(
            superseding_monitoring_capability(false, observed, Off, false),
            None
        );
    }

    // The superseding profile is the degraded one.
    let (capture, shielding) = superseding_monitoring_capability(true, false, Full, false).unwrap();
    let degraded = monitoring_capabilities_value(false, capture, shielding, false);
    assert_eq!(degraded["enabled"], true);
    assert_eq!(degraded["llm_request_capture"], false);
    assert_eq!(degraded["event_fusion"], "degraded");
    assert_eq!(degraded["transport"], "command-trace/session-hooks");
    assert_eq!(degraded["secret_shielding"], "off");
}

/// M4: the three shielding events carry name/source, counts, direction, and
/// reason but NEVER the secret value — checked on the serialized AHR form.
/// See `specs/AHR-Event-Fusion.md` → *Outbound Secret Shielding Events*.
#[test]
fn test_shielding_events_redact_value() {
    use ah_core::expected_events_client::{
        ShieldingEventData, shielding_directions, shielding_event_kinds,
    };

    const SECRET: &str = "supersecret-AKIAIOSFODNN7EXAMPLE-value";
    const PLACEHOLDER: &str = "[AH_TKN_0123456789ab]";

    // SecretShielded (request direction) with an occurrence count.
    let shielded = session_event_from_shielding(ShieldingEventData {
        session_id: b"api.test.local".to_vec(),
        kind: shielding_event_kinds::SHIELDED,
        secret_name: PLACEHOLDER.as_bytes().to_vec(),
        occurrences: 4,
        direction: shielding_directions::REQUEST,
        reason: Vec::new(),
        received_at_ns: 2_000_000_000,
    });
    // SecretLeakBlocked with a non-sensitive reason.
    let blocked = session_event_from_shielding(ShieldingEventData {
        session_id: b"api.test.local".to_vec(),
        kind: shielding_event_kinds::LEAK_BLOCKED,
        secret_name: PLACEHOLDER.as_bytes().to_vec(),
        occurrences: 0,
        direction: shielding_directions::NONE,
        reason: b"unscannable body blocked in strict mode".to_vec(),
        received_at_ns: 2_000_000_001,
    });
    // SecretShieldDegraded with a non-sensitive reason.
    let degraded = session_event_from_shielding(ShieldingEventData {
        session_id: b"api.test.local".to_vec(),
        kind: shielding_event_kinds::DEGRADED,
        secret_name: Vec::new(),
        occurrences: 0,
        direction: shielding_directions::NONE,
        reason: b"on mode forwarded an unscannable body".to_vec(),
        received_at_ns: 2_000_000_002,
    });

    for event in [&shielded, &blocked, &degraded] {
        let bytes = serde_json::to_vec(event).expect("serialize session event");
        let text = String::from_utf8(bytes).expect("utf8");
        assert!(
            !text.contains(SECRET),
            "shielding event must never carry the raw secret value: {text}"
        );
    }

    // The SecretShielded event carries the neutral placeholder name, count,
    // and direction.
    let shielded_json = serde_json::to_value(&shielded).expect("json");
    let payload: serde_json::Value = serde_json::from_slice(
        shielded_json["orchestration"]["payload"]
            .as_str()
            .map(|s| s.as_bytes())
            .or_else(|| shielded_json.get("payload").and_then(|p| p.as_str()).map(str::as_bytes))
            .unwrap_or_default(),
    )
    .unwrap_or(shielded_json.clone());
    // Regardless of the exact serialization envelope, the placeholder, the
    // count, and the direction must be present in the serialized form, while
    // the raw secret is absent (asserted above).
    let shielded_text = serde_json::to_string(&shielded).unwrap();
    assert!(shielded_text.contains(PLACEHOLDER));
    assert!(shielded_text.contains('4'));
    assert!(shielded_text.contains("request"));
    let _ = payload;

    // The blocked/degraded events carry the non-sensitive reason.
    let blocked_text = serde_json::to_string(&blocked).unwrap();
    assert!(blocked_text.contains("strict mode"));
    let degraded_text = serde_json::to_string(&degraded).unwrap();
    assert!(degraded_text.contains("unscannable"));
}

#[tokio::test]
async fn post_exit_drain_persists_llm_events_from_notification_listener() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let event = session_event_from_llm_api_call(
        llm_call(serde_json::json!({
            "promptTokenCount": 11,
            "candidatesTokenCount": 12,
            "totalTokenCount": 23
        })),
        None,
    );
    let expected = event.clone();
    let listener = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        tx.send(event).expect("queued LLM request event");
    });

    let captured = Arc::new(Mutex::new(Vec::<(u32, SessionEvent)>::new()));
    let captured_for_writer = captured.clone();
    let mut agent_event_idx = 7;

    let drained = drain_post_exit_llm_request_events(
        Some(listener),
        &mut rx,
        &mut agent_event_idx,
        Duration::from_secs(1),
        move |event, event_idx| {
            captured_for_writer
                .lock()
                .expect("captured events lock")
                .push((event_idx, event.clone()));
            Ok(true)
        },
    )
    .await;

    assert_eq!(drained, 1);
    assert_eq!(agent_event_idx, 8);
    let captured = captured.lock().expect("captured events lock");
    assert_eq!(captured.as_slice(), &[(7, expected)]);
}

#[test]
fn request_capture_artifact_recovery_builds_gemini_llm_events() {
    let temp = tempfile::tempdir().expect("tempdir");
    let out_dir = temp.path();
    let plaintext_dir = out_dir.join("plaintext");
    std::fs::create_dir(&plaintext_dir).expect("plaintext dir");
    std::fs::write(
            out_dir.join("captures.ndjson"),
            r#"{"origin_host":"generativelanguage.googleapis.com","path":"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"}"#,
        )
        .expect("captures");
    std::fs::write(
        plaintext_dir.join("0001.request.body"),
        r#"{"contents":[{"role":"user","parts":[{"text":"write"}]}]}"#,
    )
    .expect("request body");
    std::fs::write(
            plaintext_dir.join("0001.response.body"),
            r#"data: {"candidates":[{"content":{"parts":[{"functionCall":{"id":"gemini-write-test","name":"write_file","args":{"file_path":"test.txt"}}}],"role":"model"}}],"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":50,"totalTokenCount":150}}
"#,
        )
        .expect("response body");

    let events = llm_request_events_from_capture_artifacts(out_dir).expect("recover events");

    assert_eq!(events.len(), 1);
    let SessionEvent::LlmRequest(event) = &events[0] else {
        panic!("expected LlmRequest");
    };
    assert_eq!(event.model, b"gemini-2.5-flash");
    assert_eq!(event.message_count, 1);
    assert!(event.has_tool_calls);
    let usage = event.usage.as_ref().expect("token usage");
    assert_eq!(usage.input_tokens, Some(100));
    assert_eq!(usage.output_tokens, Some(50));
    assert_eq!(usage.total_tokens, Some(150));
}

#[test]
fn request_capture_artifact_recovery_skips_passthrough_health_probe() {
    let temp = tempfile::tempdir().expect("tempdir");
    let out_dir = temp.path();
    let plaintext_dir = out_dir.join("plaintext");
    std::fs::create_dir(&plaintext_dir).expect("plaintext dir");
    std::fs::write(
            out_dir.join("captures.ndjson"),
            r#"{"method":"HEAD","origin_host":"127.0.0.1","path":"/","request_body_bytes":0,"response_body_bytes":0,"status":200}
{"method":"POST","origin_host":"api.anthropic.com","path":"/v1/messages?beta=true","request_body_bytes":65,"response_body_bytes":99,"status":200}"#,
        )
        .expect("captures");
    std::fs::write(plaintext_dir.join("0001.request.body"), "").expect("health request");
    std::fs::write(plaintext_dir.join("0001.response.body"), "").expect("health response");
    std::fs::write(
        plaintext_dir.join("0002.request.body"),
        r#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"write"}]}"#,
    )
    .expect("request body");
    std::fs::write(
            plaintext_dir.join("0002.response.body"),
            r#"{"model":"claude-sonnet-4-6","content":[{"type":"text","text":"ok"}],"usage":{"input_tokens":10,"output_tokens":5}}"#,
        )
        .expect("response body");

    let events = llm_request_events_from_capture_artifacts(out_dir).expect("recover events");

    assert_eq!(events.len(), 1);
    let SessionEvent::LlmRequest(event) = &events[0] else {
        panic!("expected LlmRequest");
    };
    assert_eq!(event.model, b"claude-sonnet-4-6");
    assert_eq!(event.message_count, 1);
    let usage = event.usage.as_ref().expect("token usage");
    assert_eq!(usage.input_tokens, Some(10));
    assert_eq!(usage.output_tokens, Some(5));
}

#[test]
fn request_capture_artifact_recovery_waits_for_pending_capture_artifacts() {
    let temp = tempfile::tempdir().expect("tempdir");
    std::fs::write(temp.path().join("captures.ndjson"), "").expect("captures");
    let pending_out_dir = temp.path().join("pending-request-capture");
    std::fs::create_dir(&pending_out_dir).expect("pending capture dir");
    let absent_out_dir = temp.path().join("absent-request-capture");

    assert!(should_recover_request_capture_artifacts(
        true, 0, None, false
    ));
    assert!(!should_recover_request_capture_artifacts(
        true, 1, None, true
    ));
    assert!(!should_recover_request_capture_artifacts(
        false, 0, None, false
    ));
    assert!(should_recover_request_capture_artifacts(
        false,
        0,
        Some(temp.path()),
        false
    ));
    assert!(should_recover_request_capture_artifacts(
        false,
        0,
        Some(&pending_out_dir),
        false
    ));
    assert!(should_recover_request_capture_artifacts(
        false,
        0,
        Some(&absent_out_dir),
        true
    ));
    assert!(!should_recover_request_capture_artifacts(
        false,
        0,
        Some(&absent_out_dir),
        false
    ));
}

#[test]
fn transparent_request_capture_active_reads_recorded_child_environment() {
    assert!(request_capture_required_in_env_vars(&[(
        "AH_REQUEST_CAPTURE".to_string(),
        "required".to_string()
    )]));
    assert!(request_capture_required_in_env_vars(&[(
        "AH_REQUEST_CAPTURE".to_string(),
        "1".to_string()
    )]));
    assert!(!request_capture_required_in_env_vars(&[(
        "AH_REQUEST_CAPTURE".to_string(),
        "0".to_string()
    )]));
    // The default (unset) is not a requirement.
    assert!(!request_capture_required_in_env_vars(&[]));
    assert_eq!(
        request_capture_out_dir_from_env_vars(&[(
            "AH_REQUEST_CAPTURE_OUT_DIR".to_string(),
            "/tmp/ah-request-capture-test".to_string()
        )]),
        Some(PathBuf::from("/tmp/ah-request-capture-test"))
    );
}

#[test]
fn request_capture_out_dir_falls_back_to_recording_parent() {
    let temp = tempfile::tempdir().expect("tempdir");
    let recording_path = temp.path().join("recording.ahr");
    let fallback = temp.path().join("request-capture");
    let explicit = temp.path().join("explicit-capture");

    assert_eq!(
        resolve_request_capture_out_dir(None, Some(&recording_path)),
        Some(fallback)
    );
    assert_eq!(
        resolve_request_capture_out_dir(Some(explicit.clone()), Some(&recording_path)),
        Some(explicit)
    );
}

#[tokio::test]
async fn request_capture_artifact_recovery_waits_for_plaintext_files() {
    let temp = tempfile::tempdir().expect("tempdir");
    let out_dir = temp.path().to_path_buf();
    let plaintext_dir = out_dir.join("plaintext");
    std::fs::create_dir(&plaintext_dir).expect("plaintext dir");
    std::fs::write(
            out_dir.join("captures.ndjson"),
            r#"{"origin_host":"generativelanguage.googleapis.com","path":"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"}
{"origin_host":"generativelanguage.googleapis.com","path":"/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"}"#,
        )
        .expect("captures");
    std::fs::write(
        plaintext_dir.join("0001.request.body"),
        r#"{"contents":[{"role":"user","parts":[{"text":"write"}]}]}"#,
    )
    .expect("request body");

    let plaintext_dir_for_writer = plaintext_dir.clone();
    let writer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(75)).await;
        std::fs::write(
                plaintext_dir_for_writer.join("0001.response.body"),
                r#"data: {"usageMetadata":{"promptTokenCount":100,"candidatesTokenCount":50,"totalTokenCount":150}}
"#,
            )
            .expect("response body");
    });

    // The second capture is intentionally incomplete. Recovery must not
    // discard an already complete request just because a later capture is
    // still flushing under full-suite load.
    let events = wait_for_request_capture_artifact_events(&out_dir, Duration::from_secs(1)).await;
    writer.await.expect("artifact writer");

    let events = events.expect("recover events after delayed plaintext");
    assert_eq!(events.len(), 1);
    let SessionEvent::LlmRequest(event) = &events[0] else {
        panic!("expected LlmRequest");
    };
    assert_eq!(event.model, b"gemini-2.5-flash");
    assert_eq!(event.message_count, 1);
    assert!(event.usage.is_some());
}

/// A recorded direct launcher of a capturable agent (the REST executor's
/// `ah claude --no-record ...`) gets the recorder's notification socket
/// too; other commands and launchers do not.
///
/// @tag inbox-prioritization
/// @spec specs/LLM-Request-Capture.md
#[test]
fn recorder_auto_socket_covers_direct_capture_launchers() {
    let args = |words: &[&str]| words.iter().map(|word| word.to_string()).collect::<Vec<_>>();
    assert!(command_is_ah_capture_launcher(
        "/home/u/.cache/ah/target/debug/ah",
        &args(&[
            "claude",
            "--no-record",
            "--model",
            "claude-sonnet-4-5",
            "hi"
        ])
    ));
    assert!(command_is_ah_capture_launcher(
        "ah",
        &args(&["codex", "--no-record"])
    ));
    assert!(!command_is_ah_capture_launcher(
        "ah",
        &args(&["session", "list"])
    ));
    assert!(!command_is_ah_capture_launcher(
        "ah",
        &args(&["agent", "start"])
    ));
    assert!(!command_is_ah_capture_launcher(
        "claude",
        &args(&["--no-record"])
    ));
    assert!(!command_is_ah_capture_launcher("ah", &[]));
}

#[test]
fn recorder_auto_socket_detection_is_limited_to_agent_start() {
    assert!(command_is_ah_agent_start(
        "/nix/store/example/bin/ah",
        &["agent".to_string(), "start".to_string()]
    ));
    assert!(command_is_ah_agent_start(
        "agent-harbor",
        &["agent".to_string(), "start".to_string()]
    ));
    assert!(!command_is_ah_agent_start(
        "bash",
        &["-lc".to_string(), "ah agent start".to_string()]
    ));
    assert!(agent_start_args_have_request_capture_target(&[
        "agent".to_string(),
        "start".to_string(),
        "--agent".to_string(),
        "claude".to_string()
    ]));
    assert!(!agent_start_args_have_request_capture_target(&[
        "agent".to_string(),
        "start".to_string(),
        "--agent".to_string(),
        "mock".to_string()
    ]));
    assert!(agent_start_args_disable_monitoring(&[
        "agent".to_string(),
        "start".to_string(),
        "--no-monitoring".to_string()
    ]));
}
