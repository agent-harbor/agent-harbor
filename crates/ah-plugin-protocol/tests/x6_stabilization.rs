// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! X6 — Stabilize v1 Contracts. The three verification tests, plus the check
//! that each recorded minor is additive over the ones before it: 1.1 (the
//! `slot/upsert` method) over the 1.0 freeze, 1.2 (the 2026-11-11 additions'
//! `span` and plugin options, PMON-M2) over 1.1 and 1.0, 1.3 (the
//! 2026-11-22 `sessions.read` capability, PMON-M3) over 1.2, 1.1 and 1.0, 1.4
//! (the 2026-11-23 per-viewer status row content), 1.5 (the 2026-11-25
//! intents layer), 1.6 (the 2026-11-22 core providers: `service/invoke` to
//! the core's `forge.provider`, PMON-M4), 1.7 (the `repositories.read`
//! capability, RSF-M3) and 1.8 (its prefixes, comparisons and change notices,
//! RSF-M4) over every one before them:
//!
//! - the v1 protocol/extension-point/service contracts are versioned, frozen,
//!   and carry a documented back-compat guarantee;
//! - the conformance harness flags a breaking contract change between two
//!   protocol versions while leaving an additive change unflagged;
//! - marketplace install enforces protocol/interface version compatibility and
//!   records the plugin's requested capability grants.

use ah_plugin_protocol::capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, ScopeKind, TenantId,
};
use ah_plugin_protocol::conformance::{
    self, BreakKind, CONTRACT_MAJOR, CONTRACT_MINOR, Compatibility, FROZEN_EXTENSION_POINTS,
    FROZEN_SERVICE_INTERFACES, FrozenBaseline, MockHost, MockPlugin, V1_BACKCOMPAT_GUARANTEE,
    check_compatibility, compute_baseline, recorded_baseline, run_conformance,
};
use ah_plugin_protocol::marketplace::{
    HostContract, InstallError, commit_install, disable, plan_install,
};
use ah_plugin_protocol::messages::{PROTOCOL_MAJOR, PROTOCOL_MINOR};
use ah_plugin_protocol::schema;
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

// ===========================================================================
// 1. v1 contracts are versioned, frozen, and carry a documented guarantee.
// ===========================================================================

#[test]
fn test_v1_contracts_frozen_and_documented() {
    // --- Versioned: the frozen v1 version constants exist and agree everywhere.
    assert_eq!(PROTOCOL_MAJOR, 1, "protocol frozen at major 1");
    // Minor 1: the `slot/upsert` method and the manifest's slot `location`,
    // an additive minor re-frozen deliberately (`tests/slot_upsert.rs`).
    // Minor 2: the optional `span` placement hint (`tests/panel_span.rs`) and
    // plugin options (the manifest's `options` and `plugin/options`,
    // `tests/plugin_options.rs`), re-frozen additive over the recorded 1.1 and
    // 1.0 contracts (below).
    // Minor 3: the `sessions.read` capability's `sessions/query` /
    // `sessions/result` pair (`tests/sessions_read.rs`), re-frozen additive
    // over the recorded 1.2, 1.1 and 1.0 contracts (below).
    // Minor 4: `session` and `view` on `contribution/open` and `viewer` on
    // `contribution/close`, a status row widget's viewer, re-frozen additive
    // over every recorded minor (below).
    // Minor 5: the intents layer, the `intent/run` / `intent/result` pair
    // (`tests/intent_run.rs`) and the `intent` slot action, re-frozen
    // additive over every recorded minor (below).
    // Minor 6: the core providers (`service/invoke` Host->Core with `plugin`
    // and `provider`, `service/result` with `plugin` and `code`,
    // `tests/core_providers.rs`), re-frozen additive over the recorded 1.5,
    // 1.4, 1.3, 1.2, 1.1 and 1.0 contracts (below).
    // Minor 7: the `repositories.read` capability's `repositories/query` /
    // `repositories/result` pair (`tests/repositories_read.rs`), re-frozen
    // additive over every recorded minor (below).
    // Minor 8: its `branchPrefix`, `repositories/compare` /
    // `repositories/compare-result` and `repositories/changed`, re-frozen
    // additive over every recorded minor (below).
    assert_eq!(PROTOCOL_MINOR, 8, "protocol frozen at minor 8");
    assert_eq!(CONTRACT_MAJOR, PROTOCOL_MAJOR);
    assert_eq!(CONTRACT_MINOR, PROTOCOL_MINOR);

    // The four extension-point contracts are frozen.
    assert_eq!(
        FROZEN_EXTENSION_POINTS,
        &["panel", "inbox-item", "activity-feed", "slot"]
    );
    // The promoted service interfaces are frozen at major 1.
    assert_eq!(
        FROZEN_SERVICE_INTERFACES,
        &[("forge.provider", 1u32), ("ci.provider", 1u32)]
    );

    // --- Frozen: a machine-checkable freeze. The recorded v1 baseline (pinned
    // SHA-256 fingerprints of the schema + every golden packet) must match what
    // the current tree produces. Any edit to the wire contract changes a hash and
    // trips this — freezing v1 means the surface cannot drift silently.
    let recorded = recorded_baseline();
    let current = compute_baseline();
    assert_eq!(
        recorded, current,
        "v1 contract surface drifted from the recorded baseline; if this change is \
         intended and back-compatible it still requires a deliberate re-freeze \
         (BLESS_GOLDENS=1) and a review"
    );
    assert_eq!(recorded.protocol, "1.8");
    assert_eq!(recorded.extension_points.len(), 4);
    assert_eq!(recorded.schema_sha256.len(), 64);
    assert!(
        !recorded.goldens.is_empty(),
        "the frozen golden set is non-empty"
    );

    // The recorded fingerprint really pins the live schema bytes.
    assert_eq!(
        recorded.schema_sha256,
        conformance::sha256_hex(schema::SCHEMA_JSON.as_bytes())
    );

    // --- Documented: the back-compat guarantee is embedded in code AND written
    // in the public spec, so the two cannot drift.
    assert!(V1_BACKCOMPAT_GUARANTEE.contains("major version 1"));
    assert!(V1_BACKCOMPAT_GUARANTEE.contains("additive"));

    let spec = std::fs::read_to_string(spec_path()).expect("read Plugin-Framework.md");
    assert!(
        spec.contains("V1 Contract Freeze"),
        "the spec must document the v1 freeze section"
    );
    assert!(
        spec.contains("backward compatibility") || spec.contains("back-compat"),
        "the spec must document the back-compatibility guarantee"
    );

    // The frozen contract is self-consistent: the frozen goldens all conform to
    // the frozen schema via the published host mock.
    let report = run_conformance(&MockPlugin::conformant_v1(), &MockHost::at_v1());
    assert!(
        report.passed(),
        "frozen goldens conform: {:?}",
        report.failures
    );
}

