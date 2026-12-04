// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The `repositories.read` capability on the wire (protocol 1.7,
//! `specs/Plugin-Framework.md` § Host Capabilities, "Repositories read";
//! `specs/Repository-State-Fetcher.md` § "Promotion monitor", RSF-M3): the
//! `repositories/query` and `repositories/result` goldens round-trip through
//! their typed params with unknown fields kept, the builders say "not fetched
//! yet" and name a refusal's code, a relation names its two revisions, only a
//! full commit id passes as one, and the grant is its own manifest
//! declaration: prompted for at install, never implied by `data.read` or
//! `sessions.read`, denied to a shared-tier context and absent for another
//! tenant. Protocol 1.8 (RSF-M4): the prefixed query, the comparison and the
//! change notice goldens round-trip the same way, and a comparison names its
//! heads or a branch prefix, never both or neither.

mod common;

use ah_plugin_protocol::capabilities::{
    CallContext, Capability, CapabilityBroker, CapabilityError, CapabilityGrants, TenantId,
};
use ah_plugin_protocol::marketplace::requested_capabilities;
use ah_plugin_protocol::messages::Message;
use ah_plugin_protocol::plugin_options::{declared_options, repository_url_values};
use ah_plugin_protocol::repositories::{
    CompareHead, REPOSITORIES_CHANGED_METHOD, REPOSITORIES_COMPARE_METHOD,
    REPOSITORIES_COMPARE_RESULT_METHOD, REPOSITORIES_ERROR_INVALID, REPOSITORIES_ERROR_LIMIT,
    REPOSITORIES_ERROR_NOT_GRANTED, REPOSITORIES_ERROR_SHARED_TIER, REPOSITORIES_QUERY_METHOD,
    REPOSITORIES_REGISTER_METHOD, REPOSITORIES_REGISTER_RESULT_METHOD, REPOSITORIES_RESULT_METHOD,
    RelationAnswer, RelationQuery, RepositoriesChangedParams, RepositoriesCompareParams,
    RepositoriesCompareResultParams, RepositoriesQueryParams, RepositoriesRegisterParams,
    RepositoriesRegisterResultParams, RepositoriesResultParams, check_branch_prefix,
    is_full_commit_id,
};
use serde_json::json;

#[test]
fn repositories_query_and_result_goldens_round_trip() {
    let golden = common::load_golden("repositories_query");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, REPOSITORIES_QUERY_METHOD);
    let query: RepositoriesQueryParams = msg.params_as().unwrap();
    assert_eq!(query.plugin, "promotion-monitor");
    assert_eq!(query.relations.len(), 2);
    assert_eq!(query.relations[0].revisions(), Ok(("agents", "dev")));
    assert_eq!(
        query.relations[1].revisions(),
        Ok(("dev", "3f2a9c41d0b7e65f8a1c2d3e4f5a6b7c8d9e0f12"))
    );
    assert!(query.extra.is_empty(), "every golden field is typed");
    assert_eq!(
        serde_json::to_value(Message::notification(REPOSITORIES_QUERY_METHOD, &query)).unwrap(),
        golden
    );

    let golden = common::load_golden("repositories_result");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, REPOSITORIES_RESULT_METHOD);
    let result: RepositoriesResultParams = msg.params_as().unwrap();
    assert_eq!(
        result.request_id, query.request_id,
        "the reply echoes the query"
    );
    assert_eq!(
        result.canonical.as_deref(),
        Some("github.com/metacraft-labs/nim-shm-queue")
    );
    assert_eq!(result.fetched, Some(true));
    let remotes = result.remotes.as_ref().expect("an answer carries remotes");
    assert_eq!(remotes.len(), 1);
    let remote = &remotes[0];
    assert_eq!(remote.state, "ok");
    assert_eq!(remote.branches.len(), 3);
    assert_eq!(remote.default_branch.as_deref(), Some("stable"));
    assert_eq!(remote.relations[0].ahead, Some(3));
    assert!(
        !remote.relations[1].known,
        "an unknown commit answers unknown"
    );
    assert_eq!(remote.relations[1].contains, None, "unknown is not false");
    assert!(result.error.is_none());
    assert!(remote.extra.is_empty() && remote.relations.iter().all(|r| r.extra.is_empty()));
    assert_eq!(
        serde_json::to_value(Message::notification(REPOSITORIES_RESULT_METHOD, &result)).unwrap(),
        golden
    );

    let golden = common::load_golden("repositories_result_refused");
    let refused: RepositoriesResultParams =
        serde_json::from_value(golden["params"].clone()).unwrap();
    assert!(refused.remotes.is_none() && refused.fetched.is_none());
    assert_eq!(
        refused.error.as_ref().map(|e| e.code.as_str()),
        Some(REPOSITORIES_ERROR_NOT_GRANTED)
    );
    assert_eq!(serde_json::to_value(&refused).unwrap(), golden["params"]);
}

