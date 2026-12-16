// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Verification test:
//! `test_clock_skew_normalization_preserves_parent_child_causality` (ICSR-AREQ1).
//!
//! Verifies that a multi-host fleet fixture with ±5 s host clock skew
//! normalizes so every child session starts at or after its parent's delegation
//! timestamp while preserving exact `raw_started_at_ms`, `raw_ended_at_ms`,
//! and per-host `clock_skew_ms` audit metadata.

use std::collections::BTreeMap;

use ah_canvas_replay::{
    BuildOptions, CurationConfig, RedactionConfig, SyntheticFleetConfig, assemble_from_ingested,
    collect_spawn_links, generate_synthetic_fleet_sessions, solve_clock_skew,
};

#[test]
fn test_clock_skew_normalization_preserves_parent_child_causality() {
    // 4 hosts with realistic ±5 s clock drift relative to anchor host `fleet-01` (0 ms):
    //   fleet-01:   0 ms  (root manager anchor)
    //   fleet-02: -4800 ms (4.8 s behind -> raw child starts appear BEFORE parent spawn!)
    //   fleet-03: +5100 ms (5.1 s ahead  -> children spawned on fleet-04 may appear before fleet-03!)
    //   fleet-04: -3200 ms (3.2 s behind)
    let cfg = SyntheticFleetConfig {
        seed: 2026_1215,
        session_count: 36,
        host_count: 4,
        campaign_duration_ms: 90_000,
        bursts_per_session: 10,
        inject_host_skew_ms: vec![0, -4_800, 5_100, -3_200],
        include_dead_air_gap: false,
        ..SyntheticFleetConfig::default()
    };

    let (ingested, sidecar) = generate_synthetic_fleet_sessions(&cfg);
    let spawn_links = collect_spawn_links(&ingested);
    assert!(
        !spawn_links.is_empty(),
        "fixture must contain parent->child spawn links"
    );

    // Confirm raw timestamps genuinely violate causality before normalization.
    let by_id_raw: BTreeMap<&str, _> =
        ingested.iter().map(|s| (s.session_id.as_str(), s)).collect();
    let raw_violations = spawn_links
        .iter()
        .filter(|link| {
            by_id_raw[link.child_session_id.as_str()].raw_started_at_ms < link.spawn_raw_ts_ms
        })
        .count();
    assert!(
        raw_violations > 0,
        "test fixture must exhibit raw causal clock-skew violations before normalization"
    );

    // Run solver directly and verify anchor + constraints.
    let sol = solve_clock_skew(&ingested, &spawn_links, &BTreeMap::new()).unwrap();
    assert_eq!(sol.anchor_host, "fleet-01");
    assert_eq!(sol.host_skews_ms["fleet-01"], 0);
    assert!(
        sol.host_skews_ms["fleet-02"] > 0,
        "lagging host fleet-02 should receive a positive skew correction, got {}",
        sol.host_skews_ms["fleet-02"]
    );

    // Assemble full replay bundle and verify every single parent->child link is causally valid!
    let opts = BuildOptions {
        curation: CurationConfig {
            redaction: RedactionConfig::none(),
            ..CurationConfig::default()
        },
        ..BuildOptions::default()
    };
    let assembled = assemble_from_ingested(ingested.clone(), Some(&sidecar), &opts).unwrap();
    let manifest = &assembled.manifest;

    let host_skews: BTreeMap<&str, i64> =
        manifest.hosts.iter().map(|h| (h.id.as_str(), h.clock_skew_ms)).collect();
    assert_eq!(host_skews["fleet-01"], 0);

    let sessions_by_id: BTreeMap<&str, _> =
        manifest.sessions.iter().map(|s| (s.session_id.as_str(), s)).collect();

    // 1. Raw timestamps preserved verbatim and normalized == raw + skew.
    for raw_sess in &ingested {
        let entry = sessions_by_id[raw_sess.session_id.as_str()];
        assert_eq!(entry.raw_started_at_ms, raw_sess.raw_started_at_ms);
        assert_eq!(entry.raw_ended_at_ms, raw_sess.raw_ended_at_ms);
        let skew = host_skews[entry.host.as_str()];
        let expected_start = (entry.raw_started_at_ms as i128 + skew as i128) as u64;
        assert_eq!(entry.started_at_ms, expected_start);
    }

    // 2. Every parent->child delegation timestamp precedes or equals child.started_at_ms.
    for link in &spawn_links {
        let parent = sessions_by_id[link.parent_session_id.as_str()];
        let child = sessions_by_id[link.child_session_id.as_str()];
        let parent_skew = host_skews[parent.host.as_str()];
        let normalized_spawn_ms = (link.spawn_raw_ts_ms as i128 + parent_skew as i128) as u64;
        assert!(
            child.started_at_ms >= normalized_spawn_ms,
            "causality violated for {} ({}) -> {} ({}): child start {} < spawn {}",
            parent.session_id,
            parent.host,
            child.session_id,
            child.host,
            child.started_at_ms,
            normalized_spawn_ms
        );
    }

    // 3. Explicit host skew map takes priority (Tier 1).
    let mut explicit = BTreeMap::new();
    explicit.insert("fleet-01".to_owned(), 0);
    explicit.insert("fleet-02".to_owned(), 4_800);
    explicit.insert("fleet-03".to_owned(), -5_100);
    explicit.insert("fleet-04".to_owned(), 3_200);
    let sol_explicit = solve_clock_skew(&ingested, &spawn_links, &explicit).unwrap();
    assert_eq!(sol_explicit.host_skews_ms, explicit);
}
