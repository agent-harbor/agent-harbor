// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! SDS9: the HTTP edge every API adapter shares (`ah_history_adapters::http`)
//! and the platform text its errors keep (`ah_history_adapters::error`),
//! seen from outside the crate: a client paced to a platform's rate waits
//! between requests, and a long platform message is cut with a mark.
//!
//! Mock justification: no platform may be reached and no test may wait. The
//! client runs against a loopback `wiremock` server, and its waits go
//! through `RecordingSleeper`, which records them and returns at once.

use std::sync::Arc;
use std::time::Duration;

use ah_history_adapters::error::scrub;
use ah_history_adapters::http::ApiClient;
use ah_history_adapters::{AdapterError, RecordingSleeper, Secret};
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};

/// A client with a minimum interval (a platform's documented rate, as
/// Slack's Tier 3) waits out what is left of the interval before its next
/// request, and does not wait before its first.
#[tokio::test]
async fn a_paced_client_waits_between_requests() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/ping"))
        .respond_with(ResponseTemplate::new(200).set_body_string("{}"))
        .mount(&server)
        .await;
    let sleeper = Arc::new(RecordingSleeper::default());
    // Far longer than two loopback requests take, however loaded the host,
    // so the wait left before the second request is never zero.
    let interval = Duration::from_secs(3_600);
    let api = ApiClient::new(
        "fixture",
        &format!("{}/api", server.uri()),
        Some(Secret::new("fixture-token")),
        sleeper.clone(),
    )
    .expect("client")
    .with_min_interval(interval);
    api.get("ping", &[]).await.expect("first request");
    assert!(sleeper.waits().is_empty(), "{:?}", sleeper.waits());
    api.get("ping", &[]).await.expect("second request");
    let waits = sleeper.waits();
    assert_eq!(waits.len(), 1, "{waits:?}");
    assert!(
        waits[0] > interval - Duration::from_secs(60) && waits[0] <= interval,
        "{waits:?}"
    );
}

/// Platform text an error keeps is bounded, and a cut is marked with `…`,
/// so a reader can tell a cut reason from a whole one; a short reason is
/// kept as it is.
#[test]
fn a_long_platform_reason_is_cut_with_a_mark() {
    let reason = "the heron feeder is closed ".repeat(40);
    let scrubbed = scrub(&reason);
    assert!(scrubbed.ends_with('…'), "{scrubbed}");
    let kept = scrubbed.trim_end_matches('…');
    assert!(!kept.is_empty() && reason.starts_with(kept), "{scrubbed}");
    assert!(scrubbed.chars().count() < reason.chars().count());
    assert_eq!(scrub("invalid_auth"), "invalid_auth");

    match AdapterError::malformed("fixture", &reason) {
        AdapterError::Malformed { detail, .. } => assert_eq!(detail, scrubbed),
        other => panic!("{other}"),
    }
}