fn spec_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../specs/Plugin-Framework.md")
}

fn v1_baseline_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1-baseline")
}

// ===========================================================================
// 1b. Each recorded minor is additive over the one before it.
// ===========================================================================

/// One frozen minor, recorded beside the current baseline: its fingerprint
/// file (`contract-v1.<minor>.json`, the baseline as it was frozen before the
/// next re-freeze) and its schema text (`plugin-protocol-1.<minor>.schema.json`).
/// The schema copy is checked against the fingerprint's `schema_sha256`, so it
/// is the schema that was frozen and not a hand-made one.
fn recorded_minor(minor: u32) -> (FrozenBaseline, serde_json::Value) {
    let dir = v1_baseline_dir();
    let frozen: FrozenBaseline = serde_json::from_str(
        &std::fs::read_to_string(dir.join(format!("contract-v1.{minor}.json")))
            .unwrap_or_else(|e| panic!("read the 1.{minor} baseline: {e}")),
    )
    .unwrap_or_else(|e| panic!("parse the 1.{minor} baseline: {e}"));
    assert_eq!(frozen.protocol, format!("1.{minor}"));
    let text = std::fs::read_to_string(dir.join(format!("plugin-protocol-1.{minor}.schema.json")))
        .unwrap_or_else(|e| panic!("read the 1.{minor} schema: {e}"));
    assert_eq!(
        conformance::sha256_hex(text.as_bytes()),
        frozen.schema_sha256,
        "the kept 1.{minor} schema is the one the 1.{minor} baseline pinned"
    );
    (
        frozen,
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("parse the 1.{minor} schema: {e}")),
    )
}

/// The current tree's goldens that a frozen minor recorded.
fn goldens_of(
    frozen: &FrozenBaseline,
    all: &BTreeMap<String, serde_json::Value>,
) -> BTreeMap<String, serde_json::Value> {
    all.iter()
        .filter(|(name, _)| frozen.goldens.contains_key(*name))
        .map(|(name, packet)| (name.clone(), packet.clone()))
        .collect()
}

/// The chain 1.0 → 1.1 (`slot/upsert`, the slot `location`) → 1.2 (`span` and
/// plugin options, PMON-M2) is additive at every step: the kit's checker
/// classifies the recorded 1.1 against the recorded 1.0, and the recorded 1.2
/// against the recorded 1.1 and the recorded 1.0; every golden either earlier
/// minor froze is still in the tree, byte for byte; and the 1.2 goldens are
/// the `span` and options ones, accepted by a host of the current minor, of
/// 1.2, of 1.1 and of 1.0. (Until 1.3 was frozen this checked the current
/// contract as 1.2; since then 1.2 is a recorded minor like the others, and
/// [`test_minor_1_3_is_additive_over_the_1_2_1_1_and_1_0_freezes`] checks the
/// current contract.)
#[test]
fn test_minor_1_2_is_additive_over_the_1_1_and_1_0_freezes() {
    let (frozen_1_0, schema_1_0) = recorded_minor(0);
    let (frozen_1_1, schema_1_1) = recorded_minor(1);
    let (current, current_schema) = recorded_minor(2);
    assert_eq!(current.protocol, "1.2");

    // A minor adds packets, it never edits a frozen one: every 1.0 golden is
    // recorded unchanged in 1.1, and every 1.0 and 1.1 golden is still in the
    // tree with the hash it was frozen with.
    for (name, hash) in &frozen_1_0.goldens {
        assert_eq!(
            frozen_1_1.goldens.get(name),
            Some(hash),
            "1.1 edited or dropped the frozen 1.0 golden `{name}`"
        );
    }
    for (minor, frozen) in [(0, &frozen_1_0), (1, &frozen_1_1)] {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen 1.{minor} golden `{name}` changed or disappeared"
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "1.{minor} interfaces"
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "1.{minor} extension points"
        );
    }
    let all_goldens = goldens_of(&current, &conformance::load_goldens());
    let goldens_1_0 = goldens_of(&frozen_1_0, &all_goldens);
    let goldens_1_1 = goldens_of(&frozen_1_1, &all_goldens);

    // The kit classifies each step as additive.
    for (step, baseline_schema, baseline_goldens, candidate) in [
        ("1.1 over 1.0", &schema_1_0, &goldens_1_0, &schema_1_1),
        ("1.2 over 1.1", &schema_1_1, &goldens_1_1, &current_schema),
        ("1.2 over 1.0", &schema_1_0, &goldens_1_0, &current_schema),
    ] {
        let verdict = check_compatibility(baseline_schema, baseline_goldens, candidate);
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol {step} must be additive: {:?}",
            verdict.changes()
        );
    }

    // The 1.2 goldens are exactly the `span` and options ones: each `span` one
    // carries span "row", the `hello` one declares options in its manifest and
    // the `plugin/options` one carries values.
    let new_goldens: Vec<(String, serde_json::Value)> = all_goldens
        .into_iter()
        .filter(|(name, _)| !frozen_1_1.goldens.contains_key(name))
        .collect();
    let new_names: Vec<&str> = new_goldens.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        new_names,
        [
            "hello_options",
            "panel_web_frame_span",
            "panels_register_span",
            "plugin_options"
        ],
        "the 1.2 goldens"
    );
    for (name, packet) in &new_goldens {
        match name.as_str() {
            "panel_web_frame_span" => assert_eq!(packet["params"]["span"], "row"),
            "panels_register_span" => assert_eq!(packet["params"]["panel"]["span"], "row"),
            "hello_options" => {
                let options = packet["params"]["plugins"][0]["options"]
                    .as_array()
                    .expect("the manifest declares options");
                assert!(!options.is_empty(), "golden `{name}` declares options");
            }
            "plugin_options" => {
                assert_eq!(packet["method"], "plugin/options");
                assert!(packet["params"]["options"].is_object());
            }
            other => panic!("unexpected 1.2 golden `{other}`"),
        }
    }

    // A 1.2 host accepts them, and so do a 1.1 and a 1.0 host: to those `span`
    // and the manifest's `options` are unknown fields, preserved and ignored
    // (one grid cell, no options), and `plugin/options` an unknown method,
    // never a rejection.
    let plugin = MockPlugin::from_packets(new_goldens);
    let at_current = run_conformance(&plugin, &MockHost::at_v1());
    assert!(
        at_current.passed(),
        "a current host: {:?}",
        at_current.failures
    );
    let at_1_2 = run_conformance(&plugin, &MockHost::from_schema(&current_schema));
    assert!(at_1_2.passed(), "a 1.2 host: {:?}", at_1_2.failures);
    let at_1_1 = run_conformance(&plugin, &MockHost::from_schema(&schema_1_1));
    assert!(at_1_1.passed(), "a 1.1 host: {:?}", at_1_1.failures);
    let at_1_0 = run_conformance(&plugin, &MockHost::from_schema(&schema_1_0));
    assert!(at_1_0.passed(), "a 1.0 host: {:?}", at_1_0.failures);

    // An unknown span value is not a schema error either (ignored, never
    // rejected), while the frame's own required fields still are.
    let host = MockHost::from_schema(&current_schema);
    for span in [json!("column"), json!(2), json!(null), json!({ "cols": 2 })] {
        let frame = json!({
            "method": "panel/web/frame",
            "params": { "contributionId": "p:panel", "html": "<div></div>", "span": span }
        });
        assert!(host.accepts(&frame).is_ok(), "span {span} must be accepted");
    }
    let no_html = json!({
        "method": "panel/web/frame",
        "params": { "contributionId": "p:panel", "span": "row" }
    });
    assert!(host.accepts(&no_html).is_err(), "html stays required");

    // A 1.2 host enforces the new message's own shape, while an option of a
    // type this minor does not know is not a schema error (install-time
    // validation, not the wire schema, refuses it).
    let no_tenant = json!({
        "method": "plugin/options",
        "params": { "plugin": "p", "options": {} }
    });
    assert!(host.accepts(&no_tenant).is_err(), "tenant is required");
    let future_type = json!({
        "method": "hello",
        "params": { "protocol": "1.2", "plugins": [
            { "id": "p", "version": "1", "options": [{ "key": "k", "type": "color" }] }
        ] }
    });
    assert!(host.accepts(&future_type).is_ok(), "an unknown option type");
}

