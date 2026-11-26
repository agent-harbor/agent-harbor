// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Core providers on the wire (protocol 1.4, `specs/Plugin-Framework.md`
//! § Services and Composition, "Core providers"; the operator's decision (2)
//! of 2026-11-22, PMON-M4): the core `service/invoke` and `service/result`
//! goldens round-trip through their typed params with every golden field
//! typed and unknown fields kept, and the `forge.provider@1.1` call in the
//! invoke golden parses as the contract's `compareRefs`.

mod common;

use ah_plugin_protocol::forge_refs::{METHOD_COMPARE_REFS, RefComparison, RefsCall};
use ah_plugin_protocol::messages::Message;
use ah_plugin_protocol::services::{
    CORE_PROVIDER_PREFIX, SERVICE_ERROR_NOT_GRANTED, SERVICE_INVOKE_METHOD, SERVICE_RESULT_METHOD,
    ServiceInvokeParams, ServiceResultParams,
};
use serde_json::json;

#[test]
fn core_service_goldens_round_trip() {
    let golden = common::load_golden("service_invoke_core");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, SERVICE_INVOKE_METHOD);
    let invoke: ServiceInvokeParams = msg.params_as().unwrap();
    assert_eq!(invoke.plugin.as_deref(), Some("promotion-monitor"));
    assert!(
        invoke.provider.as_deref().unwrap().starts_with(CORE_PROVIDER_PREFIX),
        "a core provider id"
    );
    assert!(invoke.extra.is_empty(), "every golden field is typed");
    assert_eq!(
        serde_json::to_value(Message::notification(SERVICE_INVOKE_METHOD, &invoke)).unwrap(),
        golden
    );
    match RefsCall::parse(&invoke.method, &invoke.args).unwrap() {
        Some(RefsCall::CompareRefs { repo, base, head }) => {
            assert_eq!(invoke.method, METHOD_COMPARE_REFS);
            assert_eq!(
                (repo.owner.as_str(), base.as_str(), head.as_str()),
                ("metacraft-labs", "dev", "agents")
            );
        }
        other => panic!("the golden is a compareRefs call, got {other:?}"),
    }

    let golden = common::load_golden("service_result_core");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, SERVICE_RESULT_METHOD);
    let result: ServiceResultParams = msg.params_as().unwrap();
    assert_eq!(result.request_id, invoke.request_id, "echoes the request");
    assert_eq!(result.plugin, invoke.plugin, "echoes the plugin");
    let comparison: RefComparison = serde_json::from_value(result.value.clone().unwrap()).unwrap();
    assert_eq!(
        comparison,
        RefComparison {
            ahead_by: 4,
            behind_by: 0
        }
    );
    assert_eq!(
        serde_json::to_value(Message::notification(SERVICE_RESULT_METHOD, &result)).unwrap(),
        golden
    );

    let golden = common::load_golden("service_result_core_refused");
    let refused: ServiceResultParams =
        serde_json::from_value::<Message>(golden.clone()).unwrap().params_as().unwrap();
    assert_eq!(refused.code.as_deref(), Some(SERVICE_ERROR_NOT_GRANTED));
    assert!(refused.value.is_none());
    let rebuilt = ServiceResultParams::refused(
        &refused.request_id,
        refused.plugin.as_deref(),
        SERVICE_ERROR_NOT_GRANTED,
        refused.error.clone().unwrap(),
    );
    assert_eq!(rebuilt, refused, "the refusal builder makes the golden");
}

#[test]
fn a_newer_minors_fields_are_kept_and_an_older_call_still_parses() {
    // A 1.0-shaped call (no plugin, no provider) still parses: the 1.5 fields
    // are optional.
    let old: ServiceInvokeParams = serde_json::from_value(json!({
        "requestId": "r1", "interface": "forge.provider@1.0", "method": "listCommits",
        "args": { "repo": { "provider": "github", "owner": "o", "name": "n" } }
    }))
    .unwrap();
    assert_eq!((old.plugin, old.provider), (None, None));
    // A newer minor's field on a result is kept verbatim.
    let raw = json!({ "requestId": "r1", "plugin": "p", "error": "later", "code": "unavailable",
                      "retryAfterSecs": 30 });
    let res: ServiceResultParams = serde_json::from_value(raw.clone()).unwrap();
    assert!(res.extra.contains_key("retryAfterSecs"));
    assert_eq!(serde_json::to_value(&res).unwrap(), raw);
}
