// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Protocol 1.1 — the `slot/upsert` method and the manifest's slot
//! `location` (`specs/Plugin-Framework.md` § Extension Points, `slot`, and
//! § V1 Contract Freeze; `specs/Session-Viewer-Status-Bar.md` § Contributed
//! widgets).
//!
//! The conformance kit's golden packets `slot_upsert`,
//! `slot_upsert_hidden_link` and `hello_slots` validate against the shared
//! schema (the file the JavaScript host validates against too), parse into the
//! typed messages, and keep a newer minor's unknown fields. The 1.1 schema is
//! checked against the recorded 1.0 schema with the kit's own compatibility
//! checker: the minor is additive, as the v1 back-compatibility guarantee
//! requires. No mocks: real files through the real validator.

mod common;

use ah_plugin_protocol::conformance::{self, check_compatibility};
use ah_plugin_protocol::messages::{HelloParams, Message, SlotUpsertParams, negotiate};
use ah_plugin_protocol::schema;
use ah_plugin_protocol::slot::{
    STATUS_BAR_SLOT_LOCATION, StatusBarWidget, StatusWidgetAction, ThemeRole,
    declared_status_bar_widgets,
};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// The 1.1 additions' golden packets.
const SLOT_GOLDENS: &[&str] = &["slot_upsert", "slot_upsert_hidden_link", "hello_slots"];

#[test]
fn slot_upsert_goldens_conform_and_parse() {
    for name in SLOT_GOLDENS {
        let packet = common::load_golden(name);
        if let Err(errors) = schema::validate(&packet) {
            panic!("golden `{name}` does not conform:\n{}", errors.join("\n"));
        }
    }

    let message: Message = serde_json::from_value(common::load_golden("slot_upsert")).unwrap();
    assert_eq!(message.method, "slot/upsert");
    let params: SlotUpsertParams = message.params_as().unwrap();
    let widget = StatusBarWidget::from_upsert(&params).expect("well-formed contribution id");
    assert_eq!(widget.name, "ci-status.ci");
    assert!(widget.visible);
    assert_eq!(
        widget.forms,
        vec![
            ("CI 3 passed, 1 running".to_string(), ThemeRole::Success),
            ("CI 3/4".to_string(), ThemeRole::Success),
            ("CI".to_string(), ThemeRole::Text),
        ]
    );
    assert_eq!(
        widget.action,
        Some(StatusWidgetAction::Panel("ci-detail".to_string()))
    );

    let hidden: SlotUpsertParams =
        serde_json::from_value(common::load_golden("slot_upsert_hidden_link")["params"].clone())
            .unwrap();
    let hidden = StatusBarWidget::from_upsert(&hidden).unwrap();
    assert!(!hidden.visible);
    assert_eq!(
        hidden.action,
        Some(StatusWidgetAction::Link(
            "https://ci.example/runs/42".to_string()
        ))
    );

    let hello: HelloParams =
        serde_json::from_value(common::load_golden("hello_slots")["params"].clone()).unwrap();
    assert_eq!(
        negotiate(&hello.protocol).as_version_string().as_deref(),
        Some("1.1")
    );
    assert_eq!(declared_status_bar_widgets(&hello.plugins[0]), ["ci"]);
    assert_eq!(
        hello.plugins[0].extra["contributes"]["slots"][0]["location"],
        STATUS_BAR_SLOT_LOCATION
    );
}

/// A newer minor's fields on an upsert survive a round trip (the AMPA
/// discipline of § Status and Stability).
#[test]
fn slot_upsert_keeps_unknown_fields() {
    let mut packet = common::load_golden("slot_upsert");
    packet["params"]["blink"] = json!({ "rate": 2 });
    packet["params"]["forms"][0]["icon"] = json!("check");
    packet["params"]["action"]["confirm"] = json!(true);
    assert!(schema::validate(&packet).is_ok());
    let params: SlotUpsertParams = serde_json::from_value(packet["params"].clone()).unwrap();
    assert_eq!(serde_json::to_value(&params).unwrap(), packet["params"]);
}

/// Negative controls: the schema discriminates. An upsert without its
/// required `forms` or `visible` and an action of an unknown kind are
/// rejected. A slot contribution without its `location` is a valid manifest
/// (1.0 manifests carried none, and a minor adds no required field) that
/// declares no status row widget.
#[test]
fn malformed_slot_packets_are_rejected() {
    let mut no_forms = common::load_golden("slot_upsert");
    no_forms["params"].as_object_mut().unwrap().remove("forms");
    assert!(schema::validate(&no_forms).is_err());

    let mut no_visible = common::load_golden("slot_upsert");
    no_visible["params"].as_object_mut().unwrap().remove("visible");
    assert!(schema::validate(&no_visible).is_err());

    let mut bad_action = common::load_golden("slot_upsert");
    bad_action["params"]["action"]["kind"] = json!("explode");
    assert!(schema::validate(&bad_action).is_err());

    let mut no_location = common::load_golden("hello_slots");
    no_location["params"]["plugins"][0]["contributes"]["slots"][0]
        .as_object_mut()
        .unwrap()
        .remove("location");
    assert!(schema::validate(&no_location).is_ok());
    let hello: HelloParams = serde_json::from_value(no_location["params"].clone()).unwrap();
    assert!(declared_status_bar_widgets(&hello.plugins[0]).is_empty());
}