/// The 2026-11-22 minor, 1.3 (`sessions.read`, PMON-M3), is additive over
/// every minor recorded before it: the kit classifies the recorded 1.3
/// contract against the recorded 1.2, 1.1 and 1.0; every golden those froze is
/// still in the tree, byte for byte; the 1.3 goldens are exactly the
/// `sessions/query` and `sessions/result` ones; a 1.3 host accepts them and
/// enforces their shape, and a 1.2, 1.1 and 1.0 host accept them as unknown
/// methods (a core of an older minor drops the query, and the host answers the
/// plugin itself). (Until 1.4 was frozen this checked the current contract as
/// 1.3; since then 1.3 is a recorded minor like the others,
/// [`test_minor_1_4_is_additive_over_every_recorded_minor`] checks the recorded
/// 1.4, [`test_minor_1_5_is_additive_over_every_recorded_minor`] the recorded
/// 1.5 and [`test_minor_1_6_is_additive_over_every_recorded_minor`] the current
/// contract.)
#[test]
fn test_minor_1_3_is_additive_over_the_1_2_1_1_and_1_0_freezes() {
    let (frozen_1_0, schema_1_0) = recorded_minor(0);
    let (frozen_1_1, schema_1_1) = recorded_minor(1);
    let (frozen_1_2, schema_1_2) = recorded_minor(2);
    let (current, current_schema) = recorded_minor(3);
    assert_eq!(current.protocol, "1.3");

    // Each recorded minor kept every golden of the one before it, and every
    // recorded golden is still in the tree with its frozen hash.
    for (older, newer) in [(&frozen_1_0, &frozen_1_1), (&frozen_1_1, &frozen_1_2)] {
        for (name, hash) in &older.goldens {
            assert_eq!(
                newer.goldens.get(name),
                Some(hash),
                "{} edited or dropped the frozen {} golden `{name}`",
                newer.protocol,
                older.protocol
            );
        }
    }
    for frozen in [&frozen_1_0, &frozen_1_1, &frozen_1_2] {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen {} golden `{name}` changed or disappeared",
                frozen.protocol
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "{} interfaces",
            frozen.protocol
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "{} extension points",
            frozen.protocol
        );
    }
    let all_goldens = goldens_of(&current, &conformance::load_goldens());
    for (step, frozen, baseline_schema) in [
        ("1.3 over 1.2", &frozen_1_2, &schema_1_2),
        ("1.3 over 1.1", &frozen_1_1, &schema_1_1),
        ("1.3 over 1.0", &frozen_1_0, &schema_1_0),
    ] {
        let verdict = check_compatibility(
            baseline_schema,
            &goldens_of(frozen, &all_goldens),
            &current_schema,
        );
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol {step} must be additive: {:?}",
            verdict.changes()
        );
    }

    // The 1.3 goldens: the query, an answer and a refusal.
    let new_goldens: Vec<(String, serde_json::Value)> = all_goldens
        .into_iter()
        .filter(|(name, _)| !frozen_1_2.goldens.contains_key(name))
        .collect();
    let new_names: Vec<&str> = new_goldens.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        new_names,
        [
            "sessions_query",
            "sessions_result",
            "sessions_result_refused"
        ],
        "the 1.3 goldens"
    );
    for (name, packet) in &new_goldens {
        match name.as_str() {
            "sessions_query" => {
                assert_eq!(packet["method"], "sessions/query");
                assert!(packet["params"]["requestId"].is_string());
            }
            "sessions_result" => {
                assert_eq!(packet["method"], "sessions/result");
                assert!(!packet["params"]["sessions"].as_array().unwrap().is_empty());
                assert!(packet["params"]["error"].is_null());
            }
            "sessions_result_refused" => {
                assert_eq!(packet["method"], "sessions/result");
                assert_eq!(packet["params"]["error"]["code"], "not-granted");
                assert!(packet["params"]["sessions"].is_null());
            }
            other => panic!("unexpected 1.3 golden `{other}`"),
        }
    }
    let plugin = MockPlugin::from_packets(new_goldens);
    for (minor, host) in [
        ("current", MockHost::at_v1()),
        ("1.3", MockHost::from_schema(&current_schema)),
        ("1.2", MockHost::from_schema(&schema_1_2)),
        ("1.1", MockHost::from_schema(&schema_1_1)),
        ("1.0", MockHost::from_schema(&schema_1_0)),
    ] {
        let report = run_conformance(&plugin, &host);
        assert!(report.passed(), "a {minor} host: {:?}", report.failures);
    }

    // A 1.3 host enforces the new messages' own shape; an error code this
    // minor does not know is not a schema error (a reader treats it as
    // `failed`).
    let host = MockHost::from_schema(&current_schema);
    let no_request_id = json!({
        "method": "sessions/query",
        "params": { "plugin": "p", "status": "running" }
    });
    assert!(
        host.accepts(&no_request_id).is_err(),
        "requestId is required"
    );
    let untyped_flag = json!({
        "method": "sessions/result",
        "params": { "requestId": "r", "plugin": "p", "sessions": [
            { "id": "s", "status": "running", "awaitingInput": "yes", "updatedAt": "2026-11-22T00:00:00Z" }
        ] }
    });
    assert!(
        host.accepts(&untyped_flag).is_err(),
        "awaitingInput is a boolean"
    );
    let codeless = json!({
        "method": "sessions/result",
        "params": { "requestId": "r", "plugin": "p", "error": { "message": "no" } }
    });
    assert!(host.accepts(&codeless).is_err(), "an error names its code");
    let future_code = json!({
        "method": "sessions/result",
        "params": { "requestId": "r", "plugin": "p", "error": { "code": "rate-limited", "message": "later" } }
    });
    assert!(host.accepts(&future_code).is_ok(), "an unknown error code");
    // Not vacuous: a 1.2 host does not check the new method's shape at all.
    assert!(
        MockHost::from_schema(&schema_1_2).accepts(&no_request_id).is_ok(),
        "a 1.2 host treats sessions/query as an unknown method"
    );
}

