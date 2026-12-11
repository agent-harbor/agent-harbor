// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Claude's banked resets on the wire (`specs/3rd-Party-Agents/Claude-Code-Web.md`
//! § "Design: banked resets (CLD-M10, CLD-M11)": "The two calls and the two
//! routes" and "Claims (CLD-M11)"; CLD-AREQ17).
//!
//! Pinned here through the public API of `ah_claude_cloud::resets`: the
//! names `--read` and `--route` take and the query each usage read sends; the
//! ids a claim request keeps and sends; every `result` of a claim's answer,
//! read and named by its wire name; the answer's times, read as RFC 3339 or
//! as epoch seconds or milliseconds; and what the claim page script's
//! refusals and failures come to, whose page text reaches the outcome only as
//! word characters.
//!
//! # Mocks
//!
//! None: everything tested is pure. The claim answers and page-script
//! payloads are hand-made in the shapes the spec gives (the bundle's answer
//! schema, the usage runtime's `resetsClaim()` outcomes), with invented ids.

use ah_claude_cloud::resets::{
    ClaimAnswer, ClaimResult, ClaimSend, ResetClaimRequest, ResetsRoute, UsageRead, web_claim_of,
};
use serde_json::{Value, json};

/// An invented organization UUID.
const ORG: &str = "6f1c2b3a-4d5e-4f60-8a7b-9c0d1e2f3a4b";

/// The answer a claim's body reads as.
fn answer(body: Value) -> ClaimAnswer {
    ClaimAnswer::parse(&body.to_string()).expect("an answer that reads")
}

/// `--read` takes `plain`, `cedar_ember` or `at_wall`, and each read sends its
/// query: none for the plain read, `cedar_ember=1&skip_spend=1` for the
/// grants and `at_wall=1&skip_spend=1` at a limit (spec § The two calls and
/// the two routes; § Readings).
#[test]
fn each_usage_read_has_its_name_and_its_query() {
    for (read, name, query) in [
        (UsageRead::Plain, "plain", None),
        (
            UsageRead::CedarEmber,
            "cedar_ember",
            Some("cedar_ember=1&skip_spend=1"),
        ),
        (UsageRead::AtWall, "at_wall", Some("at_wall=1&skip_spend=1")),
    ] {
        assert_eq!(read.name(), name);
        assert_eq!(read.query(), query, "{name}");
        assert_eq!(UsageRead::parse(name), Some(read));
    }
    for unknown in ["", "cedar-ember", "AT_WALL"] {
        assert_eq!(UsageRead::parse(unknown), None, "{unknown}");
    }
}

/// `--route` takes `web` or `bearer`, and `web` is the default (spec § The
/// two calls and the two routes).
#[test]
fn routes_parse_by_name_and_web_is_the_default() {
    assert_eq!(ResetsRoute::DEFAULT, ResetsRoute::Web);
    for (route, name) in [(ResetsRoute::Web, "web"), (ResetsRoute::Bearer, "bearer")] {
        assert_eq!(route.name(), name);
        assert_eq!(ResetsRoute::parse(name), Some(route));
    }
    for unknown in ["", "Web", "cookie"] {
        assert_eq!(ResetsRoute::parse(unknown), None, "{unknown}");
    }
}

/// A claim request keeps the organization, grant and request ids it was
/// built with, the longest ones the bundle accepts included, and its body
/// names the program and both ids (spec § The two calls: `{"program":
/// "cedar_ember", "grant_id", "request_id"}`).
#[test]
fn a_claim_request_keeps_the_ids_it_was_built_with() {
    let grant = "full-reset-2611";
    let request_id = "0b6c4e3a-1f2d-4c5b-9a8e-7d6c5b4a3f21";
    let request =
        ResetClaimRequest::new(ORG, grant, request_id).expect("ids of the bundle's shapes");
    assert_eq!(request.organization_uuid(), ORG);
    assert_eq!(request.grant_id(), grant);
    assert_eq!(request.request_id(), request_id);
    assert_eq!(
        request.body(),
        json!({"program": "cedar_ember", "grant_id": grant, "request_id": request_id})
    );

    let longest = ResetClaimRequest::new(ORG, &"g".repeat(40), &"R".repeat(64))
        .expect("ids at their longest");
    assert_eq!(longest.grant_id(), "g".repeat(40));
    assert_eq!(longest.request_id(), "R".repeat(64));
}

