// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Signal (a) of accounts with no 5-hour limit: the usage API body
//! (`specs/Account-Limits-Dashboard.md` § "Accounts with no 5-hour limit
//! (AL48, operator 2026-11-03)"; milestones AL48 and AL50 of
//! `milestones/2026-11-04-Account-Limits-Dashboard-Hub-and-Later.milestones.org`).
//!
//! Every AL48 body is the existing invented fixture
//! `fixtures/usage_bodies/anthropic.oauth_usage/v1.json` with members removed
//! or nulled: how a verified account's body really looks is unconfirmed (spec
//! Open Question 25), so no member or value beyond the fixture's is used.
//! AL50's limits-only bodies are invented in the `limits[]` entry shape of
//! that fixture. No
//! provider is called and nothing is mocked: the parser is a pure function.
//!
//! @spec specs/Account-Limits-Dashboard.md

use ah_account_limits::bodies::BodyWindow;
use ah_account_limits::headers::ObservedAccount;
use ah_account_limits::{
    FIVE_HOUR_LIMIT_API_SCOPE, LimitProvider, LimitSource, UsageEndpoint, WindowKind, WindowStatus,
    read_usage_reading,
};
use serde_json::{Value, json};

const NOW_MS: i64 = 1_792_800_000_000;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "fixtures/usage_bodies/anthropic.oauth_usage/v1.json"
    ))
    .expect("the fixture is JSON")
}

/// The fixture as a verified account's body might look: no `five_hour`
/// member and no `session` entry in `limits[]`.
fn verified_body() -> Value {
    let mut body = fixture();
    let members = body.as_object_mut().expect("an object");
    members.remove("five_hour");
    let limits = members["limits"].as_array_mut().expect("limits[]");
    limits.retain(|entry| entry["kind"] != "session");
    assert!(!limits.is_empty(), "the weekly_scoped entry stays");
    body
}

fn windows(body: &Value) -> Vec<BodyWindow> {
    read_usage_reading(
        UsageEndpoint::AnthropicOauthUsage,
        &serde_json::to_vec(body).expect("serialize"),
        NOW_MS,
    )
    .expect("the body reads")
    .windows
}

fn verdict(windows: &[BodyWindow]) -> Option<&str> {
    let markers: Vec<&BodyWindow> = windows
        .iter()
        .filter(|window| {
            window.window_kind == WindowKind::Other && window.scope == FIVE_HOUR_LIMIT_API_SCOPE
        })
        .collect();
    assert!(markers.len() <= 1, "one marker per body: {markers:#?}");
    markers.first().and_then(|marker| marker.label.as_deref())
}

#[test]
fn test_al48_a_body_without_the_five_hour_limit_reads_absent() {
    let read = windows(&verified_body());
    assert_eq!(verdict(&read), Some("absent"));
    assert!(
        !read.iter().any(|window| window.window_kind == WindowKind::Rolling5h),
        "no 5-hour window is invented"
    );
    // The weekly windows are recorded as before.
    assert!(
        read.iter()
            .any(|window| window.window_kind == WindowKind::Weekly && window.scope.is_empty())
    );
    // `five_hour: null` is read as missing.
    let mut null = verified_body();
    null["five_hour"] = Value::Null;
    assert_eq!(verdict(&windows(&null)), Some("absent"));
}

#[test]
fn test_al48_a_body_that_shows_the_five_hour_limit_reads_present() {
    // The fixture itself: a `five_hour` window and a `session` entry.
    assert_eq!(verdict(&windows(&fixture())), Some("present"));
    // The `session` entry alone (the `five_hour` member null).
    let mut session_only = fixture();
    session_only["five_hour"] = Value::Null;
    assert_eq!(verdict(&windows(&session_only)), Some("present"));
    // The `five_hour` member alone, idle (nothing used, no reset).
    let mut idle = verified_body();
    idle["five_hour"] = json!({"utilization": 0.0, "resets_at": null});
    assert_eq!(verdict(&windows(&idle)), Some("present"));
}