/// The 2026-11-23 minor, 1.4 (per-viewer status row content,
/// `specs/Plugin-Framework.md` § Per-viewer slot content), is additive over
/// every minor recorded before it: the kit classifies the recorded 1.4
/// contract against the recorded 1.3, 1.2, 1.1 and 1.0; every golden those froze is still in the
/// tree, byte for byte; the 1.4 goldens are exactly a widget's open with its
/// viewer, session and view, its close for that viewer, and an upsert
/// addressed to that viewer; a 1.4 host accepts them and enforces the view's
/// names, and every older host accepts them (to it `session` and `view` are
/// unknown fields, which it keeps). (Until 1.5 was frozen this checked the
/// current contract as 1.4; since then 1.4 is a recorded minor, and
/// [`test_minor_1_6_is_additive_over_every_recorded_minor`] checks the current
/// contract.)
#[test]
fn test_minor_1_4_is_additive_over_every_recorded_minor() {
    let recorded: Vec<(FrozenBaseline, serde_json::Value)> = (0..=3).map(recorded_minor).collect();
    let (current, current_schema) = recorded_minor(4);
    assert_eq!(current.protocol, "1.4");

    // The recorded 1.3 kept every golden of 1.2, and every recorded golden
    // is still in the tree with its frozen hash.
    for (name, hash) in &recorded[2].0.goldens {
        assert_eq!(
            recorded[3].0.goldens.get(name),
            Some(hash),
            "1.3 edited or dropped the frozen 1.2 golden `{name}`"
        );
    }
    for (frozen, _) in &recorded {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen {} golden `{name}` changed or disappeared",
                frozen.protocol
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "{} interfaces",
            frozen.protocol
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "{} extension points",
            frozen.protocol
        );
    }
    let all_goldens = goldens_of(&current, &conformance::load_goldens());
    for (frozen, schema) in &recorded {
        let verdict =
            check_compatibility(schema, &goldens_of(frozen, &all_goldens), &current_schema);
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol 1.4 over {} must be additive: {:?}",
            frozen.protocol,
            verdict.changes()
        );
    }

    // The 1.4 goldens: the open, the close and the addressed upsert, all of
    // one widget and one viewer.
    let new_goldens: Vec<(String, serde_json::Value)> = all_goldens
        .into_iter()
        .filter(|(name, _)| {
            current.goldens.contains_key(name) && !recorded[3].0.goldens.contains_key(name)
        })
        .collect();
    let new_names: Vec<&str> = new_goldens.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        new_names,
        [
            "contribution_close_viewer",
            "contribution_open_slot",
            "slot_upsert_viewer"
        ],
        "the 1.4 goldens"
    );
    let viewer = &new_goldens[0].1["params"]["viewer"];
    assert!(viewer.is_string());
    for (name, packet) in &new_goldens {
        assert_eq!(packet["params"]["contributionId"], "ci-status:ci", "{name}");
        assert_eq!(&packet["params"]["viewer"], viewer, "{name}");
        match name.as_str() {
            "contribution_open_slot" => {
                assert_eq!(packet["method"], "contribution/open");
                assert!(packet["params"]["session"].is_string());
                assert_eq!(packet["params"]["view"], "native-live");
            }
            "contribution_close_viewer" => assert_eq!(packet["method"], "contribution/close"),
            "slot_upsert_viewer" => assert_eq!(packet["method"], "slot/upsert"),
            other => panic!("unexpected 1.4 golden `{other}`"),
        }
    }
    let plugin = MockPlugin::from_packets(new_goldens.clone());
    for (minor, host) in [
        ("current", MockHost::at_v1()),
        ("1.4", MockHost::from_schema(&current_schema)),
    ] {
        let report = run_conformance(&plugin, &host);
        assert!(report.passed(), "a {minor} host: {:?}", report.failures);
    }
    for (frozen, schema) in &recorded {
        let report = run_conformance(&plugin, &MockHost::from_schema(schema));
        assert!(
            report.passed(),
            "a {} host: {:?}",
            frozen.protocol,
            report.failures
        );
    }

    // A 1.4 host enforces the view's names and the fields' types; an older
    // host does not know them (not vacuous).
    let open = &new_goldens[1].1;
    let mut unknown_view = open.clone();
    unknown_view["params"]["view"] = json!("sideways");
    let mut numeric_session = open.clone();
    numeric_session["params"]["session"] = json!(42);
    let mut numeric_viewer = new_goldens[0].1.clone();
    numeric_viewer["params"]["viewer"] = json!(7);
    let host = MockHost::from_schema(&current_schema);
    assert!(
        host.accepts(&unknown_view).is_err(),
        "view is one of three names"
    );
    assert!(
        host.accepts(&numeric_session).is_err(),
        "session is a string"
    );
    assert!(
        host.accepts(&numeric_viewer).is_err(),
        "a close's viewer is a string"
    );
    let host_1_3 = MockHost::from_schema(&recorded[3].1);
    assert!(
        host_1_3.accepts(&unknown_view).is_ok() && host_1_3.accepts(&numeric_session).is_ok(),
        "a 1.3 host keeps session and view as unknown fields"
    );
}

