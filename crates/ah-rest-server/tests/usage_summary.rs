// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// Test code may print the path of its log on failure (Logging Guidelines).
#![allow(clippy::disallowed_methods)]

//! `GET /api/v1/sessions/{id}/usage-summary` (`specs/REST-Service/API.md`
//! § Session Usage Summary; milestone M12a of
//! `milestones/2026-11-04-Status-Row-And-Cost-Meter.milestones.org`): the
//! cost in both figures, the spending rate and its history, `N% ctx` and the
//! compactions, over replayed usage records, against a real server.
//!
//! The records reach the server the ways the product's do: as the remote
//! proxy posts them (`POST /api/v1/llm-proxy/usage`) and as a device's
//! recorder uploads them to the session's `events.ahr`. Nothing is mocked;
//! see `usage_summary_fixture` for the server, the records and the literal
//! figures, which are computed outside the code under test and equal the
//! ones the TUI test asserts.
//!
//! The authorization cases: the user the records are bound to reads; another
//! caller, another tenant and a session that does not exist get `404`; no
//! credential is `401`; a shared view gets `404`.

mod usage_summary_fixture;

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use ah_rest_server::ServerConfig;
use ah_rest_server::config::{AcpConfig, DeploymentMode};
use ah_rest_server::test_harness::rest_harness::RestHarness;
use ah_rest_server::test_harness::test_controller::TestTaskController;
use reqwest::StatusCode;
use serde_json::{Value, json};
use usage_summary_fixture::*;

fn rows(summary: &Value, group: &str) -> HashMap<String, (u64, u64, u64)> {
    summary["cost"][group]
        .as_array()
        .unwrap_or_else(|| panic!("cost.{group} in {summary}"))
        .iter()
        .map(|row| {
            (
                row["key"].as_str().expect("key").to_string(),
                (
                    row["apiEquivalentMicroUsd"].as_u64().expect("api"),
                    row["realMicroUsd"].as_u64().expect("real"),
                    row["requests"].as_u64().expect("requests"),
                ),
            )
        })
        .collect()
}

