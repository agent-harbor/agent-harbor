// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! A plugin built against a newer minor protocol negotiates **down**, and the
//! unknown fields it sent are **preserved**, not rejected (AMPA discipline).

mod common;

use ah_plugin_protocol::messages::{HelloParams, Message, Negotiation, negotiate};

#[test]
fn test_unknown_protocol_fields_preserved() {
    let raw = common::load_golden("hello_newer_minor");
    let msg: Message = serde_json::from_value(raw.clone()).unwrap();

    // The golden peer advertises protocol "1.3", which was a newer minor when
    // it was frozen; this host implements 1.4 now (the core providers minor),
    // so it agrees on the peer's 1.3.
    let hello: HelloParams = msg.params_as().unwrap();
    assert_eq!(hello.protocol, "1.3");
    let negotiated = negotiate(&hello.protocol);
    assert_eq!(negotiated, Negotiation::Agreed { major: 1, minor: 3 });
    assert_eq!(negotiated.as_version_string().as_deref(), Some("1.3"));

    // A peer of a newer minor than this host still negotiates DOWN to the
    // host's minor (1.8, the `repositories.read` prefixes, comparisons and
    // change notices).
    let newer = negotiate("1.9");
    assert_eq!(newer, Negotiation::Agreed { major: 1, minor: 8 });
    assert_eq!(newer.as_version_string().as_deref(), Some("1.8"));

    // Top-level unknown field survived deserialization into `extra`.
    assert!(
        hello.extra.contains_key("capabilitiesNegotiation"),
        "unknown top-level hello field must be preserved, got keys: {:?}",
        hello.extra.keys().collect::<Vec<_>>()
    );

    // Unknown per-plugin manifest field survived, too.
    let plugin = &hello.plugins[0];
    assert_eq!(plugin.id, "hello-panel");
    assert!(
        plugin.extra.contains_key("futureField"),
        "unknown manifest field must be preserved, got keys: {:?}",
        plugin.extra.keys().collect::<Vec<_>>()
    );

    // A full round-trip through the typed structs is lossless: nothing dropped.
    let reserialized = serde_json::to_value(&hello).unwrap();
    let original_params = &raw["params"];
    assert_eq!(
        reserialized, *original_params,
        "typed round-trip must preserve every field, including unknown ones"
    );
}