/// The 2026-11-25 minor, 1.5 (the intents layer, `specs/Intents.md` §
/// Capabilities and § A status row widget's `intent` action), is additive
/// over every minor recorded before it: the kit classifies the recorded 1.5
/// contract against the recorded 1.4 to 1.0; every golden those froze is still in the tree,
/// byte for byte; the 1.5 goldens are exactly an `intent/run`, its two kinds
/// of `intent/result` and an upsert whose action is an intent. A 1.5 host
/// accepts them and enforces their shape. An older host accepts the request
/// and the result as unknown methods (a core of an older minor drops the
/// request, and the host answers the plugin itself). A 1.1 to 1.4 host
/// refuses the new action kind, which its `kind` enum does not list (the
/// viewer of such a minor shows the widget with no action); a 1.0 host has no
/// `slot/upsert` at all and accepts the line as an unknown method. (Until 1.6
/// was frozen this checked the current contract as 1.5; since then 1.5 is a
/// recorded minor, and [`test_minor_1_6_is_additive_over_every_recorded_minor`]
/// checks the current contract.)
#[test]
fn test_minor_1_5_is_additive_over_every_recorded_minor() {
    let recorded: Vec<(FrozenBaseline, serde_json::Value)> = (0..=4).map(recorded_minor).collect();
    let (current, current_schema) = recorded_minor(5);
    assert_eq!(current.protocol, "1.5");

    for (frozen, _) in &recorded {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen {} golden `{name}` changed or disappeared",
                frozen.protocol
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "{} interfaces",
            frozen.protocol
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "{} extension points",
            frozen.protocol
        );
    }
    let all_goldens = goldens_of(&current, &conformance::load_goldens());
    for (frozen, schema) in &recorded {
        let verdict =
            check_compatibility(schema, &goldens_of(frozen, &all_goldens), &current_schema);
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol 1.5 over {} must be additive: {:?}",
            frozen.protocol,
            verdict.changes()
        );
    }

    let new_goldens: BTreeMap<String, serde_json::Value> = all_goldens
        .into_iter()
        .filter(|(name, _)| !recorded[4].0.goldens.contains_key(name))
        .collect();
    let new_names: Vec<&str> = new_goldens.keys().map(String::as_str).collect();
    assert_eq!(
        new_names,
        [
            "intent_result",
            "intent_result_refused",
            "intent_run",
            "slot_upsert_intent"
        ],
        "the 1.5 goldens"
    );
    let plugin = MockPlugin::from_packets(new_goldens.clone().into_iter().collect());
    for (minor, host) in [
        ("current", MockHost::at_v1()),
        ("1.5", MockHost::from_schema(&current_schema)),
    ] {
        let report = run_conformance(&plugin, &host);
        assert!(report.passed(), "a {minor} host: {:?}", report.failures);
    }
    for (frozen, schema) in &recorded {
        let host = MockHost::from_schema(schema);
        for (name, packet) in &new_goldens {
            let accepted = host.accepts(packet).is_ok();
            assert_eq!(
                accepted,
                name != "slot_upsert_intent" || frozen.protocol == "1.0",
                "a {} host and the 1.5 golden `{name}`",
                frozen.protocol
            );
        }
    }

    // A 1.5 host enforces the new shapes (not vacuous: each mutation of a
    // golden it accepts is refused).
    let host = MockHost::from_schema(&current_schema);
    let mut no_url = new_goldens["intent_run"].clone();
    no_url["params"].as_object_mut().unwrap().remove("url");
    let mut long_url = new_goldens["intent_run"].clone();
    long_url["params"]["url"] = json!(format!("agent-harbor://task/{}", "a".repeat(2049)));
    let mut ok_word = new_goldens["intent_result"].clone();
    ok_word["params"]["ok"] = json!("yes");
    let mut long_action = new_goldens["slot_upsert_intent"].clone();
    long_action["params"]["action"]["url"] = json!("x".repeat(2049));
    let mut unknown_kind = new_goldens["slot_upsert_intent"].clone();
    unknown_kind["params"]["action"]["kind"] = json!("shell");
    for (label, packet) in [
        ("a run without its url", &no_url),
        ("a url over 2048 bytes", &long_url),
        ("a non-boolean ok", &ok_word),
        ("an action url over 2048 bytes", &long_action),
        ("an action kind no minor defines", &unknown_kind),
    ] {
        assert!(host.accepts(packet).is_err(), "a 1.5 host refuses {label}");
    }
}

/// The 2026-11-22 minor, 1.6 (core providers: the server's own
/// `forge.provider@1.1` for GitHub, PMON-M4, the operator's decision (2); it
/// was built as 1.4 and renumbered twice, as the per-viewer status row content
/// and then the intents layer landed first as 1.4 and 1.5), is additive over
/// every recorded minor: the kit classifies the current contract against the
/// recorded 1.5, 1.4, 1.3, 1.2, 1.1 and 1.0; every golden those froze is still
/// in the tree, byte for byte; the 1.6 goldens are exactly the core
/// `service/invoke` and its two `service/result`s; a 1.6 host accepts them and
/// enforces the new fields'
/// types, and every older host accepts them (the fields are optional additions
/// to messages every minor had). (Until 1.7 was frozen this checked the
/// current contract as 1.6; since then 1.6 is a recorded minor, and
/// [`test_minor_1_7_is_additive_over_every_recorded_minor`] checks the current
/// contract.)
#[test]
fn test_minor_1_6_is_additive_over_every_recorded_minor() {
    let recorded: Vec<(FrozenBaseline, serde_json::Value)> = (0..=5).map(recorded_minor).collect();
    let (frozen_1_5, schema_1_5) = &recorded[5];
    let (current, current_schema) = recorded_minor(6);
    assert_eq!(current.protocol, "1.6");

    // Each recorded minor kept every golden of the one before it.
    for pair in recorded.windows(2) {
        let (older, newer) = (&pair[0].0, &pair[1].0);
        for (name, hash) in &older.goldens {
            assert_eq!(
                newer.goldens.get(name),
                Some(hash),
                "{} edited or dropped the frozen {} golden `{name}`",
                newer.protocol,
                older.protocol
            );
        }
    }
    for (frozen, _) in &recorded {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen {} golden `{name}` changed or disappeared",
                frozen.protocol
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "{} interfaces",
            frozen.protocol
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "{} extension points",
            frozen.protocol
        );
    }
    let all_goldens = goldens_of(&current, &conformance::load_goldens());
    for (frozen, schema) in &recorded {
        let verdict =
            check_compatibility(schema, &goldens_of(frozen, &all_goldens), &current_schema);
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol 1.6 over {} must be additive: {:?}",
            frozen.protocol,
            verdict.changes()
        );
    }

    // The 1.6 goldens: a call to the core's provider, its answer and a refusal.
    let new_goldens: Vec<(String, serde_json::Value)> = all_goldens
        .into_iter()
        .filter(|(name, _)| !frozen_1_5.goldens.contains_key(name))
        .collect();
    let new_names: Vec<&str> = new_goldens.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        new_names,
        [
            "service_invoke_core",
            "service_result_core",
            "service_result_core_refused"
        ],
        "the 1.6 goldens"
    );
    for (name, packet) in &new_goldens {
        match name.as_str() {
            "service_invoke_core" => {
                assert_eq!(packet["method"], "service/invoke");
                assert_eq!(packet["params"]["provider"], "core:github");
                assert!(packet["params"]["plugin"].is_string());
            }
            "service_result_core" => {
                assert_eq!(packet["method"], "service/result");
                assert!(packet["params"]["value"].is_object());
                assert!(packet["params"]["code"].is_null());
            }
            "service_result_core_refused" => {
                assert_eq!(packet["method"], "service/result");
                assert_eq!(packet["params"]["code"], "not-granted");
                assert!(packet["params"]["value"].is_null());
                assert!(packet["params"]["error"].is_string());
            }
            other => panic!("unexpected 1.6 golden `{other}`"),
        }
    }
    let plugin = MockPlugin::from_packets(new_goldens);
    for (minor, host) in [
        ("current", MockHost::at_v1()),
        ("1.6", MockHost::from_schema(&current_schema)),
    ] {
        let report = run_conformance(&plugin, &host);
        assert!(report.passed(), "a {minor} host: {:?}", report.failures);
    }
    for (frozen, schema) in &recorded {
        let report = run_conformance(&plugin, &MockHost::from_schema(schema));
        assert!(
            report.passed(),
            "a {} host: {:?}",
            frozen.protocol,
            report.failures
        );
    }

    // A 1.6 host enforces the new fields' types; a code this minor does not
    // know is not a schema error (a reader treats it as `failed`).
    let host = MockHost::from_schema(&current_schema);
    let numeric_code = json!({
        "method": "service/result",
        "params": { "requestId": "r", "plugin": "p", "error": "no", "code": 429 }
    });
    assert!(host.accepts(&numeric_code).is_err(), "code is a string");
    let untyped_provider = json!({
        "method": "service/invoke",
        "params": { "requestId": "r", "interface": "forge.provider@1.1", "method": "compareRefs",
                    "args": {}, "plugin": "p", "provider": ["core:github"] }
    });
    assert!(
        host.accepts(&untyped_provider).is_err(),
        "provider is a string"
    );
    let future_code = json!({
        "method": "service/result",
        "params": { "requestId": "r", "plugin": "p", "error": "later", "code": "quota-exceeded" }
    });
    assert!(host.accepts(&future_code).is_ok(), "an unknown error code");
    // Not vacuous: a 1.5 host does not check the new fields at all.
    assert!(
        MockHost::from_schema(schema_1_5).accepts(&numeric_code).is_ok(),
        "a 1.5 host treats the new fields as unknown"
    );
}