/// The figures every source of the replayed session must show: both totals
/// (an API-key session has an exact real cost, so no `~`), the breakdowns,
/// the rate, the context and the compactions.
fn assert_replayed_session_figures(summary: &Value, now_before: u64) {
    let now_after = now_ms();
    assert_eq!(summary["usageSource"], json!(true), "{summary}");
    assert_eq!(
        summary["requests"],
        json!(8),
        "eight distinct requests: {summary}"
    );
    assert_eq!(
        summary["partial"],
        json!(false),
        "the transcript copy is a superseded duplicate"
    );
    assert_eq!(summary["estimated"], json!(false));
    assert_eq!(summary["unpricedRequests"], json!(0));
    assert_eq!(summary["priceTableVersion"], json!(price_table_version()));
    let as_of = summary["asOfMs"].as_u64().expect("asOfMs");
    assert!(
        (now_before..=now_after).contains(&as_of),
        "asOfMs {as_of} is the server's clock in [{now_before}, {now_after}]"
    );

    assert_eq!(
        cost_of(summary, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD
    );
    assert_eq!(cost_of(summary, "realMicroUsd"), EXPECTED_TOTAL_MICRO_USD);
    assert_eq!(summary["cost"]["realApproximate"], json!(false));
    assert_eq!(cost_of(summary, "requestsWithoutReal"), 0);
    assert_eq!(cost_of(summary, "providerReportedMicroUsd"), 0);
    assert!(
        summary["cost"].get("lineage").is_none(),
        "the server holds no lineage: {summary}"
    );

    let by_model = rows(summary, "byModel");
    assert_eq!(
        by_model["claude-opus-5-5"],
        (EXPECTED_OPUS_MICRO_USD, EXPECTED_OPUS_MICRO_USD, 6)
    );
    assert_eq!(by_model["claude-sonnet-5-5"].0, EXPECTED_SUBAGENT_MICRO_USD);
    assert_eq!(by_model["claude-haiku-4-5"].0, EXPECTED_AUXILIARY_MICRO_USD);
    let by_role = rows(summary, "byRole");
    assert_eq!(
        by_role["main"],
        (EXPECTED_MAIN_MICRO_USD, EXPECTED_MAIN_MICRO_USD, 5)
    );
    assert_eq!(by_role["subagent"].0, EXPECTED_SUBAGENT_MICRO_USD);
    assert_eq!(by_role["compaction"].0, EXPECTED_COMPACTION_MICRO_USD);
    assert_eq!(by_role["auxiliary"].0, EXPECTED_AUXILIARY_MICRO_USD);
    let by_account = rows(summary, "byAccount");
    assert_eq!(by_account.len(), 1, "{summary}");
    assert_eq!(by_account["work-api"].0, EXPECTED_TOTAL_MICRO_USD);
    assert_eq!(by_account["work-api"].2, 8);
    let kinds = &summary["cost"]["byKind"];
    let [input, read, w5, w1, output] = EXPECTED_BY_KIND_MICRO_USD;
    assert_eq!(kinds["uncachedInput"], json!(input));
    assert_eq!(kinds["cacheRead"], json!(read));
    assert_eq!(kinds["cacheWrite5m"], json!(w5));
    assert_eq!(kinds["cacheWrite1h"], json!(w1));
    assert_eq!(kinds["cacheWriteDefault"], json!(0));
    assert_eq!(kinds["output"], json!(output));
    assert_eq!(kinds["webSearch"], json!(0));
    assert_eq!(
        summary["cost"]["byBasis"],
        json!({"apiKey": 8, "planWithoutEstimate": 0, "unknown": 0, "planEstimate": 0})
    );

    // Only req_06, req_07 and req_08 are inside the 5-minute window, whole.
    let rate = &summary["rate"];
    assert_eq!(rate["windowMinutes"], json!(5));
    assert_eq!(
        rate["apiEquivalentMicroUsdPerHour"],
        json!(EXPECTED_RATE_MICRO_USD_PER_HOUR)
    );
    assert_eq!(
        rate["realMicroUsdPerHour"],
        json!(EXPECTED_RATE_MICRO_USD_PER_HOUR)
    );
    // The history: one bucket per minute from the first request's minute,
    // both figures of one length, and its buckets' cost is the session's
    // (each bucket is a minute's cost per hour).
    let history = |figure: &str| -> Vec<u64> {
        rate["history"][figure]
            .as_array()
            .unwrap_or_else(|| panic!("rate.history.{figure} in {summary}"))
            .iter()
            .map(|value| value.as_u64().expect("bucket"))
            .collect()
    };
    let api = history("apiEquivalentMicroUsdPerHour");
    assert_eq!(api, history("realMicroUsdPerHour"));
    assert!(api.len() >= 10, "ten minutes of history at least: {api:?}");
    let spent: u64 = api.iter().sum::<u64>() / 60;
    assert!(
        spent.abs_diff(EXPECTED_TOTAL_MICRO_USD) <= 20,
        "the buckets add up to the total: {spent} vs {EXPECTED_TOTAL_MICRO_USD}"
    );

    // The last main request is req_08, across the subagent call (req_02), the
    // `/clear` and the compaction.
    let context = &summary["context"];
    assert_eq!(context["requestId"], json!("req_08"), "{summary}");
    assert_eq!(context["model"], json!("claude-opus-5-5"));
    assert_eq!(context["percent"], json!(EXPECTED_CONTEXT_PERCENT));
    assert_eq!(context["tokens"], json!(EXPECTED_CONTEXT_TOKENS));
    assert_eq!(
        context["window"],
        json!({"tokens": EXPECTED_WINDOW_TOKENS, "source": "catalog"})
    );
    assert_eq!(context["estimated"], json!(false));
    assert_eq!(context["uncachedInputTokens"], json!(300));
    assert_eq!(context["cacheReadTokens"], json!(30_000));
    assert_eq!(context["cacheWrite5mTokens"], json!(2_000));
    assert_eq!(context["cacheWrite1hTokens"], json!(0));
    assert_eq!(context["cacheWriteDefaultTokens"], json!(0));
    assert_eq!(context["outputTokens"], json!(1_100));
    let compactions = context["compactions"].as_array().expect("compactions");
    assert_eq!(compactions.len(), 1, "{summary}");
    assert_eq!(compactions[0]["requestId"], json!("req_05"));
    assert_eq!(
        compactions[0]["beforePercent"],
        json!(EXPECTED_COMPACTION_BEFORE_PERCENT)
    );
    assert_eq!(
        compactions[0]["afterPercent"],
        json!(EXPECTED_COMPACTION_AFTER_PERCENT)
    );
}

/// Both figures, the rate and its history, `context.percent` and the
/// compactions over the replayed session as the remote proxy posts it, with a
/// transcript copy and a retry among the records.
#[tokio::test(flavor = "multi_thread")]
async fn the_summary_of_a_replayed_session_posted_by_the_proxy() {
    let mut log = TestLog::new("the_summary_of_a_replayed_session_posted_by_the_proxy");
    let env = Env::start(None).await;
    let session = "ses-proxy-replay";
    let anchor = now_ms();
    let records = resumed_session(anchor);
    // Vacuity guard: ten records are posted (and the announcement), and the
    // summary below still counts eight requests.
    assert_eq!(records.len(), 10);
    assert_eq!(env.post_usage(session, &records).await, 11);

    let before = now_ms();
    let summary = env.summary_ok(session).await;
    log.line(summary.to_string());
    assert_replayed_session_figures(&summary, before);
    assert_eq!(summary["sessionId"], json!(session));

    // Negative control: a replayed request counted twice does not change
    // the total, the requests or the context.
    env.post_usage(session, &records).await;
    let again = env.summary_ok(session).await;
    assert_eq!(again["requests"], json!(8));
    assert_eq!(
        cost_of(&again, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD
    );
    assert_eq!(again["context"]["requestId"], json!("req_08"));
}

/// Negative control: a subagent request that completes last does not change
/// `context.percent`, which follows the last main request; its cost is added.
#[tokio::test(flavor = "multi_thread")]
async fn a_subagent_request_last_does_not_change_the_context_percent() {
    let env = Env::start(None).await;
    let session = "ses-subagent-last";
    let anchor = now_ms();
    env.post_usage(session, &resumed_session(anchor)).await;
    // A huge subagent request (a full 200k-token window on a small model)
    // completing after every main one.
    let subagent = usage_event(
        "req_sub_last",
        "subagent",
        "claude-haiku-4-5",
        [190_000, 0, 0, 0, 5_000],
        (anchor - 10_000, anchor - 5_000),
    );
    env.post_usage(session, &[subagent]).await;
    let summary = env.summary_ok(session).await;
    assert_eq!(
        summary["requests"],
        json!(9),
        "the subagent request is counted"
    );
    assert!(cost_of(&summary, "apiEquivalentMicroUsd") > EXPECTED_TOTAL_MICRO_USD);
    assert_eq!(
        summary["context"]["requestId"],
        json!("req_08"),
        "{summary}"
    );
    assert_eq!(
        summary["context"]["percent"],
        json!(EXPECTED_CONTEXT_PERCENT)
    );
    assert_eq!(summary["context"]["tokens"], json!(EXPECTED_CONTEXT_TOKENS));
}

/// A request served on a subscription plan whose account has no priced plan
/// (this server lists no plan worth) has no real cost: the real figure uses
/// its API-equivalent cost and carries the `~` mark.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_request_makes_the_real_figure_approximate() {
    let env = Env::start(None).await;
    let session = "ses-plan";
    let anchor = now_ms();
    env.post_usage(session, &resumed_session(anchor)).await;
    env.post_usage(session, &[subscription_request(anchor)]).await;
    let summary = env.summary_ok(session).await;
    // 100_000 output tokens of opus-5-5 at 20 USD per million.
    let plan_micro = 2_000_000;
    let total = EXPECTED_TOTAL_MICRO_USD + plan_micro;
    assert_eq!(
        cost_of(&summary, "apiEquivalentMicroUsd"),
        total,
        "{summary}"
    );
    assert_eq!(
        cost_of(&summary, "realMicroUsd"),
        total,
        "its API-equivalent cost stands in"
    );
    assert_eq!(summary["cost"]["realApproximate"], json!(true), "{summary}");
    assert_eq!(cost_of(&summary, "requestsWithoutReal"), 1);
    assert_eq!(
        summary["cost"]["byBasis"],
        json!({"apiKey": 8, "planWithoutEstimate": 1, "unknown": 0, "planEstimate": 0})
    );
    let by_account = rows(&summary, "byAccount");
    assert_eq!(by_account["max-plan"], (plan_micro, plan_micro, 1));
}

/// A request served on a subscription plan whose account the organization's
/// plan-worth listing prices (operator decision of 2026-11-23,
/// `specs/Credentials-Management.md` § Plan cost) has its plan cost as its
/// real cost, counted in `byBasis.planEstimate`, and no `~`. The record names
/// its account by its registry name (`max-plan`), the listing by its id
/// (`claude:max-plan`) with that name.
///
/// The listing is stored in the server's plan-worth cache (`AppState::plan_worth`)
/// instead of computed from seeded accounts and readings: its computation is
/// covered by `account_limits::plan_worth`'s unit tests and by
/// `e2e_plan_worth_lists_the_priced_claude_plan_over_rest`, and this case needs
/// a `K` chosen in advance so the plan cost is known.
#[tokio::test(flavor = "multi_thread")]
async fn a_plan_request_on_a_priced_plan_is_counted_as_a_plan_estimate() {
    let env = Env::start(None).await;
    let session = "ses-plan-priced";
    let anchor = now_ms();
    env.post_usage(session, &resumed_session(anchor)).await;
    env.post_usage(session, &[subscription_request(anchor)]).await;
    env.state.plan_worth.store(
        "00000000-0000-0000-0000-000000000000",
        ah_rest_api_contract::PlanWorthList {
            now_ms: anchor as i64,
            rows: vec![ah_rest_api_contract::PlanWorthRow {
                account_id: "claude:max-plan".into(),
                account_name: "max-plan".into(),
                provider: "anthropic".into(),
                plan: "claude-max".into(),
                assumed_tier: true,
                mapping_source: "operator decision, 2026-11-15".into(),
                model_class: "opus".into(),
                mode: "standard".into(),
                window: "weekly".into(),
                // $100 a month: 100 / (30.45 / 7) a week.
                plan_price_usd_month: 100.0,
                k_usd: 800.0,
                k_interval_90_usd: (500.0, 1_300.0),
                state: "prior".into(),
                unrescaled: true,
                prior_derived: false,
                observations: 0,
                worth_month_usd: 800.0 * 30.45 / 7.0,
                worth_per_dollar: Some(800.0 * 30.45 / 7.0 / 100.0),
            }],
        },
    );
    let summary = env.summary_ok(session).await;
    // 100_000 output tokens of opus-5-5 at 20 USD per million: 2 USD, a
    // 1/400 share of K = 800, times the price of a week.
    let plan_micro = 2_000_000;
    let real_plan_micro = (2.0 / 800.0 * (100.0 / (30.45 / 7.0)) * 1e6_f64).round() as u64;
    assert_eq!(
        cost_of(&summary, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD + plan_micro,
        "{summary}"
    );
    // The total is rounded once from the sum of the dollars: within a
    // millionth of the sum of the rounded parts.
    let real = cost_of(&summary, "realMicroUsd");
    assert!(
        real.abs_diff(EXPECTED_TOTAL_MICRO_USD + real_plan_micro) <= 1,
        "{real}: {summary}"
    );
    assert_eq!(
        summary["cost"]["realApproximate"],
        json!(false),
        "{summary}"
    );
    assert_eq!(cost_of(&summary, "requestsWithoutReal"), 0);
    assert_eq!(
        summary["cost"]["byBasis"],
        json!({"apiKey": 8, "planWithoutEstimate": 0, "unknown": 0, "planEstimate": 1})
    );
    let by_account = rows(&summary, "byAccount");
    assert_eq!(by_account["max-plan"], (plan_micro, real_plan_micro, 1));
}

/// The same records read from the session's `events.ahr` (a session with a
/// row, whose device uploads its recording) give the same figures as the
/// proxy's, and records present in both sources are counted once.
#[tokio::test(flavor = "multi_thread")]
async fn the_summary_reads_the_recording_and_counts_a_request_in_both_sources_once() {
    let mut log =
        TestLog::new("the_summary_reads_the_recording_and_counts_a_request_in_both_sources_once");
    let env = Env::start(None).await;
    let session = env.create_session("alice").await;
    let anchor = now_ms();
    let records = resumed_session(anchor);
    env.append_usage(&session, &records).await;

    let before = now_ms();
    let summary = env.summary_ok(&session).await;
    log.line(summary.to_string());
    assert_replayed_session_figures(&summary, before);

    // The proxy posts the same requests to the hub: still eight.
    env.post_usage(&session, &records).await;
    let both = env.summary_ok(&session).await;
    assert_eq!(both["requests"], json!(8), "{both}");
    assert_eq!(
        cost_of(&both, "apiEquivalentMicroUsd"),
        EXPECTED_TOTAL_MICRO_USD
    );
}

/// Negative control: a session with no usage source has `usageSource` false
/// and no cost or context; a session a proxy announced before its first
/// record has `usageSource` true, zero requests and no context (`0% ctx`).
#[tokio::test(flavor = "multi_thread")]
async fn a_session_without_a_usage_source_says_so() {
    let env = Env::start(None).await;
    let plain = env.create_session("alice").await;
    let summary = env.summary_ok(&plain).await;
    assert_eq!(summary["usageSource"], json!(false), "{summary}");
    assert_eq!(summary["requests"], json!(0));
    assert_eq!(cost_of(&summary, "apiEquivalentMicroUsd"), 0);
    assert_eq!(cost_of(&summary, "realMicroUsd"), 0);
    assert_eq!(summary["cost"]["realApproximate"], json!(false));
    assert!(summary.get("context").is_none(), "{summary}");
    assert_eq!(summary["rate"]["apiEquivalentMicroUsdPerHour"], json!(0));

    let announced = "ses-announced";
    assert_eq!(env.post_usage(announced, &[]).await, 1);
    let summary = env.summary_ok(announced).await;
    assert_eq!(summary["usageSource"], json!(true), "{summary}");
    assert_eq!(summary["requests"], json!(0));
    assert!(
        summary.get("context").is_none(),
        "no main request yet: {summary}"
    );
}

/// Authorization: the user the proxy's records are bound to reads; another
/// caller and a session that does not exist get `404`; no credential is
/// `401`; a shared view gets `404`.
#[tokio::test(flavor = "multi_thread")]
async fn only_the_user_the_records_are_bound_to_reads_the_summary() {
    let env = Env::start(None).await;
    let session = "ses-bound-to-alice";
    env.post_usage(session, &resumed_session(now_ms())).await;
    let alice = Env::auth(&env.alice_key);
    let bob = Env::auth(&env.bob_key);

    let (status, body) = env.summary(session, Some(&alice)).await;
    assert_eq!(status, StatusCode::OK, "the owner reads: {body}");
    assert_eq!(body["requests"], json!(8), "vacuity guard: it has records");
    let (status, body) = env.summary(session, Some(&bob)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "another user: {body}");
    let (status, _) = env.summary("ses-nobody-announced", Some(&alice)).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a session that does not exist"
    );
    let (status, _) = env.summary(session, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential");
    let response = env
        .client
        .get(env.url(&format!(
            "/api/v1/sessions/{session}/usage-summary?view=shared"
        )))
        .header("authorization", &alice)
        .send()
        .await
        .expect("shared view");
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "a shared view gets none"
    );
    // The error body says nothing of the records.
    let text = response.text().await.expect("body");
    assert!(
        !text.contains("req_0") && !text.contains("work-api"),
        "{text}"
    );
}

/// A session with a row, launched by alice, whose proxy records are bound to
/// alice: the summary and the stream follow the session event stream's
/// admission. The launcher reads them; no credential is `401`; a shared view
/// (`?view=shared`, `?st=`) gets `404`; a missing session gets `404`; and
/// another user is decided as the event stream decides them and gets no record
/// the event stream does not carry to them.
#[tokio::test(flavor = "multi_thread")]
async fn a_session_with_a_row_is_read_by_its_launcher_alone() {
    let env = Env::start(None).await;
    let session = env.create_session("alice").await;
    env.post_usage(&session, &resumed_session(now_ms())).await;
    let alice = Env::auth(&env.alice_key);
    let bob = Env::auth(&env.bob_key);

    let (status, body) = env.summary(&session, Some(&alice)).await;
    assert_eq!(status, StatusCode::OK, "the launcher reads: {body}");
    assert_eq!(body["requests"], json!(8), "vacuity guard: it has records");
    // Each share is the TUI's: the part over the occupied tokens, whole percent, rounded
    // half up (`occupancy_percent`), so the shares are checked against the counts.
    let context = &body["context"];
    let tokens = context["tokens"].as_u64().expect("the occupied tokens");
    assert!(
        tokens > 0,
        "vacuity guard: the context is measured: {context}"
    );
    let share = |part: u64| (part * 100 + tokens / 2) / tokens;
    let count = |field: &str| context[field].as_u64().expect(field);
    let written = count("cacheWrite5mTokens")
        + count("cacheWrite1hTokens")
        + count("cacheWriteDefaultTokens");
    assert_eq!(
        context["cacheReadPercent"].as_u64(),
        Some(share(count("cacheReadTokens")))
    );
    assert_eq!(context["cacheWritePercent"].as_u64(), Some(share(written)));
    assert_eq!(
        context["uncachedInputPercent"].as_u64(),
        Some(share(count("uncachedInputTokens")))
    );
    assert_eq!(
        context["outputPercent"].as_u64(),
        Some(share(count("outputTokens")))
    );
    assert!(env.open_stream(&session, Some(&alice), &[]).await.is_ok());

    let (status, _) = env.summary(&session, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no credential");
    assert_eq!(
        env.open_stream(&session, None, &[]).await.err(),
        Some(StatusCode::UNAUTHORIZED)
    );
    // The stream is the session's watch at its detail level (M12a: the usage-summary
    // stream was removed and its assertions moved here).
    for query in ["view=shared", "st=anything", "view=shared&st=anything"] {
        for (path, level) in [("usage-summary", ""), ("watch", "level=detail&")] {
            let response = env
                .client
                .get(env.url(&format!("/api/v1/sessions/{session}/{path}?{level}{query}")))
                .header("authorization", &alice)
                .send()
                .await
                .expect("shared view");
            assert_eq!(
                response.status(),
                StatusCode::NOT_FOUND,
                "{path}?{level}{query}: a shared view gets none"
            );
            let text = response.text().await.expect("body");
            assert!(
                !text.contains("req_0") && !text.contains("work-api"),
                "{text}"
            );
        }
    }
    let (status, _) = env.summary("ses-with-no-row-and-no-binding", Some(&alice)).await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a session that does not exist"
    );

    // Another user is decided by the session's own rules, the ones the event
    // stream applies, and gets nothing the event stream does not give them:
    // refused there, `404` here on both routes; admitted there, the same
    // records (the launcher's) here and no others.
    let bob_events = env
        .open_sse(
            &format!("/api/v1/sessions/{session}/events"),
            Some(&bob),
            &[],
        )
        .await;
    let (status, body) = env.summary(&session, Some(&bob)).await;
    match bob_events {
        Err(refused) => {
            assert_eq!(refused, StatusCode::NOT_FOUND);
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            assert_eq!(
                env.open_stream(&session, Some(&bob), &[]).await.err(),
                Some(StatusCode::NOT_FOUND)
            );
        }
        Ok(mut events) => {
            let carried = events
                .collect_for(Duration::from_secs(2))
                .await
                .iter()
                .filter(|item| matches!(item, Sse::Event { raw, .. } if raw.contains("llm_usage")))
                .count();
            assert_eq!(status, StatusCode::OK, "{body}");
            // The summary holds the records the event stream carries to bob,
            // none when it carries none.
            assert_eq!(
                body["requests"].as_u64().map(|n| n > 0),
                Some(carried > 0),
                "the summary and the event stream agree on bob's records: {carried}, {body}"
            );
            let mut stream = env.open_stream(&session, Some(&bob), &[]).await.expect("stream");
            let first = stream.next_summary(Duration::from_secs(2)).await;
            assert_eq!(first["requests"], body["requests"], "{first}");
        }
    }
}

/// The usage-summary stream's route is removed (M12a, the approved removal): its
/// frames are the session watch's detail level. Even the launcher, with a valid
/// credential, gets `404` on the old path.
#[tokio::test(flavor = "multi_thread")]
async fn the_usage_summary_stream_path_is_gone() {
    let env = Env::start(None).await;
    let session = env.create_session("alice").await;
    env.post_usage(&session, &resumed_session(now_ms())).await;
    let alice = Env::auth(&env.alice_key);
    let response = env
        .client
        .get(env.url(&format!("/api/v1/sessions/{session}/usage-summary/stream")))
        .header("authorization", &alice)
        .send()
        .await
        .expect("old path");
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "the removed route"
    );
}

