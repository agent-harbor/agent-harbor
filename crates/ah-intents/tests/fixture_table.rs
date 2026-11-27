// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The resolver against the shared fixture table `tests/fixtures/intent-links.json`,
//! which the Electron mirror (`electron-app/src/main/intent-resolver.ts`) reads
//! too (`specs/Intents.md` § Where the layer runs, "One resolver"; M9c
//! deliverable 1). Every case's URL is parsed and, when it parses, decided from
//! the case's origin, grant and `intents.from-links.session-popup`; the form and
//! the decision, or the parse refusal, must be the case's expectation.
//!
//! No mocks: the resolver is pure.

use ah_config_types::intents::SessionPopupFromLinks;
use ah_intents::{
    Confirmation, Decision, ExtensionIdentity, Grant, LinkPolicy, Origin, RefusalReason, decide,
    parse_intent,
};
use serde_json::Value;

fn table() -> Vec<Value> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/intent-links.json"
    );
    let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).expect("read the table"))
        .expect("parse the table");
    assert_eq!(doc["schema"], "ah.intents.v1");
    doc["cases"].as_array().expect("cases").clone()
}

fn decision_of(expect: &Value) -> Decision {
    match expect["decision"].as_str().expect("decision") {
        "run" => Decision::Run,
        "ask" => Decision::Ask(
            match expect["confirmation"].as_str().expect("confirmation") {
                "intent" => Confirmation::Intent,
                "switch-account" => Confirmation::SwitchAccount,
                "create-flow" => Confirmation::CreateFlow,
                other => panic!("unknown confirmation {other}"),
            },
        ),
        "refuse" => Decision::Refuse(match expect["reason"].as_str().expect("reason") {
            "not-granted" => RefusalReason::NotGranted,
            "not-offered" => RefusalReason::NotOffered,
            other => panic!("unknown reason {other}"),
        }),
        other => panic!("unknown decision {other}"),
    }
}

#[test]
fn every_case_of_the_shared_table() {
    let cases = table();
    assert!(
        cases.len() >= 100,
        "the table covers every cell and the refusal list"
    );
    for case in &cases {
        let name = case["name"].as_str().expect("name");
        let url = case["url"].as_str().expect("url");
        let expect = &case["expect"];
        let parsed = parse_intent(url);
        if let Some(code) = expect["parseRefusal"].as_str() {
            assert_eq!(parsed.err().map(|r| r.code()), Some(code), "{name}");
            continue;
        }
        let intent = parsed.unwrap_or_else(|r| panic!("{name}: refused {r}"));
        assert_eq!(intent.form().as_str(), expect["form"], "{name}");
        let origin = match case["origin"].as_str().expect("origin") {
            "surface" => Origin::Surface,
            "os" => Origin::Os,
            "extension" => Origin::Extension(ExtensionIdentity {
                extension: "fixture".into(),
                publisher: "fixture-publisher".into(),
                part_type: "ui_plugin".into(),
                part_id: "fixture".into(),
            }),
            other => panic!("{name}: unknown origin {other}"),
        };
        let grant = if case["grant"].as_bool().expect("grant") {
            Grant::Held
        } else {
            Grant::NotHeld
        };
        let policy = LinkPolicy {
            session_popup: match case["sessionPopup"].as_str().expect("sessionPopup") {
                "open" => SessionPopupFromLinks::Open,
                "ask" => SessionPopupFromLinks::Ask,
                other => panic!("{name}: unknown session-popup {other}"),
            },
        };
        assert_eq!(
            decide(&intent, &origin, grant, &policy),
            decision_of(expect),
            "{name}"
        );
    }
}