/// The 2026-11-30 minor, 1.7 (the `repositories.read` capability, RSF-M3,
/// `specs/Repository-State-Fetcher.md` § "Promotion monitor"; planned as 1.6
/// and numbered 1.7 because the core providers took 1.6 first), is additive
/// over every recorded minor: the kit classifies the current contract against
/// the recorded 1.6 to 1.0; every golden those froze is still in the tree,
/// byte for byte; the 1.7 goldens are exactly a `repositories/query` and its
/// two kinds of `repositories/result`, and a `repositories/register` and its
/// two kinds of `repositories/register-result`. A 1.7 host accepts them and enforces
/// their shape; every older host accepts them as unknown methods, which is
/// how a core of 1.6 or older drops the query (its supervisor answers no
/// method it does not know, and the host answers the plugin `unavailable`
/// when its timeout passes). (Until 1.8 was frozen this checked the current
/// contract as 1.7; since then 1.7 is a recorded minor, and
/// [`test_minor_1_8_is_additive_over_every_recorded_minor`] checks the
/// current contract.)
#[test]
fn test_minor_1_7_is_additive_over_every_recorded_minor() {
    let recorded: Vec<(FrozenBaseline, serde_json::Value)> = (0..=6).map(recorded_minor).collect();
    let (frozen_1_6, schema_1_6) = &recorded[6];
    let (current, current_schema) = recorded_minor(7);
    assert_eq!(current.protocol, "1.7");

    for pair in recorded.windows(2) {
        let (older, newer) = (&pair[0].0, &pair[1].0);
        for (name, hash) in &older.goldens {
            assert_eq!(
                newer.goldens.get(name),
                Some(hash),
                "{} edited or dropped the frozen {} golden `{name}`",
                newer.protocol,
                older.protocol
            );
        }
    }
    for (frozen, _) in &recorded {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen {} golden `{name}` changed or disappeared",
                frozen.protocol
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "{} interfaces",
            frozen.protocol
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "{} extension points",
            frozen.protocol
        );
    }
    let all_goldens = goldens_of(&current, &conformance::load_goldens());
    for (frozen, schema) in &recorded {
        let verdict =
            check_compatibility(schema, &goldens_of(frozen, &all_goldens), &current_schema);
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol 1.7 over {} must be additive: {:?}",
            frozen.protocol,
            verdict.changes()
        );
    }

    let new_goldens: Vec<(String, serde_json::Value)> = all_goldens
        .into_iter()
        .filter(|(name, _)| !frozen_1_6.goldens.contains_key(name))
        .collect();
    let new_names: Vec<&str> = new_goldens.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        new_names,
        [
            "repositories_query",
            "repositories_register",
            "repositories_register_result",
            "repositories_register_result_refused",
            "repositories_result",
            "repositories_result_refused"
        ],
        "the 1.7 goldens"
    );
    let plugin = MockPlugin::from_packets(new_goldens.clone());
    for (minor, host) in [
        ("current", MockHost::at_v1()),
        ("1.7", MockHost::from_schema(&current_schema)),
    ] {
        let report = run_conformance(&plugin, &host);
        assert!(report.passed(), "a {minor} host: {:?}", report.failures);
    }
    for (frozen, schema) in &recorded {
        let report = run_conformance(&plugin, &MockHost::from_schema(schema));
        assert!(
            report.passed(),
            "a {} host accepts the 1.7 lines as unknown methods: {:?}",
            frozen.protocol,
            report.failures
        );
    }

    // A 1.7 host enforces the new shapes (not vacuous: each mutation of a
    // golden it accepts is refused) ...
    let host = MockHost::from_schema(&current_schema);
    let golden = |name: &str| {
        new_goldens
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p.clone())
            .expect("a 1.7 golden")
    };
    let mut no_url = golden("repositories_query");
    no_url["params"].as_object_mut().unwrap().remove("url");
    let mut long_url = golden("repositories_query");
    long_url["params"]["url"] = json!(format!("https://github.com/{}", "a".repeat(2048)));
    let mut kindless = golden("repositories_query");
    kindless["params"]["relations"][0].as_object_mut().unwrap().remove("kind");
    let mut negative = golden("repositories_result");
    negative["params"]["remotes"][0]["relations"][0]["ahead"] = json!(-1);
    let mut known_word = golden("repositories_result");
    known_word["params"]["remotes"][0]["relations"][1]["known"] = json!("no");
    let mut tip_number = golden("repositories_result");
    tip_number["params"]["remotes"][0]["branches"]["dev"] = json!(7);
    let mut register_no_url = golden("repositories_register");
    register_no_url["params"].as_object_mut().unwrap().remove("url");
    let mut canonical_number = golden("repositories_register_result");
    canonical_number["params"]["canonical"] = json!(1);
    for (label, packet) in [
        ("a query without its url", &no_url),
        ("a url over 2048 bytes", &long_url),
        ("a relation without its kind", &kindless),
        ("a negative count", &negative),
        ("a non-boolean known", &known_word),
        ("a branch tip that is not a string", &tip_number),
        ("a registration without its url", &register_no_url),
        ("a canonical form that is not a string", &canonical_number),
    ] {
        assert!(host.accepts(packet).is_err(), "a 1.7 host refuses {label}");
        // ... and a 1.6 host does not check them at all.
        assert!(
            MockHost::from_schema(schema_1_6).accepts(packet).is_ok(),
            "a 1.6 host treats {label} as an unknown method"
        );
    }
    // A state or error code this minor does not know is not a schema error.
    let mut later_state = golden("repositories_result");
    later_state["params"]["remotes"][0]["state"] = json!("archived");
    assert!(host.accepts(&later_state).is_ok(), "an unknown state");
}