fn tenant_jwt(secret: &str, user: &str, org: &str, role: &str) -> String {
    use jsonwebtoken::{EncodingKey, Header, encode};
    let claims = json!({
        "sub": user,
        "exp": (chrono::Utc::now() + chrono::Duration::hours(1)).timestamp(),
        "org_id": org,
        "roles": [role],
    });
    encode(
        &Header::default(),
        &claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .expect("encode the JWT")
}

/// Tenant isolation, as for the usage records: on a multi-tenant server a
/// member of one organization has the summary and the stream of the records
/// its device's proxy posted; another organization's owner, who holds a valid
/// credential, gets `404` on both routes and never learns the session exists.
#[tokio::test(flavor = "multi_thread")]
async fn another_tenant_gets_404_for_the_summary_and_the_stream() {
    use sha2::Digest as _;
    let secret = format!("tenant-secret-{}", uuid::Uuid::new_v4().simple());
    let config = ServerConfig {
        bind_addr: "127.0.0.1:0".parse().expect("bind addr"),
        jwt_secret: Some(secret.clone()),
        deployment_mode: DeploymentMode::MultiTenant,
        enable_cors: true,
        acp: AcpConfig {
            enabled: false,
            bind_addr: "127.0.0.1:0".parse().expect("acp addr"),
            ..AcpConfig::default()
        },
        ..ServerConfig::default()
    };
    let harness = RestHarness::start_with_config(Arc::new(TestTaskController::new()), config).await;
    let client = reqwest::Client::new();
    let org_a = uuid::Uuid::new_v4().to_string();
    let org_b = uuid::Uuid::new_v4().to_string();
    let owner_a = format!("Bearer {}", tenant_jwt(&secret, "owner-a", &org_a, "owner"));
    let member_a = format!("Bearer {}", tenant_jwt(&secret, "member-a", &org_a, "user"));
    let owner_b = format!("Bearer {}", tenant_jwt(&secret, "owner-b", &org_b, "owner"));
    let proxy = |path: &str| format!("{}/api/v1/llm-proxy{path}", harness.rest_url);
    let created = |response: reqwest::Response| async move {
        assert_eq!(response.status(), StatusCode::CREATED);
        response.json::<Value>().await.expect("JSON")
    };
    let service = created(
        client
            .post(proxy("/service-tokens"))
            .header("authorization", &owner_a)
            .json(&json!({"name": "usage-proxy", "scopes": ["llm-usage:write"]}))
            .send()
            .await
            .expect("service token"),
    )
    .await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let device = uuid::Uuid::new_v4().simple().to_string();
    let device_token = created(
        client
            .post(proxy("/device-tokens"))
            .header("authorization", &member_a)
            .json(&json!({"device_id": device}))
            .send()
            .await
            .expect("device token"),
    )
    .await["token"]
        .as_str()
        .expect("token")
        .to_string();
    let session = format!("ses-tenant-{}", uuid::Uuid::new_v4());
    let record = serde_json::to_value(usage_event(
        "req_t1",
        "main",
        "claude-opus-5-5",
        [1_000, 0, 0, 0, 1_000],
        (now_ms() - 20_000, now_ms() - 10_000),
    ))
    .expect("record");
    let digest = hex::encode(sha2::Sha256::digest(device_token.as_bytes()));
    let item = |with_record: bool| {
        let mut item = json!({
            "capture_session_id": "cs-1", "ah_session_id": session,
            "device_id": device, "token_sha256": digest,
        });
        if with_record {
            let mut record = record.clone();
            record["sessionId"] = json!(session);
            item["record"] = record;
        }
        item
    };
    let posted = client
        .post(proxy("/usage"))
        .header("authorization", format!("Bearer {service}"))
        .json(&json!({"items": [item(false), item(true)]}))
        .send()
        .await
        .expect("post usage");
    assert_eq!(posted.status(), StatusCode::OK);

    let summary_url = format!(
        "{}/api/v1/sessions/{session}/usage-summary",
        harness.rest_url
    );
    let get = |url: String, authorization: String| {
        let client = client.clone();
        async move {
            client
                .get(url)
                .header("authorization", authorization)
                .send()
                .await
                .expect("request")
        }
    };
    let own = get(summary_url.clone(), member_a.clone()).await;
    assert_eq!(
        own.status(),
        StatusCode::OK,
        "the member's device's session"
    );
    let own: Value = own.json().await.expect("summary JSON");
    assert_eq!(own["requests"], json!(1), "vacuity guard: it has a record");
    // 1_000 input at 4 and 1_000 output at 20 USD per million.
    assert_eq!(cost_of(&own, "apiEquivalentMicroUsd"), 24_000);
    // The stream is the session's watch at its detail level (M12a moved the
    // usage-summary stream's assertions there).
    let watch_url = format!(
        "{}/api/v1/sessions/{session}/watch?level=detail",
        harness.rest_url
    );
    for (route, label) in [(summary_url.clone(), "summary"), (watch_url, "stream")] {
        let other_tenant = get(route.clone(), owner_b.clone()).await;
        assert_eq!(
            other_tenant.status(),
            StatusCode::NOT_FOUND,
            "{label}: another tenant"
        );
        let text = other_tenant.text().await.expect("body");
        assert!(!text.contains("req_t1"), "{label}: {text}");
        let same_tenant_owner = get(route.clone(), owner_a.clone()).await;
        assert_eq!(
            same_tenant_owner.status(),
            StatusCode::NOT_FOUND,
            "{label}: another user of the same tenant (the records are bound to the member)"
        );
        let anonymous = client.get(route).send().await.expect("request");
        assert_eq!(
            anonymous.status(),
            StatusCode::UNAUTHORIZED,
            "{label}: no credential"
        );
    }
}
