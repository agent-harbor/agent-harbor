// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! An absorbed Codex provider overload is counted as a prevented halt, end to
//! end: the real Codex CLI, recorded by `ah agent record`, runs through each
//! proxy path against the scenario LLM mock, the mock answers six
//! `503 server_is_overloaded` before the answer, and the session's AHR file
//! must then hold exactly one `ProxyRateLimitAbsorbed` event, followed by
//! the `ProxyRateLimitAbsorbedReason` that says the held answer was an
//! overload, which the prevented-halts metric counts once, as
//! `proxy.overload` (Session-Analytics M7 D2).
//!
//! This is the "Count it" requirement of `specs/Halt-Discovery.md` §
//! "Provider overload absorption" (HD-AREQ1) and the "Rate-limit absorbed"
//! row of `specs/Prevented-Halts-Metric.md`, proven through every layer:
//! proxy → notification socket → recorder → AHR file → metric. The proxy-side
//! behaviour itself (retries, hold-back, rewrite, hand-off, non-transient
//! classes) is covered by `crates/llm-api-proxy/tests/codex_overload_absorption.rs`.
//!
//! ## Mocks, justified
//!
//! The LLM is the scenario mock (`llm-api-proxy test-server`): a provider
//! overload cannot be produced on demand from a live provider. Codex, both
//! proxy paths, the recorder and the metric are the production code.

#![cfg(unix)]

#[path = "support/capture_ahr.rs"]
mod capture_ahr;
use capture_ahr::*;
#[path = "support/codex_proxy_record.rs"]
mod codex_proxy_record;
use codex_proxy_record::*;

use ah_analytics::{
    AnalyticsStore, Metric, MetricProcessor, PreventedHaltsDerivation, Scope, SessionContext,
    prevented_halts::leaf,
};
use ah_rest_api_contract::types::{ProxyHoldReason, SessionEvent};

/// The key Codex sends; the request-rewriting proxy routes it to the mock.
const SESSION_KEY: &str = "test-key-main_agent";
/// Overloads the mock answers before the turn's answer: one more than Codex
/// survives on its own (`codex_overload_absorption.rs` measures that).
const OVERLOADS: usize = 6;

fn overload_scenario() -> String {
    let overload = r#"
  - llmResponse:
      - error:
          errorType: server_error
          code: server_is_overloaded
          statusCode: 503
          message: "Selected model is at capacity. Please try a different model."
"#;
    let pong = r#"
  - llmResponse:
      - assistant:
          - [0, "pong"]
"#;
    format!(
        "name: \"prevented-halt\"\ntimeline:{}{pong}",
        overload.repeat(OVERLOADS)
    )
}

/// The `ProxyRateLimitAbsorbed` events of an AHR file.
fn absorbed_events(events: &[SessionEvent]) -> Vec<(String, u32)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ProxyRateLimitAbsorbed(event) => Some((
                String::from_utf8_lossy(&event.upstream_request_id).into_owned(),
                event.attempts,
            )),
            _ => None,
        })
        .collect()
}

/// The reasons the `ProxyRateLimitAbsorbedReason` events of an AHR file
/// record, by request id.
fn absorbed_reasons(events: &[SessionEvent]) -> Vec<(String, ProxyHoldReason)> {
    events
        .iter()
        .filter_map(|event| match event {
            SessionEvent::ProxyRateLimitAbsorbedReason(event) => Some((
                String::from_utf8_lossy(&event.upstream_request_id).into_owned(),
                event.reason,
            )),
            _ => None,
        })
        .collect()
}

/// The prevented-halts metric of `events`: the `proxy.overload` leaf and the
/// total. The proxy records that the held `server_is_overloaded` answer was
/// an overload (Session-Analytics M7 D2), so the derivation counts the
/// episode there.
fn prevented_halts(session: &str, events: &[SessionEvent]) -> (u64, u64) {
    let mut processor = MetricProcessor::empty();
    processor.register(Box::new(PreventedHaltsDerivation::new()));
    let mut store = AnalyticsStore::new();
    processor.process(&SessionContext::new(session), events, &mut store);
    let scope = Scope::Session(session.to_string());
    let overload = store.counter(
        &scope,
        &Metric::PreventedHalt,
        &leaf::counter_bucket(leaf::PROXY_OVERLOAD),
    );
    let total = store
        .counters()
        .filter(|counter| counter.scope == scope && counter.metric == Metric::PreventedHalt)
        .map(|counter| counter.value)
        .sum();
    (overload, total)
}

async fn assert_absorbed_overload_counted_as_prevented_halt(path: ProxyPath) {
    let run = record_codex_through_proxy(CodexRecordRun {
        path,
        name: "hd-prevented-halt".to_string(),
        scenario_yaml: overload_scenario(),
        proxy_args: vec![
            "--overload-initial-backoff-ms".to_string(),
            "50".to_string(),
        ],
        prompt: "say pong".to_string(),
        api_key: SESSION_KEY.to_string(),
        work_files: Vec::new(),
    })
    .await;
    let context = &run.context;
    assert!(
        run.output.status.success(),
        "the recorded Codex turn did not complete; {context}"
    );
    // Six overloads absorbed by the proxy, then the answer: Codex sent one
    // request, so the upstream saw seven.
    assert_eq!(
        count_upstream_requests(&run.request_log),
        OVERLOADS + 1,
        "upstream requests; {context}"
    );

    let events = session_events_from_ahr(&run.ahr);
    let absorbed = absorbed_events(&events);
    assert_eq!(
        absorbed.len(),
        1,
        "one ProxyRateLimitAbsorbed event: {absorbed:?}; {context}"
    );
    assert_eq!(
        absorbed[0].1, OVERLOADS as u32,
        "the episode folds every retry; {context}"
    );
    assert_eq!(
        absorbed_reasons(&events),
        vec![(absorbed[0].0.clone(), ProxyHoldReason::Overload)],
        "the hold's reason, for the same request; {context}"
    );
    let (overload, total) = prevented_halts(&run.session_id, &events);
    assert_eq!(
        (overload, total),
        (1, 1),
        "prevented halts (proxy.overload, all leaves); {context}"
    );
    run.cleanup();
}

macro_rules! per_path {
    ($($name:ident => $path:expr),+ $(,)?) => {
        $(
            /// A recorded Codex session whose provider overloads the proxy
            /// absorbed records one prevented halt in its AHR file.
            ///
            /// @tag halt-discovery
            /// @spec specs/Halt-Discovery.md#provider-overload-absorption
            #[tokio::test(flavor = "multi_thread")]
            async fn $name() -> anyhow::Result<()> {
                ci_skip_tracker::skip_if_binary_unavailable!(
                    "codex",
                    "the HD-AREQ1 prevented-halt test records the real Codex CLI"
                );
                assert_absorbed_overload_counted_as_prevented_halt($path).await;
                Ok(())
            }
        )+
    };
}

per_path!(
    absorbed_overload_is_a_prevented_halt_in_the_ahr_rewriting => ProxyPath::Rewriting,
    absorbed_overload_is_a_prevented_halt_in_the_ahr_mitm_http => ProxyPath::MitmHttp,
    absorbed_overload_is_a_prevented_halt_in_the_ahr_mitm_websocket => ProxyPath::MitmWebSocket,
);