/// The 2026-12-01 minor, 1.8 (RSF-M4, `specs/Repository-State-Fetcher.md` §
/// "Promotion monitor, part two"), is additive over every recorded minor,
/// 1.7 among them: the kit classifies the current contract against the
/// recorded 1.7 to 1.0; every golden those froze is still in the tree, byte
/// for byte; the 1.8 goldens are exactly a `repositories/query` with a
/// `branchPrefix`, a `repositories/compare` and its two kinds of
/// `repositories/compare-result`, and a `repositories/changed`. A 1.8 host
/// accepts them and enforces their shape; every older host accepts them (the
/// prefix is an unknown field of a 1.7 query, and the rest are unknown
/// methods, which is how a core of 1.7 or older drops a comparison and sends
/// no notice).
#[test]
fn test_minor_1_8_is_additive_over_every_recorded_minor() {
    let recorded: Vec<(FrozenBaseline, serde_json::Value)> = (0..=7).map(recorded_minor).collect();
    let (frozen_1_7, schema_1_7) = &recorded[7];
    let current = compute_baseline();
    assert_eq!(current.protocol, "1.8");
    let current_schema = schema::schema_value();

    for pair in recorded.windows(2) {
        let (older, newer) = (&pair[0].0, &pair[1].0);
        for (name, hash) in &older.goldens {
            assert_eq!(
                newer.goldens.get(name),
                Some(hash),
                "{} edited or dropped the frozen {} golden `{name}`",
                newer.protocol,
                older.protocol
            );
        }
    }
    for (frozen, _) in &recorded {
        for (name, hash) in &frozen.goldens {
            assert_eq!(
                current.goldens.get(name),
                Some(hash),
                "frozen {} golden `{name}` changed or disappeared",
                frozen.protocol
            );
        }
        assert_eq!(
            frozen.interfaces, current.interfaces,
            "{} interfaces",
            frozen.protocol
        );
        assert_eq!(
            frozen.extension_points, current.extension_points,
            "{} extension points",
            frozen.protocol
        );
    }
    let all_goldens = conformance::load_goldens();
    for (frozen, schema) in &recorded {
        let verdict =
            check_compatibility(schema, &goldens_of(frozen, &all_goldens), &current_schema);
        assert_eq!(
            verdict,
            Compatibility::Compatible,
            "protocol 1.8 over {} must be additive: {:?}",
            frozen.protocol,
            verdict.changes()
        );
    }

    let new_goldens: Vec<(String, serde_json::Value)> = all_goldens
        .into_iter()
        .filter(|(name, _)| !frozen_1_7.goldens.contains_key(name))
        .collect();
    let new_names: Vec<&str> = new_goldens.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        new_names,
        [
            "repositories_changed",
            "repositories_compare",
            "repositories_compare_result",
            "repositories_compare_result_refused",
            "repositories_query_prefix"
        ],
        "the 1.8 goldens"
    );
    let plugin = MockPlugin::from_packets(new_goldens.clone());
    let report = run_conformance(&plugin, &MockHost::at_v1());
    assert!(report.passed(), "a 1.8 host: {:?}", report.failures);
    for (frozen, schema) in &recorded {
        let report = run_conformance(&plugin, &MockHost::from_schema(schema));
        assert!(
            report.passed(),
            "a {} host accepts the 1.8 lines: {:?}",
            frozen.protocol,
            report.failures
        );
    }

    // A 1.8 host enforces the new shapes (not vacuous: each mutation of a
    // golden it accepts is refused) ...
    let host = MockHost::at_v1();
    let golden = |name: &str| {
        new_goldens
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, p)| p.clone())
            .expect("a 1.8 golden")
    };
    let mut long_prefix = golden("repositories_query_prefix");
    long_prefix["params"]["branchPrefix"] = json!("a".repeat(256));
    let mut no_base = golden("repositories_compare");
    no_base["params"].as_object_mut().unwrap().remove("base");
    let mut many_heads = golden("repositories_compare");
    many_heads["params"]["heads"] = json!(vec!["main"; 65]);
    let mut negative = golden("repositories_compare_result");
    negative["params"]["remotes"][0]["heads"][0]["ahead"] = json!(-1);
    let mut known_word = golden("repositories_compare_result");
    known_word["params"]["remotes"][0]["heads"][0]["known"] = json!("yes");
    let mut no_canonical = golden("repositories_changed");
    no_canonical["params"].as_object_mut().unwrap().remove("canonical");
    let mut tip_number = golden("repositories_changed");
    tip_number["params"]["branches"][0]["new"] = json!(7);
    for (label, packet) in [
        ("a branch prefix over 255 bytes", &long_prefix),
        ("a comparison without its base", &no_base),
        ("a comparison of 65 heads", &many_heads),
        ("a negative count", &negative),
        ("a non-boolean known", &known_word),
        ("a notice without its canonical form", &no_canonical),
        ("a branch tip that is not a string", &tip_number),
    ] {
        assert!(host.accepts(packet).is_err(), "a 1.8 host refuses {label}");
        // ... and a 1.7 host does not check them at all.
        assert!(
            MockHost::from_schema(schema_1_7).accepts(packet).is_ok(),
            "a 1.7 host treats {label} as an unknown field or method"
        );
    }
    // A state this minor does not know is not a schema error.
    let mut later_state = golden("repositories_changed");
    later_state["params"]["state"] = json!("archived");
    assert!(host.accepts(&later_state).is_ok(), "an unknown state");
}

// ===========================================================================
// 2. The conformance harness flags a breaking change, not an additive one.
// ===========================================================================