#[test]
fn a_newer_minors_fields_are_kept() {
    let mut newer = common::load_golden("repositories_result")["params"].clone();
    newer["cursor"] = json!("next");
    newer["remotes"][0]["generation"] = json!(7);
    newer["remotes"][0]["relations"][0]["mergeBase"] = json!("abc");
    let result: RepositoriesResultParams = serde_json::from_value(newer.clone()).unwrap();
    assert_eq!(result.extra.get("cursor"), Some(&json!("next")));
    assert_eq!(serde_json::to_value(&result).unwrap(), newer);

    let mut query = common::load_golden("repositories_query")["params"].clone();
    query["branches"] = json!(false);
    query["relations"][0]["limit"] = json!(10);
    let parsed: RepositoriesQueryParams = serde_json::from_value(query.clone()).unwrap();
    assert_eq!(serde_json::to_value(&parsed).unwrap(), query);
}

#[test]
fn an_answer_says_not_fetched_yet_and_a_refusal_names_its_code() {
    let query: RepositoriesQueryParams =
        serde_json::from_value(common::load_golden("repositories_query")["params"].clone())
            .unwrap();
    let none = RepositoriesResultParams::answered(&query, "github.com/o/r", Vec::new());
    assert_eq!(
        serde_json::to_value(&none).unwrap(),
        json!({
            "requestId": query.request_id,
            "plugin": "promotion-monitor",
            "canonical": "github.com/o/r",
            "fetched": false,
            "remotes": [],
        }),
        "no remote of that form: not fetched yet, which is not an error"
    );

    let refused = RepositoriesResultParams::refused(
        "p:t1:3",
        "p",
        REPOSITORIES_ERROR_SHARED_TIER,
        "a shared-tier execution has no tenant",
    );
    assert_eq!(
        serde_json::to_value(&refused).unwrap(),
        json!({
            "requestId": "p:t1:3",
            "plugin": "p",
            "error": { "code": "shared-tier", "message": "a shared-tier execution has no tenant" },
        }),
        "no remotes, canonical or fetched on a refusal"
    );
}

#[test]
fn a_relation_names_its_two_revisions() {
    assert_eq!(
        RelationQuery::ahead_behind("a1", "b1").revisions(),
        Ok(("a1", "b1"))
    );
    assert_eq!(
        RelationQuery::contains("t", "c").revisions(),
        Ok(("t", "c"))
    );
    let mut missing = RelationQuery::contains("t", "c");
    missing.commit = None;
    assert!(missing.revisions().is_err());
    let mut empty = RelationQuery::ahead_behind("", "b");
    assert!(empty.revisions().is_err());
    empty.a = Some("x".repeat(256));
    assert!(empty.revisions().is_err(), "longer than 255 bytes");
    // An ahead-behind's revisions are `a` and `b`, not `tip` and `commit`.
    let mut crossed = RelationQuery::ahead_behind("a", "b");
    crossed.kind = "contains".into();
    assert!(crossed.revisions().is_err());
    let mut unknown = RelationQuery::ahead_behind("a", "b");
    unknown.kind = "merge-base".into();
    assert!(unknown.revisions().is_err());

    let answered = RelationAnswer::contains(&RelationQuery::contains("t", "c"), false);
    assert_eq!(
        serde_json::to_value(&answered).unwrap(),
        json!({ "kind": "contains", "tip": "t", "commit": "c", "known": true, "contains": false })
    );
}

