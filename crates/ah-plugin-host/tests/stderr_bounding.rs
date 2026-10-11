// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Bounded stderr and payload-free health diagnostics.

mod support;

use ah_plugin_host::{Knob, OutboundCall, RequestError, RequestOptions, Telemetry};
use serde_json::json;
use support::*;

#[test]
fn stderr_flood_is_drained_and_only_a_bounded_tail_is_kept() {
    run(
        "stderr_flood_is_drained_and_only_a_bounded_tail_is_kept",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("chatty", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "stderr"),
                    policy(&with(FAST, &[(Knob::StderrMaxBytes, 4096)])),
                    vec![spec(&package, "chatty", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &child, &log).await;
            let flood = 16 * 1024 * 1024u64;
            let outcome = host
                .request(
                    &child,
                    OutboundCall::new("flood_stderr", json!({"bytes": flood, "marker": "BEGIN"})),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("{outcome:?}"));
            check!(
                log,
                outcome.is_ok(),
                "a 16 MiB stderr flood never blocks the child: {outcome:?}"
            );
            let tail = stderr_tail_after(&host, &child, flood).await;
            log.line(format!("stats: {:?}", tail.stats));
            check!(
                log,
                tail.bytes.len() == 4096 && tail.stats.retained_bytes == 4096,
                "exactly the bounded tail is kept"
            );
            check!(
                log,
                tail.stats.total_bytes >= flood,
                "every byte was drained"
            );
            check!(
                log,
                tail.stats.discarded_bytes == tail.stats.total_bytes - tail.stats.retained_bytes,
                "discarded accounting"
            );
            check!(
                log,
                tail.bytes.iter().all(|b| *b == b'E'),
                "the tail holds the most recent bytes (the marker aged out)"
            );
            let echo = host
                .request(
                    &child,
                    OutboundCall::new("echo", json!({"value": 1})),
                    RequestOptions::default(),
                )
                .await;
            check!(log, echo.is_ok(), "still serving: {echo:?}");
            host.shutdown().await;
        },
    );
}

#[test]
fn zero_stderr_retention_still_drains() {
    run(
        "zero_stderr_retention_still_drains",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("mute", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "mute"),
                    policy(&with(FAST, &[(Knob::StderrMaxBytes, 0)])),
                    vec![spec(&package, "mute", "shared", &[])],
                ),
                &sink,
            );
            ready(&host, &child, &log).await;
            let outcome = host
                .request(
                    &child,
                    OutboundCall::new("flood_stderr", json!({"bytes": 2 * 1024 * 1024})),
                    RequestOptions::default(),
                )
                .await;
            check!(log, outcome.is_ok(), "{outcome:?}");
            let tail = stderr_tail_after(&host, &child, 2 * 1024 * 1024).await;
            log.line(format!("{:?}", tail.stats));
            check!(
                log,
                tail.bytes.is_empty() && tail.stats.total_bytes >= 2 * 1024 * 1024,
                "nothing retained, everything drained"
            );
            host.shutdown().await;
        },
    );
}

/// Health events carry identities, counters and typed faults only: neither a
/// secret the child printed to stderr nor request/response payload appears in
/// any event, while the bounded tail remains available on demand.
#[test]
fn health_diagnostics_exclude_payloads_secrets_and_stderr() {
    run(
        "health_diagnostics_exclude_payloads_secrets_and_stderr",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("leaky", "shared");
            let mut leaky = spec(&package, "leaky", "shared", &[]);
            leaky.env.insert("PLUGIN_TOKEN".to_owned(), "ENV-SECRET-9f3e".to_owned());
            let host = start(
                plan(
                    owner("daemon-ui", "leaky"),
                    policy(&with(FAST, &[(Knob::MaxCrashes, 1)])),
                    vec![leaky],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            let printed = host
                .request(
                    &child,
                    OutboundCall::new("print_stderr", json!({"text": "STDERR-SECRET-41c2\n"})),
                    RequestOptions::default(),
                )
                .await;
            check!(log, printed.is_ok(), "{printed:?}");
            let remote = host
                .request(
                    &child,
                    OutboundCall::new("unknown-method", json!({"payload": "PAYLOAD-SECRET-77aa"})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                matches!(remote, Err(RequestError::Remote(_))),
                "{remote:?}"
            );
            let crashed = host
                .request(
                    &child,
                    OutboundCall::new("raw", json!({"text": "PROTOCOL-SECRET-0b1d not json\n"})),
                    RequestOptions::default(),
                )
                .await;
            check!(
                log,
                matches!(crashed, Err(RequestError::ChildFailed { .. })),
                "{crashed:?}"
            );
            sink.wait_until(SLOW, "persistent transition", |events| {
                events
                    .iter()
                    .any(|e| matches!(e.kind, ah_plugin_host::HealthEventKind::Transition(_)))
            })
            .await;
            check!(
                log,
                sink.telemetry(&child)
                    .iter()
                    .any(|(_, g, t)| *g == generation && matches!(t, Telemetry::Exited(_))),
                "exit recorded"
            );
            let events = sink.events();
            let rendered = format!(
                "{}\n{:?}",
                serde_json::to_string(&events).expect("serialize events"),
                events
            );
            for secret in [
                "STDERR-SECRET-41c2",
                "PAYLOAD-SECRET-77aa",
                "PROTOCOL-SECRET-0b1d",
                "ENV-SECRET-9f3e",
            ] {
                check!(
                    log,
                    !rendered.contains(secret),
                    "{secret} leaked into health events"
                );
            }
            let plan_debug = format!("{:?}", host.plan());
            log.line(format!("plan debug: {plan_debug}"));
            check!(
                log,
                !plan_debug.contains("ENV-SECRET-9f3e"),
                "plan Debug output omits environment values"
            );
            check!(
                log,
                plan_debug.contains("PLUGIN_TOKEN")
                    && plan_debug.contains("leaky")
                    && plan_debug.contains("fixture.echo")
                    && plan_debug.contains(&host.plan().digest().to_hex())
                    && plan_debug.contains("\"queue-capacity\": 64"),
                "plan Debug output still names the child, env keys, grants, digest and policy"
            );
            // The answer can overtake the stderr bytes printed just before it.
            let deadline = tokio::time::Instant::now() + SLOW;
            let tail = loop {
                let tail = host.stderr_tail(&child).expect("tail");
                if String::from_utf8_lossy(&tail.bytes).contains("STDERR-SECRET-41c2")
                    || tokio::time::Instant::now() >= deadline
                {
                    break tail;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            };
            check!(
                log,
                String::from_utf8_lossy(&tail.bytes).contains("STDERR-SECRET-41c2"),
                "the bounded tail is still available to the owner on demand"
            );
            host.shutdown().await;
        },
    );
}