#[test]
fn test_conformance_harness_flags_breaking_change() {
    // The baseline is the frozen v1 contract: its schema + the golden producer
    // packets, all valid under v1.
    let v1_schema = schema::schema_value();
    let v1_goldens = conformance::load_goldens();

    // Sanity: a plugin's v1 packets conform to a v1 host mock.
    let baseline_report = run_conformance(&MockPlugin::conformant_v1(), &MockHost::at_v1());
    assert!(baseline_report.passed());

    // --- A COMPATIBLE (additive-only) v2: add a new OPTIONAL field to an existing
    // message and a brand-new message definition. No existing packet breaks.
    let mut v2_compatible = v1_schema.clone();
    v2_compatible["$defs"]["PanelWebFrameParams"]["properties"]["priority"] =
        json!({ "type": "number" });
    v2_compatible["$defs"]["NewFutureParams"] =
        json!({ "type": "object", "required": ["x"], "properties": { "x": { "type": "string" } } });

    let verdict_compatible = check_compatibility(&v1_schema, &v1_goldens, &v2_compatible);
    assert_eq!(
        verdict_compatible,
        Compatibility::Compatible,
        "an additive-only change must NOT be flagged as breaking"
    );
    // And the frozen goldens still pass a host mock speaking the additive v2.
    let compat_host = MockHost::from_schema(&v2_compatible);
    assert!(run_conformance(&MockPlugin::conformant_v1(), &compat_host).passed());

    // --- A BREAKING v2: promote a previously-optional field to required. Every v1
    // producer omits it, so their packets are now rejected — a broken contract.
    let mut v2_breaking = v1_schema.clone();
    v2_breaking["$defs"]["PanelWebFrameParams"]["properties"]["checksum"] =
        json!({ "type": "string" });
    v2_breaking["$defs"]["PanelWebFrameParams"]["required"] =
        json!(["contributionId", "html", "checksum"]);

    let verdict_breaking = check_compatibility(&v1_schema, &v1_goldens, &v2_breaking);
    assert!(
        verdict_breaking.is_breaking(),
        "adding a required field must be flagged as breaking"
    );
    // The break is detected two independent ways: structurally (new required
    // field) and end-to-end (a frozen golden no longer validates).
    assert!(
        verdict_breaking.changes().iter().any(|c| c.kind == BreakKind::NewRequiredField),
        "structural diff must flag the new required field"
    );
    assert!(
        verdict_breaking.changes().iter().any(|c| c.kind == BreakKind::GoldenRejected),
        "golden re-validation must flag the rejected v1 packet"
    );
    // The published host mock at the breaking v2 concretely rejects a v1 producer.
    let breaking_host = MockHost::from_schema(&v2_breaking);
    assert!(!run_conformance(&MockPlugin::conformant_v1(), &breaking_host).passed());

    // --- A second, different breaking shape: retyping an existing field. Proves
    // the harness is not a one-trick detector.
    let mut v2_retype = v1_schema.clone();
    v2_retype["$defs"]["PanelWebFrameParams"]["properties"]["html"] = json!({ "type": "number" });
    let verdict_retype = check_compatibility(&v1_schema, &v1_goldens, &v2_retype);
    assert!(verdict_retype.is_breaking());
    assert!(
        verdict_retype.changes().iter().any(
            |c| c.kind == BreakKind::ChangedPropertyType || c.kind == BreakKind::GoldenRejected
        )
    );
}

// ===========================================================================
// 3. Marketplace install enforces version compatibility + capability grants.
// ===========================================================================

fn github_manifest() -> serde_json::Value {
    json!({
        "id": "github",
        "version": "1.2.0",
        "protocol": "1",
        "provides": [{ "interface": "forge.provider", "version": "1.2", "impl": "GithubForge" }],
        "capabilities": {
            "network": ["api.github.com"],
            "secrets": ["forge_token"],
            "webhook": true
        }
    })
}

#[test]
fn test_marketplace_install_enforces_version_and_capabilities() {
    let host = HostContract::v1();
    let tenant = TenantId::new("tenant-1");

    // --- Compatible install: the plan surfaces the requested capabilities for a
    // grant decision (the "prompts for its requested capability grants" half).
    let plan = plan_install(&host, &github_manifest()).expect("github v1 is compatible");
    assert!(plan.requested_capabilities.contains(&"secrets:forge_token".to_string()));
    assert!(plan.requested_capabilities.contains(&"network:api.github.com".to_string()));
    assert!(plan.requested_capabilities.contains(&"webhook".to_string()));

    let mut broker = CapabilityBroker::new();
    // Approving every prompt records the grants (the plugin becomes enabled).
    commit_install(&mut broker, tenant.clone(), &plan, |_| true).expect("all grants approved");
    assert!(broker.is_enabled(&tenant, "github"));

    // The recorded grants are enforced at call time: a granted secret is allowed,
    // an un-requested one is denied.
    let ctx = CallContext::new(tenant.clone(), "github");
    assert!(broker.authorize(&ctx, &Capability::Secret("forge_token".into())).is_ok());
    assert!(matches!(
        broker.authorize(&ctx, &Capability::Secret("stripe_key".into())),
        Err(CapabilityError::NotGranted { .. })
    ));
    // A capability the manifest never requested (data.read) is not granted.
    assert!(matches!(
        broker.authorize(&ctx, &Capability::DataRead(ScopeKind::Session)),
        Err(CapabilityError::NotGranted { .. })
    ));

    // --- Version-compatibility rejection: a plugin needing a protocol major the
    // host cannot speak is rejected and never enabled.
    let mut future = github_manifest();
    future["id"] = json!("github-future");
    future["protocol"] = json!("2");
    assert!(matches!(
        plan_install(&host, &future),
        Err(InstallError::IncompatibleProtocol { .. })
    ));

    // A plugin needing a known interface at an unsatisfiable major is rejected.
    let mut future_iface = github_manifest();
    future_iface["id"] = json!("github-v2iface");
    future_iface["provides"] = json!([{ "interface": "forge.provider", "version": "^2" }]);
    assert!(matches!(
        plan_install(&host, &future_iface),
        Err(InstallError::IncompatibleInterface { .. })
    ));

    // A plugin needing a protocol minor newer than the host is rejected too.
    let mut future_minor = github_manifest();
    future_minor["id"] = json!("github-1_9");
    future_minor["protocol"] = json!("1.9");
    assert!(matches!(
        plan_install(&host, &future_minor),
        Err(InstallError::IncompatibleProtocol { .. })
    ));

    // --- Declining a requested capability aborts the install: nothing recorded.
    let plan2 = plan_install(&host, &github_manifest()).unwrap();
    let mut broker2 = CapabilityBroker::new();
    let declined = commit_install(&mut broker2, tenant.clone(), &plan2, |c| {
        c != "secrets:forge_token"
    });
    assert!(matches!(
        declined,
        Err(InstallError::CapabilityDenied { .. })
    ));
    assert!(
        !broker2.is_enabled(&tenant, "github"),
        "a declined grant must leave the plugin disabled"
    );

    // --- Enable/disable are the install row's presence/absence.
    assert!(disable(&mut broker, &tenant, "github"));
    assert!(!broker.is_enabled(&tenant, "github"));
    // A disabled plugin can no longer authorize anything.
    assert!(matches!(
        broker.authorize(&ctx, &Capability::Secret("forge_token".into())),
        Err(CapabilityError::NotEnabledForTenant { .. })
    ));
}
