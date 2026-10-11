// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Resource enforcement: the OS memory ceiling and the negotiated in-flight
//! concurrency.

mod support;

use std::sync::Arc;
use std::time::{Duration, Instant};

use ah_plugin_host::{
    Knob, MemoryEnforcement, OutboundCall, RequestError, RequestOptions, memory_enforcement,
};
use serde_json::json;
use support::*;

/// With a 64 MiB ceiling a 256 MiB allocation fails inside the child (the
/// Windows Job / Linux `RLIMIT_DATA` refuses it), the generation ends as a
/// crash, and the replacement still serves an allocation under the ceiling.
/// macOS has no kernel mechanism; there the host must say so.
#[test]
fn memory_ceiling_is_enforced_by_the_os() {
    run(
        "memory_ceiling_is_enforced_by_the_os",
        TEST_BUDGET,
        |log| async move {
            let enforcement = memory_enforcement();
            log.line(format!("memory enforcement: {enforcement:?}"));
            check!(
                log,
                enforcement
                    == if cfg!(windows) {
                        MemoryEnforcement::JobCommittedMemory
                    } else if cfg!(target_os = "linux") {
                        MemoryEnforcement::PerProcessDataLimit
                    } else {
                        MemoryEnforcement::NotEnforced
                    },
                "the reported mechanism matches the platform"
            );
            let package = package();
            let sink = RecordingSink::new(&log);
            let child = key("hungry", "shared");
            let host = start(
                plan(
                    owner("daemon-ui", "memory"),
                    policy(&with(FAST, &[(Knob::MemoryMaxBytes, 64 * 1024 * 1024)])),
                    vec![spec(&package, "hungry", "shared", &[])],
                ),
                &sink,
            );
            let generation = ready(&host, &child, &log).await;
            let small = host
                .request(
                    &child,
                    OutboundCall::new("alloc", json!({"mib": 8})),
                    RequestOptions::default(),
                )
                .await;
            check!(log, small.is_ok(), "8 MiB fits under 64 MiB: {small:?}");
            let big = host
                .request(
                    &child,
                    OutboundCall::new("alloc", json!({"mib": 256})),
                    RequestOptions::default(),
                )
                .await;
            log.line(format!("256 MiB allocation: {big:?}"));
            if enforcement == MemoryEnforcement::NotEnforced {
                check!(
                    log,
                    big.is_ok(),
                    "without enforcement the allocation succeeds: {big:?}"
                );
            } else {
                check!(
                    log,
                    matches!(big, Err(RequestError::ChildFailed { generation: g, .. }) if g == generation),
                    "the ceiling stops the allocation and ends the generation: {big:?}"
                );
                ready_after(&host, &child, generation, &log).await;
                let again = host
                    .request(
                        &child,
                        OutboundCall::new("alloc", json!({"mib": 8})),
                        RequestOptions::default(),
                    )
                    .await;
                check!(
                    log,
                    again.is_ok(),
                    "the replacement runs under the same ceiling: {again:?}"
                );
            }
            host.shutdown().await;
        },
    );
}

/// The child's declared concurrency narrows the plan's `max-in-flight` and is
/// never exceeded; a child cannot widen it. Measured by the child itself (the
/// fixture's count of requests it holds unanswered at once), not by wall-clock
/// time.
#[test]
fn negotiated_concurrency_narrows_but_never_widens() {
    run(
        "negotiated_concurrency_narrows_but_never_widens",
        TEST_BUDGET,
        |log| async move {
            let package = package();
            let sink = RecordingSink::new(&log);
            let narrow = key("narrow", "shared");
            let wide = key("wide", "shared");
            let host = Arc::new(start(
                plan(
                    owner("daemon-ui", "concurrency"),
                    policy(&with(FAST, &[(Knob::MaxInFlight, 4)])),
                    vec![
                        spec(
                            &package,
                            "narrow",
                            "shared",
                            &["--max-in-flight".to_owned(), "1".to_owned()],
                        ),
                        spec(
                            &package,
                            "wide",
                            "shared",
                            &["--max-in-flight".to_owned(), "64".to_owned()],
                        ),
                    ],
                ),
                &sink,
            ));
            ready(&host, &narrow, &log).await;
            ready(&host, &wide, &log).await;
            check!(
                log,
                host.status(&narrow).expect("narrow").max_in_flight == Some(1),
                "declared 1 narrows 4"
            );
            check!(
                log,
                host.status(&wide).expect("wide").max_in_flight == Some(4),
                "declared 64 cannot widen 4"
            );
            // More requests than either limit, each long enough that the
            // child would hold them all at once if the host let it.
            for (child, requests) in [(narrow.clone(), 3), (wide.clone(), 6)] {
                let started = Instant::now();
                let mut tasks = Vec::new();
                for index in 0..requests {
                    let host = host.clone();
                    let child = child.clone();
                    tasks.push(tokio::spawn(async move {
                        host.request(
                            &child,
                            OutboundCall::new("sleep", json!({"ms": 1500, "value": index})),
                            within(SLOW),
                        )
                        .await
                    }));
                }
                for task in tasks {
                    let outcome = task.await.expect("join");
                    check!(log, outcome.is_ok(), "{outcome:?}");
                }
                let elapsed = started.elapsed();
                let stats = fixture_stats(&host, &child).await;
                log.line(format!(
                    "{child}: {requests} requests took {elapsed:?}; {stats}"
                ));
                let max = stats["max_outstanding"].as_i64().expect("max_outstanding");
                if child == narrow {
                    check!(log, max == 1, "{child} held one request at a time: {stats}");
                    // A lower bound, safe under load: serialized 1.5 s sleeps.
                    check!(
                        log,
                        elapsed >= Duration::from_millis(3 * 1500),
                        "{child} serialized as negotiated: {elapsed:?}"
                    );
                } else {
                    check!(
                        log,
                        (2..=4).contains(&max),
                        "{child} ran requests concurrently but never more than 4: {stats}"
                    );
                }
            }
            host.shutdown().await;
        },
    );
}
