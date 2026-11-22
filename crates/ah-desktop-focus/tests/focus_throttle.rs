// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The focus throttle and the fail-soft result vocabulary
//! (Handling-AH-URL-Scheme.md, "Fail-soft" and "Security of surface links").
//!
//! Mocks, justified: the clock is an integer argument so the 2 s, 10 s and 60 s
//! windows can be crossed exactly; a real clock would make the boundaries
//! flaky. No window is raised here, so the throttle decides on the link alone.

use ah_desktop_focus::focus::{Admission, FocusOutcome, FocusThrottle};

#[test]
fn the_fail_soft_outcomes_have_the_spec_names() {
    let names: Vec<&str> = [
        FocusOutcome::Focused,
        FocusOutcome::AppActivated,
        FocusOutcome::NotFound,
        FocusOutcome::Refused,
        FocusOutcome::NoPermission,
        FocusOutcome::Unsupported,
        FocusOutcome::SkippedRateLimited,
    ]
    .iter()
    .map(|o| o.as_str())
    .collect();
    assert_eq!(
        names,
        vec![
            "focused",
            "app-activated",
            "not-found",
            "refused",
            "no-permission",
            "unsupported",
            "skipped-rate-limited",
        ]
    );
}

#[test]
fn every_failed_outcome_tells_the_user_why_and_names_the_remedy() {
    assert!(
        FocusOutcome::NoPermission
            .user_message()
            .contains("ah health fix-accessibility")
    );
    assert!(
        FocusOutcome::Unsupported
            .user_message()
            .contains("does not let applications raise")
    );
    for outcome in [
        FocusOutcome::AppActivated,
        FocusOutcome::NotFound,
        FocusOutcome::Refused,
        FocusOutcome::SkippedRateLimited,
    ] {
        assert!(
            !outcome.user_message().is_empty(),
            "{outcome:?} has a message"
        );
    }
    assert!(!FocusOutcome::Focused.is_failure());
    assert!(FocusOutcome::NotFound.is_failure());
}

#[test]
fn the_first_link_raises_and_an_identical_link_within_two_seconds_is_dropped() {
    let mut throttle = FocusThrottle::default();
    assert_eq!(throttle.admit(0, "task/a", true, false), Admission::Raise);
    assert_eq!(
        throttle.admit(1_000, "task/a", true, false),
        Admission::Duplicate
    );
}

#[test]
fn at_most_one_raise_per_ten_seconds_and_later_links_are_coalesced() {
    let mut throttle = FocusThrottle::default();
    assert_eq!(throttle.admit(0, "task/a", true, false), Admission::Raise);
    assert_eq!(
        throttle.admit(2_500, "task/b", true, false),
        Admission::RateLimited
    );
    assert_eq!(
        throttle.admit(9_999, "task/c", true, false),
        Admission::RateLimited
    );
    assert_eq!(
        throttle.admit(10_000, "task/d", true, false),
        Admission::Raise
    );
}

#[test]
fn after_three_raises_in_a_minute_the_fourth_defaults_to_no() {
    let mut throttle = FocusThrottle::default();
    assert_eq!(throttle.admit(0, "task/1", true, false), Admission::Raise);
    assert_eq!(
        throttle.admit(10_000, "task/2", true, false),
        Admission::Raise
    );
    assert_eq!(
        throttle.admit(20_000, "task/3", true, false),
        Admission::Raise
    );
    assert_eq!(
        throttle.admit(30_000, "task/4", true, false),
        Admission::RateLimited,
        "the user is asked and the default is no"
    );
}

#[test]
fn the_minute_window_slides_and_raising_resumes() {
    let mut throttle = FocusThrottle::default();
    assert_eq!(throttle.admit(0, "task/1", true, false), Admission::Raise);
    assert_eq!(
        throttle.admit(10_000, "task/2", true, false),
        Admission::Raise
    );
    assert_eq!(
        throttle.admit(20_000, "task/3", true, false),
        Admission::Raise
    );
    // The raise at 0 is more than 60 s old at 60 000 ms: two raises remain.
    assert_eq!(
        throttle.admit(60_000, "task/4", true, false),
        Admission::Raise
    );
}

#[test]
fn a_link_that_did_not_arrive_by_os_activation_is_delivered_without_a_raise() {
    let mut throttle = FocusThrottle::default();
    assert_eq!(
        throttle.admit(0, "task/a", false, false),
        Admission::NotByActivation
    );
    // It did not use up the raise, so the next activated link may raise.
    assert_eq!(throttle.admit(100, "task/b", true, false), Admission::Raise);
}

#[test]
fn no_raise_while_the_screen_is_locked() {
    let mut throttle = FocusThrottle::default();
    assert_eq!(
        throttle.admit(0, "task/a", true, true),
        Admission::ScreenLocked
    );
}

#[test]
fn a_flood_of_links_raises_at_most_three_times_in_a_minute() {
    // Security: a web page firing links in a loop cannot pull the window forward
    // more than three times in any sixty seconds.
    let mut throttle = FocusThrottle::default();
    let mut raises = Vec::new();
    for i in 0..600u64 {
        let now = i * 300;
        if throttle.admit(now, &format!("task/{i}"), true, false) == Admission::Raise {
            raises.push(now);
        }
    }
    for (index, at) in raises.iter().enumerate() {
        let in_window = raises.iter().filter(|t| **t <= *at && *at - **t < 60_000).count();
        assert!(
            in_window <= 3,
            "raise {index} at {at} ms: {in_window} raises in a minute"
        );
    }
    assert!(
        raises.len() >= 3,
        "the throttle still lets some links through"
    );
}