#[test]
fn only_a_full_commit_id_passes_as_one() {
    assert!(is_full_commit_id(&"a".repeat(40)));
    assert!(is_full_commit_id(&"0123456789abcdefABCDEF".repeat(3)[..64]));
    for bad in [
        "",
        "main",
        &"a".repeat(39),
        &"a".repeat(41),
        &"g".repeat(40),
        "--output=/tmp/x00000000000000000000000000000",
        "HEAD~1",
    ] {
        assert!(!is_full_commit_id(bad), "{bad:?}");
    }
}

#[test]
fn repositories_read_is_its_own_explicit_grant() {
    let granted =
        |caps: serde_json::Value| CapabilityGrants::from_manifest(&caps).repositories_read;
    assert!(granted(json!({ "repositories": ["read"] })));
    // Not a boolean, not another verb, and never implied.
    assert!(!granted(json!({ "repositories": true })));
    assert!(!granted(json!({ "repositories": ["write"] })));
    assert!(!granted(
        json!({ "data": ["read"], "sessions": ["read"], "network": ["github.com"] })
    ));

    let mut b = CapabilityBroker::new();
    b.install_from_manifest(
        TenantId::new("t1"),
        "sessions-only",
        &json!({ "sessions": ["read"] }),
    );
    b.install_from_manifest(
        TenantId::new("t1"),
        "reader",
        &json!({ "repositories": ["read"] }),
    );
    b.install_shared_from_manifest("reader", &json!({ "repositories": ["read"] }));
    assert_eq!(
        b.authorize(
            &CallContext::new(TenantId::new("t1"), "sessions-only"),
            &Capability::RepositoriesRead
        ),
        Err(CapabilityError::NotGranted {
            plugin: "sessions-only".into(),
            capability: "repositories.read".into(),
        })
    );
    assert!(
        b.authorize(
            &CallContext::new(TenantId::new("t1"), "reader"),
            &Capability::RepositoriesRead
        )
        .is_ok()
    );
    assert!(matches!(
        b.authorize(
            &CallContext::shared("reader"),
            &Capability::RepositoriesRead
        ),
        Err(CapabilityError::SharedContextDeniedTenantResource { .. })
    ));
    assert!(matches!(
        b.authorize(
            &CallContext::new(TenantId::new("t2"), "reader"),
            &Capability::RepositoriesRead
        ),
        Err(CapabilityError::NotEnabledForTenant { .. })
    ));
}

#[test]
fn install_prompts_for_repositories_read_on_its_own() {
    assert_eq!(
        requested_capabilities(&json!({ "sessions": ["read"], "repositories": ["read"] })),
        ["sessions.read", "repositories.read"]
    );
    assert_eq!(
        requested_capabilities(&json!({ "data": ["read"] })),
        ["data.read"]
    );
}

#[test]
fn register_goldens_round_trip() {
    let golden = common::load_golden("repositories_register");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, REPOSITORIES_REGISTER_METHOD);
    let request: RepositoriesRegisterParams = msg.params_as().unwrap();
    assert!(request.extra.is_empty());
    assert_eq!(
        serde_json::to_value(Message::notification(
            REPOSITORIES_REGISTER_METHOD,
            &request
        ))
        .unwrap(),
        golden
    );
    let golden = common::load_golden("repositories_register_result");
    let result: RepositoriesRegisterResultParams =
        serde_json::from_value(golden["params"].clone()).unwrap();
    assert_eq!(golden["method"], REPOSITORIES_REGISTER_RESULT_METHOD);
    assert_eq!(
        result,
        RepositoriesRegisterResultParams::registered(
            &request,
            "github.com/metacraft-labs/nim-shm-queue"
        )
    );
    let golden = common::load_golden("repositories_register_result_refused");
    let refused: RepositoriesRegisterResultParams =
        serde_json::from_value(golden["params"].clone()).unwrap();
    assert!(refused.canonical.is_none());
    assert_eq!(
        refused.error.as_ref().map(|e| e.code.as_str()),
        Some(REPOSITORIES_ERROR_LIMIT)
    );
    assert!(
        refused.error.unwrap().message.contains("200"),
        "names the limit"
    );
}

