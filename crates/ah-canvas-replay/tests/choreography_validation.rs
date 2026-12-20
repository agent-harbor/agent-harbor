// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

use ah_canvas_replay::{
    ChoreographyError, CurationConfig, SyntheticFleetConfig, VtIndexConfig,
    assemble_synthetic_bundle, parse_choreography_str, serialize_choreography_json,
    validate_choreography,
};

#[test]
fn test_rust_choreography_schema_validation() {
    let assembled = assemble_synthetic_bundle(
        &SyntheticFleetConfig {
            seed: 7,
            session_count: 6,
            campaign_duration_ms: 20_000,
            bursts_per_session: 6,
            ..SyntheticFleetConfig::default()
        },
        VtIndexConfig::default(),
        CurationConfig::default(),
    )
    .expect("assemble synthetic bundle");
    let manifest = &assembled.manifest;
    let first_session = &manifest.sessions[0].session_id;
    let first_milestone = &manifest.milestones[0].id;
    let start_ms = manifest.time_range.start_ms;

    // Valid YAML choreography referencing real manifest session + milestone + time anchor
    let valid_yaml = format!(
        r#"
schema_version: 1
title: "Launch Cut"
duration_s: 10.0
fps: 60
initial_layout: milestone_cluster
ended_mode: tombstone
linger_presentation_s: 2.0
start_replay_ms: {start_ms}
time_warp:
  - at_s: 0.0
    speed: 1.0
    ease: linear
  - at_s: 5.0
    speed: 4.0
    ease: ease_in_out_cubic
  - at_s: 10.0
    speed: 1.0
    ease: ease_in_out_expo
time_anchors:
  - at_s: 5.0
    replay_ms: {}
camera:
  - at_s: 0.0
    target:
      kind: fit_all
      padding: 120
    ease: linear
  - at_s: 4.0
    target:
      kind: fit_milestone
      milestone: "{first_milestone}"
    ease: ease_in_out_cubic
  - at_s: 7.0
    target:
      kind: focus_session
      session_id: "{first_session}"
      zoom: 1.4
    spotlight_dim: 0.25
    ease: ease_in_out_cubic
captions:
  - start_s: 0.5
    end_s: 4.5
    badge: "M0"
    title: "Bootstrap Surge"
    subtitle: "6 sessions online"
hud:
  show_clock: true
  show_speed_badge: true
  show_fleet_counters: true
  show_scrubber: false
"#,
        start_ms + 8_000
    );

    let doc = parse_choreography_str(&valid_yaml, Some("yaml")).expect("parse valid yaml");
    validate_choreography(&doc, Some(manifest)).expect("valid choreography must pass");

    // JSON round-trip stays valid
    let json = serialize_choreography_json(&doc).expect("serialize canonical json");
    let reparsed = parse_choreography_str(&json, Some("json")).expect("parse canonical json");
    validate_choreography(&reparsed, Some(manifest)).expect("reparsed json must pass");

    // Reject unknown session_id when cross-validated against manifest
    let bad_session_json = r#"{
  "schema_version": 1,
  "duration_s": 5.0,
  "time_warp": [{ "at_s": 0.0, "speed": 1.0 }],
  "camera": [{ "at_s": 0.0, "target": { "kind": "focus_session", "session_id": "does-not-exist" } }]
}"#;
    let bad_session = parse_choreography_str(bad_session_json, Some("json")).unwrap();
    let err = validate_choreography(&bad_session, Some(manifest)).unwrap_err();
    assert!(
        matches!(err, ChoreographyError::Validation(_))
            && err.to_string().contains("does-not-exist"),
        "expected unknown session_id diagnostic, got: {err}"
    );

    // Reject non-positive speed
    let bad_speed_yaml = r#"
schema_version: 1
duration_s: 5.0
time_warp:
  - at_s: 0.0
    speed: 0.0
"#;
    let bad_speed = parse_choreography_str(bad_speed_yaml, Some("yaml")).unwrap();
    let err = validate_choreography(&bad_speed, None).unwrap_err();
    assert!(
        err.to_string().contains("$.time_warp[0].speed"),
        "expected non-positive speed diagnostic, got: {err}"
    );

    // Reject non-monotonic anchors
    let bad_anchors_yaml = format!(
        r#"
schema_version: 1
duration_s: 10.0
start_replay_ms: {start_ms}
time_warp:
  - at_s: 0.0
    speed: 1.0
time_anchors:
  - at_s: 2.0
    replay_ms: {}
  - at_s: 5.0
    replay_ms: {}
"#,
        start_ms + 5_000,
        start_ms + 4_000
    );
    let bad_anchors = parse_choreography_str(&bad_anchors_yaml, Some("yaml")).unwrap();
    let err = validate_choreography(&bad_anchors, Some(manifest)).unwrap_err();
    assert!(
        err.to_string().contains("strictly increasing"),
        "expected non-monotonic anchor diagnostic, got: {err}"
    );
}
