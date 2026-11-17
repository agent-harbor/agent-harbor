// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The panel placement hint `span` on the wire (protocol 1.2, PF-AREQ1 in
//! `specs/Plugin-Framework.md`): `panel/web/frame` round-trips with and without
//! it, an unknown value never fails the frame, and a panel declaration keeps it
//! as a preserved manifest field.

mod common;

use ah_plugin_protocol::messages::{Message, PanelWebFrameParams, PanelsRegisterParams};
use serde_json::json;

#[test]
fn web_frame_round_trips_with_and_without_span() {
    // With span: the golden 1.2 frame parses into the typed field and serializes
    // back to the same packet.
    let golden = common::load_golden("panel_web_frame_span");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    let params: PanelWebFrameParams = msg.params_as().unwrap();
    assert_eq!(params.span, Some(json!("row")));
    assert!(
        params.extra.is_empty(),
        "span is a typed field, not an extra"
    );
    let back = Message::notification("panel/web/frame", &params);
    assert_eq!(serde_json::to_value(&back).unwrap(), golden);

    // Without span: the 1.0 golden parses with no span and serializes without
    // the key, byte-compatible with a 1.0 peer.
    let golden = common::load_golden("panel_web_frame");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    let params: PanelWebFrameParams = msg.params_as().unwrap();
    assert_eq!(params.span, None);
    let back = serde_json::to_value(Message::notification("panel/web/frame", &params)).unwrap();
    assert_eq!(back, golden);
    assert!(back["params"].get("span").is_none());
}

#[test]
fn web_frame_with_an_unknown_span_value_still_parses() {
    // A typed `Option<String>` would fail the whole frame on a number; the hint
    // is ignored by consumers that do not understand it, never rejected.
    for span in [json!("column"), json!(2), json!({ "cols": 2 })] {
        let raw = json!({
            "contributionId": "p:panel",
            "html": "<div></div>",
            "span": span,
        });
        let params: PanelWebFrameParams =
            serde_json::from_value(raw.clone()).expect("frame with unknown span parses");
        assert_eq!(params.span.as_ref(), Some(&span));
        assert_eq!(serde_json::to_value(&params).unwrap(), raw);
    }
}

#[test]
fn panel_declaration_preserves_span() {
    let golden = common::load_golden("panels_register_span");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    let params: PanelsRegisterParams = msg.params_as().unwrap();
    assert_eq!(params.panel.id, "promotions");
    assert_eq!(params.panel.extra.get("span"), Some(&json!("row")));
    let back = serde_json::to_value(Message::notification("panels/register", &params)).unwrap();
    assert_eq!(back, golden);
}