/// The operator's marking (2026-11-30): the strings at the places of a `json`
/// option's schema that carry `format: repository-url`, nowhere else.
#[test]
fn only_fields_marked_repository_url_name_repositories() {
    let manifest = json!({ "options": [
        { "key": "repos", "type": "json", "schema": {
            "type": "array", "items": { "type": "string", "format": "repository-url" } } },
        { "key": "campaigns", "type": "json", "schema": {
            "type": "object",
            "properties": { "home": { "type": "string", "format": "repository-url" } },
            "additionalProperties": { "type": "array",
                "items": { "type": "string", "format": "repository-url" } } } },
        { "key": "pinned", "type": "json", "schema": {
            "type": "array", "prefixItems": [{ "type": "string", "format": "repository-url" }],
            "items": { "type": "string" } } },
        { "key": "patterned", "type": "json", "schema": {
            "type": "object",
            "patternProperties": { "^r": { "type": "string", "format": "repository-url" } } } },
        { "key": "unmarked", "type": "json", "schema": { "type": "array", "items": { "type": "string" } } },
        { "key": "plain", "type": "string" },
    ]});
    let decls = declared_options("p", &manifest).unwrap();
    let urls = |key: &str, value: serde_json::Value| {
        let decl = decls.iter().find(|d| d.key == key).unwrap();
        repository_url_values(decl, &value)
    };
    assert_eq!(
        urls("repos", json!(["https://h/a", "git@h:b"])),
        ["https://h/a", "git@h:b"]
    );
    // The object's key order is serde_json's map order: sorted by default,
    // insertion order when a crate built alongside enables its
    // `preserve_order` feature (schemars does, for several workspace
    // crates), so the order is not asserted; the core collects the
    // canonical forms into a set anyway.
    let mut campaigns = urls(
        "campaigns",
        json!({ "home": "https://h/home", "c1": ["https://h/c"] }),
    );
    campaigns.sort();
    assert_eq!(campaigns, ["https://h/c", "https://h/home"]);
    assert_eq!(
        urls("pinned", json!(["https://h/first", "https://h/second"])),
        ["https://h/first"]
    );
    assert!(
        urls("patterned", json!({ "r1": "https://h/x" })).is_empty(),
        "not surely marked"
    );
    assert!(urls("unmarked", json!(["https://h/a"])).is_empty());
    assert!(
        urls("plain", json!("https://h/a")).is_empty(),
        "a string option has no schema"
    );
}