fn recorded_1_0_schema_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("fixtures/v1-baseline/plugin-protocol-1.0.schema.json")
}

/// The 1.0 contract's golden packets: the goldens the recorded 1.0 baseline
/// (`fixtures/v1-baseline/contract-v1.0.json`) froze. That excludes the 1.1
/// additions and every later minor's (1.2's `span` goldens).
fn goldens_1_0() -> BTreeMap<String, serde_json::Value> {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/v1-baseline/contract-v1.0.json");
    let frozen_1_0: conformance::FrozenBaseline =
        serde_json::from_str(&std::fs::read_to_string(path).expect("read 1.0 baseline")).unwrap();
    let goldens: BTreeMap<String, serde_json::Value> = conformance::load_goldens()
        .into_iter()
        .filter(|(name, _)| frozen_1_0.goldens.contains_key(name))
        .collect();
    assert_eq!(
        goldens.len(),
        frozen_1_0.goldens.len(),
        "every 1.0 golden is in the tree"
    );
    assert!(SLOT_GOLDENS.iter().all(|name| !goldens.contains_key(*name)));
    goldens
}

/// Protocol 1.1 is an additive minor of the frozen 1.0 contract: the kit's
/// compatibility checker finds no break between the recorded 1.0 schema and
/// the current one but the typing of slot entries 1.1 recorded
/// (`common::SLOT_TYPING_OVER_1_0`), and every 1.0 golden still validates.
/// The recorded 1.0
/// schema is pinned by the SHA-256 the 1.0 baseline carried, so it is the
/// schema that was frozen, not a later copy.
#[test]
fn protocol_1_1_is_an_additive_minor_of_1_0() {
    let text = std::fs::read_to_string(recorded_1_0_schema_path()).expect("read 1.0 schema");
    assert_eq!(
        conformance::sha256_hex(text.as_bytes()),
        "89d850243e4a2b06f36c86cef254ce7f1c074f66a3132f3bb822d4665b556345",
        "the recorded 1.0 schema is the one the 1.0 baseline pinned"
    );
    let schema_1_0: serde_json::Value = serde_json::from_str(&text).unwrap();
    let verdict = check_compatibility(&schema_1_0, &goldens_1_0(), &schema::schema_value());
    common::assert_additive("1.1 and later over 1.0", "1.0", &verdict);

    // 1.0 left a manifest's `contributes` free-form, so a 1.0 plugin's `hello`
    // may carry slots of any shape; each of these still validates under 1.1.
    // A slot entry whose `id`, `location` or `scope` is not a string (or not a
    // `TenancyScope`) does not: that is the slot typing the checker reports.
    let validator_1_0 = jsonschema::validator_for(&schema_1_0).unwrap();
    for slots in [
        json!([{ "id": "ci-badge" }]),
        json!([{ "id": "ci-badge", "location": "task-card-badge" }]),
        json!([{}]),
        json!({ "ci-badge": {} }),
    ] {
        let mut hello = common::load_golden("hello_slots");
        hello["params"]["protocol"] = json!("1.0");
        hello["params"]["plugins"][0]["contributes"]["slots"] = slots.clone();
        assert!(validator_1_0.is_valid(&hello), "valid in 1.0: {slots}");
        assert!(
            schema::validate(&hello).is_ok(),
            "rejected by 1.1 and later: {slots}"
        );
    }
    let mut hello = common::load_golden("hello_slots");
    hello["params"]["protocol"] = json!("1.0");
    hello["params"]["plugins"][0]["contributes"]["slots"] = json!([{ "id": 7 }]);
    assert!(
        validator_1_0.is_valid(&hello),
        "a numeric slot id is valid in 1.0"
    );
    assert!(
        schema::validate(&hello).is_err(),
        "and rejected by 1.1 and later"
    );

    // Negative control: the same check flags a 1.1 that added a required
    // field to `panel/web/frame`, so the verdict above is not a rubber stamp.
    let mut breaking = schema::schema_value();
    breaking["$defs"]["PanelWebFrameParams"]["required"] = json!(["contributionId", "html", "x"]);
    assert!(check_compatibility(&schema_1_0, &goldens_1_0(), &breaking).is_breaking());
}
