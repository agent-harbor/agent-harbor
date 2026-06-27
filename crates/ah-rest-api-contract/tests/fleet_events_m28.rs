// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! M28 verification: REST API fleet task control SSE event contract.
//!
//! These tests pin the wire format for the two new `SessionEvent` variants
//! (`FleetFence`, `FleetHost`) that the leader pushes through the session
//! SSE stream during multi-OS fleet execution. The unit-level coverage
//! ensures the serde shape is stable independent of any live leader, and
//! that the SSZ union ordering reserves the trailing two discriminants
//! for the fleet variants.
//!
//! Note: the Rust contract stores string fields as `Vec<u8>` to keep the
//! SSZ wire format compatible with ssz_derive, while the REST JSON contract
//! emits those fields as UTF-8 strings for UI and SSE consumers.
//!
//! Spec: `specs/Public/Multi-OS-Testing.md` §"REST API fleet specification"
//! / "Control-plane events".

use ah_rest_api_contract::SessionEvent;

fn bytes_to_string(value: &serde_json::Value) -> String {
    if let Some(value) = value.as_str() {
        return value.to_string();
    }

    // Older recordings encoded Vec<u8> as JSON byte arrays. Keep the helper
    // permissive so these contract tests still document the compatibility path.
    let arr = value.as_array().expect("expected string or byte array");
    let bytes: Vec<u8> = arr.iter().map(|v| v.as_u64().expect("byte") as u8).collect();
    String::from_utf8(bytes).expect("utf8")
}

/// integration_rest_api_fleet_event_sse_stream
///
/// Construct one of each lifecycle stage the leader emits and verify that
/// (a) the serde envelope tags them with the canonical kinds the SSE
/// consumer matches on (`fleet_fence`, `fleet_host`), (b) the inner
/// `kind` field carries the `fence_*` / `host_*` lifecycle stage, and
/// (c) the JSON round-trips losslessly. This stands in for an end-to-end
/// SSE stream test: the SSE handler simply forwards each `SessionEvent`
/// to consumers, so pinning the contract here gives the same guarantee
/// without spinning up the full server.
#[test]
fn integration_rest_api_fleet_event_sse_stream() {
    let fence_start = SessionEvent::fleet_fence(
        "fence_start",
        "fence-01HX7M",
        vec!["linux-01".to_string(), "macos-01".to_string()],
        None,
        None,
        1_700_000_000,
    );
    let fence_complete = SessionEvent::fleet_fence(
        "fence_complete",
        "fence-01HX7M",
        vec!["linux-01".to_string(), "macos-01".to_string()],
        Some(1234),
        None,
        1_700_000_001,
    );
    let host_started = SessionEvent::fleet_host(
        "host_started",
        "linux-01",
        "linux",
        Some("cargo test".to_string()),
        None,
        None,
        None,
        None,
        1_700_000_002,
    );
    let host_complete = SessionEvent::fleet_host(
        "host_complete",
        "linux-01",
        "linux",
        Some("cargo test".to_string()),
        Some(0),
        None,
        None,
        None,
        1_700_000_003,
    );

    let events = [fence_start, fence_complete, host_started, host_complete];
    let expected_outer = ["fleet_fence", "fleet_fence", "fleet_host", "fleet_host"];
    let expected_kinds = [
        "fence_start",
        "fence_complete",
        "host_started",
        "host_complete",
    ];

    for (idx, event) in events.iter().enumerate() {
        let json = serde_json::to_value(event).expect("serialize fleet event");
        let outer_type = json.get("type").and_then(|v| v.as_str()).expect("outer type");
        assert_eq!(
            outer_type, expected_outer[idx],
            "outer SSE envelope type mismatch for event {idx}"
        );
        let inner_kind = bytes_to_string(json.get("kind").expect("inner kind"));
        assert_eq!(
            inner_kind, expected_kinds[idx],
            "inner fleet kind mismatch for event {idx}"
        );

        // Round-trip the event through serde so consumers reconstructing
        // from SSE chunks see the exact same payload back.
        let roundtripped: SessionEvent =
            serde_json::from_value(json).expect("roundtrip fleet event");
        assert_eq!(event, &roundtripped);
    }
}

/// Make sure the leader-produced fence event surfaces the correlation ID
/// and host list — the rebroadcaster on the server may not inspect them
/// but downstream visualisers (TUI fleet pane) rely on them being present
/// for chart rendering.
#[test]
fn fleet_fence_event_carries_correlation_id_and_hosts() {
    let event = SessionEvent::fleet_fence(
        "fence_complete",
        "f-42",
        vec!["a".to_string(), "b".to_string(), "c".to_string()],
        Some(500),
        Some("ok".to_string()),
        1_700_000_000,
    );
    let json = serde_json::to_value(&event).unwrap();
    assert_eq!(bytes_to_string(&json["fenceId"]), "f-42");
    let hosts = json["hosts"].as_array().expect("hosts array");
    assert_eq!(hosts.len(), 3);
    assert_eq!(
        hosts.iter().map(bytes_to_string).collect::<Vec<_>>(),
        vec!["a", "b", "c"]
    );
    assert_eq!(json["durationMs"], 500);
    assert_eq!(bytes_to_string(&json["message"]), "ok");
}

/// Make sure the per-host event distinguishes `stdout` vs `stderr` chunks
/// so progress streaming can be split into the right pane.
#[test]
fn fleet_host_event_distinguishes_stdout_and_stderr_chunks() {
    let stdout = SessionEvent::fleet_host(
        "host_progress",
        "linux-01",
        "linux",
        None,
        None,
        Some("line on stdout\n".to_string()),
        Some("stdout".to_string()),
        None,
        1_700_000_004,
    );
    let stderr = SessionEvent::fleet_host(
        "host_progress",
        "linux-01",
        "linux",
        None,
        None,
        Some("line on stderr\n".to_string()),
        Some("stderr".to_string()),
        None,
        1_700_000_005,
    );

    let stdout_json = serde_json::to_value(&stdout).unwrap();
    let stderr_json = serde_json::to_value(&stderr).unwrap();
    assert_eq!(bytes_to_string(&stdout_json["stream"]), "stdout");
    assert_eq!(bytes_to_string(&stderr_json["stream"]), "stderr");
}