/// Protocol 1.8: each new golden parses into its typed params with nothing
/// left over, and serializes back byte-for-byte as the same JSON.
#[test]
fn the_1_8_goldens_round_trip() {
    let golden = common::load_golden("repositories_query_prefix");
    let query: RepositoriesQueryParams = serde_json::from_value(golden["params"].clone()).unwrap();
    assert_eq!(query.branch_prefix.as_deref(), Some("agents-to-dev-"));
    assert!(query.relations.is_empty() && query.extra.is_empty());
    assert_eq!(serde_json::to_value(&query).unwrap(), golden["params"]);

    let golden = common::load_golden("repositories_compare");
    let msg: Message = serde_json::from_value(golden.clone()).unwrap();
    assert_eq!(msg.method, REPOSITORIES_COMPARE_METHOD);
    let compare: RepositoriesCompareParams = msg.params_as().unwrap();
    assert_eq!(compare.base, "dev");
    assert_eq!(compare.check(), Ok(()));
    assert!(compare.extra.is_empty());
    assert_eq!(
        serde_json::to_value(Message::notification(REPOSITORIES_COMPARE_METHOD, &compare)).unwrap(),
        golden
    );

    let golden = common::load_golden("repositories_compare_result");
    assert_eq!(golden["method"], REPOSITORIES_COMPARE_RESULT_METHOD);
    let result: RepositoriesCompareResultParams =
        serde_json::from_value(golden["params"].clone()).unwrap();
    assert_eq!(
        result.request_id, compare.request_id,
        "the reply echoes the request"
    );
    let remote = &result.remotes.as_ref().expect("an answer carries remotes")[0];
    assert_eq!(
        remote.heads,
        [
            CompareHead::known(
                "agents-to-dev-2026-11-30",
                4,
                0,
                "2026-11-30T17:42:10+02:00".into()
            ),
            CompareHead::unknown("agents-to-dev-2026-12-01"),
        ]
    );
    assert!(!remote.truncated);
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        golden["params"],
        "unknown is neither ahead, behind nor a date"
    );
    let built = RepositoriesCompareResultParams::answered(
        &compare,
        "github.com/metacraft-labs/nim-shm-queue",
        true,
        result.remotes.clone().unwrap(),
    );
    assert_eq!(built, result);

    let golden = common::load_golden("repositories_compare_result_refused");
    let refused: RepositoriesCompareResultParams =
        serde_json::from_value(golden["params"].clone()).unwrap();
    assert!(refused.remotes.is_none() && refused.fetched.is_none() && refused.canonical.is_none());
    assert_eq!(
        refused.error.as_ref().map(|e| e.code.as_str()),
        Some(REPOSITORIES_ERROR_INVALID)
    );
    assert_eq!(serde_json::to_value(&refused).unwrap(), golden["params"]);

    let golden = common::load_golden("repositories_changed");
    assert_eq!(golden["method"], REPOSITORIES_CHANGED_METHOD);
    let changed: RepositoriesChangedParams =
        serde_json::from_value(golden["params"].clone()).unwrap();
    assert_eq!(changed.generation, 42);
    assert_eq!(changed.branches.len(), 2);
    assert_eq!(
        changed.branches[0].old, None,
        "a created branch has no old tip"
    );
    assert!(!changed.default_changed && changed.state.is_none());
    assert_eq!(serde_json::to_value(&changed).unwrap(), golden["params"]);
}

#[test]
fn a_comparison_names_its_heads_or_a_prefix() {
    let compare = |heads: Option<Vec<&str>>, prefix: Option<&str>, base: &str| {
        RepositoriesCompareParams {
            request_id: "r".into(),
            plugin: "p".into(),
            url: "https://h/o/r".into(),
            base: base.into(),
            heads: heads.map(|h| h.into_iter().map(String::from).collect()),
            branch_prefix: prefix.map(String::from),
            extra: Default::default(),
        }
        .check()
    };
    assert_eq!(compare(Some(vec!["a", "b"]), None, "main"), Ok(()));
    assert_eq!(compare(None, Some("agents-to-dev-"), "main"), Ok(()));
    assert_eq!(
        compare(Some(vec![]), None, "main"),
        Ok(()),
        "no heads asks for none"
    );
    assert!(compare(Some(vec!["a"]), Some("a"), "main").is_err(), "both");
    assert!(compare(None, None, "main").is_err(), "neither");
    assert!(
        compare(Some(vec!["a"; 65]), None, "main").is_err(),
        "65 heads"
    );
    assert_eq!(
        compare(Some(vec!["a"; 64]), None, "main"),
        Ok(()),
        "64 heads"
    );
    assert!(
        compare(Some(vec![""]), None, "main").is_err(),
        "an empty head"
    );
    assert!(compare(Some(vec!["a"]), None, "").is_err(), "an empty base");
    assert!(
        compare(None, Some(&"p".repeat(256)), "main").is_err(),
        "a long prefix"
    );
    assert_eq!(check_branch_prefix(&"p".repeat(255)), Ok(()));
    assert_eq!(
        check_branch_prefix(""),
        Ok(()),
        "the empty prefix matches every branch"
    );
}