#[test]
fn test_al48_a_partial_or_unknown_body_is_no_evidence() {
    // No `limits[]`: the shape a body had before `limits[]` existed.
    let mut no_limits = verified_body();
    no_limits.as_object_mut().expect("an object").remove("limits");
    assert_eq!(verdict(&windows(&no_limits)), None);
    // No weekly reading: the body is not a reading of the account's limits.
    let mut no_weekly = verified_body();
    no_weekly["seven_day"] = Value::Null;
    assert_eq!(verdict(&windows(&no_weekly)), None);
    // A `five_hour` member that states nothing (neither a share nor a
    // reset): not missing, so not absent, and not a window, so not present.
    let mut empty = verified_body();
    empty["five_hour"] = json!({"utilization": null, "resets_at": null});
    assert_eq!(verdict(&windows(&empty)), None);
}

#[test]
fn test_al48_the_marker_is_recorded_with_the_bodys_source() {
    let marker = windows(&verified_body())
        .into_iter()
        .find(|window| window.scope == FIVE_HOUR_LIMIT_API_SCOPE)
        .expect("a marker");
    let account = ObservedAccount {
        account_id: "claude:fixture-al48".to_string(),
        agent: "claude".to_string(),
        limit_provider: LimitProvider::Anthropic,
    };
    let observation =
        marker.into_observation(&account, "device-al48", NOW_MS, LimitSource::ProviderApi);
    let values = observation.values;
    assert_eq!(values.window_kind, WindowKind::Other);
    assert_eq!(values.scope, FIVE_HOUR_LIMIT_API_SCOPE);
    assert_eq!(values.label.as_deref(), Some("absent"));
    assert_eq!(values.status, WindowStatus::Ok);
    assert_eq!(values.used_percent, None);
    assert_eq!(values.reset_at_ms, None);
    assert_eq!(values.source, LimitSource::ProviderApi);
    assert_eq!(values.source_detail.as_deref(), Some("/api/oauth/usage"));
    assert_eq!(values.observed_at_ms, NOW_MS);
}

/// Milestone AL50: a body with only `limits[]` (the `v2` variant) follows
/// signal (a) as stated. A `session` entry is 5-hour evidence (`present`);
/// without one the body yields no verdict, never `absent`, because the
/// absent case needs the weekly window `seven_day` yielded and such a body
/// has no `seven_day` (its `weekly` entry is a weekly window, but not
/// `seven_day`). The `v2` bodies are invented, shape only.
#[test]
fn test_al50_a_limits_only_body_never_reads_absent() {
    let entry = |kind: &str| {
        json!({"kind": kind, "group": kind, "percent": 20.0,
                                    "resets_at": "2026-10-30T09:00:00Z"})
    };
    let opus = json!({"kind": "weekly_scoped", "group": "weekly", "percent": 5.0,
                      "resets_at": null, "scope": {"model": {"display_name": "Opus"}}});
    // A `session` entry: present.
    let with_session = json!({"limits": [entry("session"), entry("weekly"), opus.clone()]});
    let read = windows(&with_session);
    assert_eq!(verdict(&read), Some("present"));
    assert!(read.iter().any(|window| window.window_kind == WindowKind::Rolling5h));
    // `weekly` and no `session`: no verdict, although the account-wide
    // weekly window is read.
    let weekly_only = json!({"limits": [entry("weekly"), opus.clone()]});
    let read = windows(&weekly_only);
    assert!(
        read.iter()
            .any(|window| window.window_kind == WindowKind::Weekly && window.scope.is_empty()),
        "the weekly entry is read: {read:#?}"
    );
    assert_eq!(verdict(&read), None, "never absent: {read:#?}");
    // An empty `limits[]`: no verdict and no window.
    let empty = windows(&json!({"limits": []}));
    assert!(empty.is_empty(), "{empty:#?}");
    // The AL48 fixtures keep their verdicts.
    assert_eq!(verdict(&windows(&verified_body())), Some("absent"));
    assert_eq!(verdict(&windows(&fixture())), Some("present"));
    let mut no_limits = verified_body();
    no_limits.as_object_mut().expect("an object").remove("limits");
    assert_eq!(verdict(&windows(&no_limits)), None);
}