/// Every `result` the bundle knows reads as its own outcome and is named by
/// its wire name; any other value is kept, cut to 40 characters, as
/// unrecognized and named `unrecognized` (spec § The two calls: "`result` is
/// `reset`, `already_used`, `not_limited`, `cooldown`, `ineligible` or
/// `unavailable`").
#[test]
fn every_claim_result_reads_and_is_named_by_its_wire_name() {
    for (name, result) in [
        ("reset", ClaimResult::Reset),
        ("already_used", ClaimResult::AlreadyUsed),
        ("not_limited", ClaimResult::NotLimited),
        ("cooldown", ClaimResult::Cooldown),
        ("ineligible", ClaimResult::Ineligible),
        ("unavailable", ClaimResult::Unavailable),
    ] {
        let read = answer(json!({"result": name}));
        assert_eq!(read.result, result, "{name}");
        assert_eq!(read.result.as_str(), name);
    }
    let novel = answer(json!({"result": "x".repeat(50)}));
    assert_eq!(novel.result, ClaimResult::Unrecognized("x".repeat(40)));
    assert_eq!(novel.result.as_str(), "unrecognized");
}

/// A claim answer's `weekly_resets_at` and `cooldown_until` read as RFC 3339
/// or as epoch seconds or milliseconds, in Unix milliseconds; a value of
/// another shape is no time (spec § The two calls and the two routes,
/// "`weekly_resets_at` and `cooldown_until`").
#[test]
fn answer_times_read_as_rfc3339_or_epoch_seconds_or_milliseconds() {
    // 2026-12-12T00:00:00Z.
    let midnight_ms: i64 = 1_797_033_600_000;
    let read = answer(json!({
        "result": "reset",
        "weekly_resets_at": "2026-12-12T00:00:00Z",
        "cooldown_until": 1_797_033_600
    }));
    assert_eq!(read.weekly_resets_at_ms, Some(midnight_ms));
    assert_eq!(read.cooldown_until_ms, Some(midnight_ms));

    let read = answer(json!({
        "result": "cooldown",
        "weekly_resets_at": "2026-12-12T01:00:00+01:00",
        "cooldown_until": "1797033600123"
    }));
    assert_eq!(read.weekly_resets_at_ms, Some(midnight_ms));
    assert_eq!(read.cooldown_until_ms, Some(midnight_ms + 123));

    let read = answer(json!({
        "result": "cooldown",
        "weekly_resets_at": "next week",
        "cooldown_until": null
    }));
    assert_eq!(read.weekly_resets_at_ms, None);
    assert_eq!(read.cooldown_until_ms, None);
}

/// What the claim page script's `not_sent` and `unknown` answers come to
/// (spec § Claims: a failure before the page reached the `POST` is a
/// refusal, nothing sent; any other failure of the page script is an unknown
/// outcome). The page's reason or code reaches the outcome only as up to 40
/// characters of `[A-Za-z0-9_]`, so page text puts no punctuation, markup or
/// line break into the message the claim log keeps.
#[test]
fn page_script_reasons_reach_the_outcome_only_as_word_characters() {
    let outcome = |payload: Value| web_claim_of(Ok(&payload));
    let refused = |message: &str| ClaimSend::Refused {
        status: 0,
        message: message.to_owned(),
    };
    assert_eq!(
        outcome(json!({"outcome": "not_sent", "reason": "signed_out"})),
        refused("not sent: signed_out")
    );
    assert_eq!(
        outcome(json!({"outcome": "not_sent", "reason": "org lookup\nfailed: <b>403</b>"})),
        refused("not sent: orglookupfailedb403b")
    );
    assert_eq!(
        outcome(json!({"outcome": "not_sent", "reason": "a_".repeat(30)})),
        refused(&format!("not sent: {}", "a_".repeat(20)))
    );
    assert_eq!(
        outcome(json!({"outcome": "not_sent"})),
        refused("not sent: unspecified")
    );
    assert_eq!(
        outcome(json!({"outcome": "unknown", "code": "fetch_failed"})),
        ClaimSend::Unknown {
            detail: "the page script answered fetch_failed".to_owned()
        }
    );
}
