// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Unit tests of the per-item Manager claims (`specs/Manager-Agent.md`
//! § The evaluation scheduler, "No double decisions"). Pure: every time is
//! given, nothing reads a clock, and nothing is mocked.
//!
//! @tag inbox-prioritization
//! @spec specs/Manager-Agent.md#the-evaluation-scheduler

use super::*;

const NOW: u64 = 1_800_000_000_000;
/// `manager.claim-lifetime`'s default, 10 minutes.
const LAPSE: u64 = 10 * 60_000;

/// The default lifetime is ten minutes (operator decision, 2026-11-11).
#[test]
fn test_the_default_claim_lifetime_is_ten_minutes() {
    assert_eq!(DEFAULT_CLAIM_LIFETIME, Duration::from_millis(LAPSE));
    assert_eq!(InboxClaims::default().lifetime(), DEFAULT_CLAIM_LIFETIME);
}

/// A configured lifetime is the one a claim lasts (`manager.claim-lifetime`,
/// operator decision, 2026-11-12).
#[test]
fn test_a_configured_lifetime_is_how_long_a_claim_lasts() {
    let claims = InboxClaims::with_lifetime(Duration::from_secs(90));
    let claim = claims.claim("item", "manager-a", NOW).expect("unclaimed");
    assert_eq!(claim.expires_at_ms, NOW + 90_000);
    assert!(claims.holder("item", NOW + 89_999).is_some());
    assert!(claims.holder("item", NOW + 90_000).is_none());
    assert!(claims.claim("item", "manager-b", NOW + 90_000).is_ok());
}

/// An unclaimed item is claimed; the same claimant renews it; another
/// claimant is refused with the live claim.
#[test]
fn test_a_claim_refuses_another_manager_and_renews_for_its_own() {
    let claims = InboxClaims::default();
    assert_eq!(
        claims.claim("item", "manager-a", NOW),
        Ok(InboxClaim {
            claimant: "manager-a".into(),
            taken_at_ms: NOW,
            expires_at_ms: NOW + LAPSE,
        })
    );
    assert_eq!(
        claims.claim("item", "manager-b", NOW + 1_000),
        Err(InboxClaim {
            claimant: "manager-a".into(),
            taken_at_ms: NOW,
            expires_at_ms: NOW + LAPSE,
        })
    );
    // Renewal moves the lapse, and keeps when the claim was taken.
    assert_eq!(
        claims
            .claim("item", "manager-a", NOW + 60_000)
            .map(|c| (c.taken_at_ms, c.expires_at_ms)),
        Ok((NOW, NOW + 60_000 + LAPSE))
    );
    // Another item is independent.
    assert!(claims.claim("other", "manager-b", NOW).is_ok());
}

/// A claim lapses 10 minutes after it was taken: another Manager may then
/// claim the item, and the holder is gone.
#[test]
fn test_a_claim_lapses_after_ten_minutes() {
    let claims = InboxClaims::default();
    claims.claim("item", "manager-a", NOW).expect("claimed");
    assert!(claims.holder("item", NOW + LAPSE - 1).is_some());
    assert!(claims.claim("item", "manager-b", NOW + LAPSE - 1).is_err());
    assert_eq!(claims.holder("item", NOW + LAPSE), None);
    assert_eq!(
        claims.claim("item", "manager-b", NOW + LAPSE).map(|c| c.claimant),
        Ok("manager-b".into())
    );
}

/// Only the claimant releases its claim: a Manager whose claim lapsed and
/// was taken over cannot release its successor's.
#[test]
fn test_only_the_claimant_releases_its_claim() {
    let claims = InboxClaims::default();
    claims.claim("item", "manager-a", NOW).expect("claimed");
    assert!(!claims.release("item", "manager-b"));
    assert!(claims.holder("item", NOW).is_some());
    assert!(claims.release("item", "manager-a"));
    assert_eq!(claims.holder("item", NOW), None);
    assert!(
        !claims.release("item", "manager-a"),
        "nothing left to release"
    );

    claims.claim("item", "manager-a", NOW).expect("claimed");
    claims
        .claim("item", "manager-b", NOW + LAPSE)
        .expect("the lapsed claim is taken over");
    assert!(!claims.release("item", "manager-a"));
    assert_eq!(
        claims.holder("item", NOW + LAPSE).map(|c| c.claimant),
        Some("manager-b".into())
    );
}

/// An item that left the inbox ends its claim, whoever holds it, and a
/// lapsed claim is pruned.
#[test]
fn test_an_item_leaving_the_inbox_ends_its_claim() {
    let claims = InboxClaims::default();
    claims.claim("answered", "manager-a", NOW).expect("claimed");
    claims.claim("waiting", "manager-a", NOW).expect("claimed");
    claims.claim("lapsing", "manager-a", NOW - LAPSE).expect("claimed");
    claims.end("answered");
    claims.prune_lapsed(NOW);
    assert_eq!(claims.holder("answered", NOW), None);
    assert!(claims.holder("waiting", NOW).is_some());
    // The answered item came back under its id: it is unclaimed.
    assert!(claims.claim("answered", "manager-b", NOW).is_ok());
    assert_eq!(
        claims.lock().get("lapsing"),
        None,
        "a lapsed claim is pruned"
    );
}

/// A hold on a session claims each of its items for the holder, including
/// one that only comes to exist after the hold: another Manager is refused
/// with the hold, and the holder claims freely. Other sessions' items are
/// untouched.
#[test]
fn test_a_session_hold_claims_its_items_present_and_future() {
    let claims = InboxClaims::default();
    claims.hold_session("spawned", "spawned", NOW).expect("unheld");
    let later_item = format!("spawned@{}", NOW + 5_000);
    let held = claims.claim(&later_item, "evaluation-scheduler", NOW + 6_000);
    assert_eq!(
        held.map_err(|claim| claim.claimant),
        Err("spawned".to_string()),
        "another Manager is refused an item of the held session"
    );
    assert_eq!(
        claims.holder(&later_item, NOW + 6_000).map(|claim| claim.claimant),
        Some("spawned".to_string())
    );
    assert!(claims.claim(&later_item, "spawned", NOW + 6_000).is_ok());
    assert!(claims.claim(&format!("other@{NOW}"), "evaluation-scheduler", NOW).is_ok());
    // A session whose id merely starts with the held one's is not held.
    assert!(claims.claim(&format!("spawned-2@{NOW}"), "evaluation-scheduler", NOW).is_ok());
}

/// A hold lapses like a claim, is released only by its holder, and is
/// pruned once lapsed.
#[test]
fn test_a_session_hold_lapses_and_is_released_by_its_holder() {
    let claims = InboxClaims::default();
    claims.hold_session("spawned", "spawned", NOW).expect("unheld");
    let item = format!("spawned@{NOW}");
    assert!(!claims.release_session("spawned", "evaluation-scheduler"));
    assert!(claims.claim(&item, "evaluation-scheduler", NOW + 1).is_err());
    assert!(claims.release_session("spawned", "spawned"));
    assert!(claims.claim(&item, "evaluation-scheduler", NOW + 2).is_ok());

    claims.hold_session("lapsing", "lapsing", NOW - LAPSE).expect("unheld");
    assert!(claims.claim(&format!("lapsing@{NOW}"), "evaluation-scheduler", NOW).is_ok());
    claims.prune_lapsed(NOW);
    assert_eq!(
        claims.lock().get("lapsing@"),
        None,
        "a lapsed hold is pruned"
    );
}

fn delivered_answer(
    item: &str,
    operation: &str,
) -> ah_rest_api_contract::ManagerDecisionDeliveryResponse {
    ah_rest_api_contract::ManagerDecisionDeliveryResponse {
        session_id: "s".into(),
        item_id: item.into(),
        operation_id: operation.into(),
        outcome: ah_rest_api_contract::ManagerDecisionOutcome::Delivered,
        reason: None,
    }
}

/// FM25 S3 (`specs/REST-Service/API.md` § Deliver a Manager decision, "At
/// most once" and "An item already answered"). A retry of a delivered
/// decision by its claimant is answered as it was; once an item is answered,
/// every further decision for it is refused, under any operation id and for
/// any claimant (the same operation id from another claimant included),
/// until the item leaves the inbox. A delivery that ended without
/// delivering frees the item; one in progress holds it.
#[test]
fn test_an_answered_item_refuses_every_further_decision_until_it_leaves() {
    let claims = InboxClaims::default();
    let ledger = claims.decisions();
    let item = format!("s@{NOW}");
    let first = DecisionFor {
        session_id: "s",
        operation_id: "op-1",
        item_id: &item,
        request_id: Some("toolu_1"),
        claimant: "evaluation-scheduler:a",
    };
    assert_eq!(ledger.begin(&first), DecisionBegun::Fresh);
    let second = DecisionFor {
        operation_id: "op-2",
        claimant: "evaluation-scheduler:b",
        ..first
    };
    assert_eq!(
        ledger.begin(&second),
        DecisionBegun::ItemInFlight,
        "a delivery in progress holds the item"
    );
    ledger.delivered(&first, delivered_answer(&item, "op-1"));
    assert!(ledger.answered(&item, Some("toolu_1")));

    assert_eq!(
        ledger.begin(&first),
        DecisionBegun::Delivered(delivered_answer(&item, "op-1")),
        "the claimant's retry is answered as it was"
    );
    assert_eq!(ledger.begin(&second), DecisionBegun::Answered);
    let same_operation_other_claimant = DecisionFor {
        claimant: "evaluation-scheduler:b",
        ..first
    };
    assert_eq!(
        ledger.begin(&same_operation_other_claimant),
        DecisionBegun::Answered
    );
    let another_request = DecisionFor {
        operation_id: "op-3",
        request_id: Some("toolu_2"),
        ..second
    };
    assert_eq!(
        ledger.begin(&another_request),
        DecisionBegun::Fresh,
        "another wait of the session is another item"
    );
    ledger.abandon(&another_request);
    assert!(
        !ledger.answered(&item, Some("toolu_2")),
        "abandoned, it frees the item"
    );

    claims.end(&item);
    assert!(
        !ledger.answered(&item, Some("toolu_1")),
        "the item left the inbox"
    );
    assert_eq!(ledger.begin(&second), DecisionBegun::Fresh);
}

/// B35 (decided 2026-11-26 by operator, relayed by fm-mgr): the user's send
/// wins. It ends every Manager's claim on the session's items, signals the
/// session's evaluations to end, and refuses a Manager's claim for one claim
/// lifetime, naming the operator; a Manager session's hold of its own
/// session stands. A send that failed gives the items back.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/Manager-Agent.md#the-evaluation-scheduler
#[test]
fn the_users_send_ends_the_managers_claims_and_holds_the_items_for_a_lifetime() {
    let claims = InboxClaims::default();
    let mut cancelled = claims.cancellations();
    claims.claim("s@1", "evaluation-scheduler:a", NOW).expect("claimed");
    claims.claim("other@1", "evaluation-scheduler:a", NOW).expect("claimed");
    claims.hold_session("s", "s", NOW).expect("held");

    let ended = claims.operator_answers("s", NOW + 1_000);
    assert_eq!(
        ended.iter().map(|claim| claim.claimant.as_str()).collect::<Vec<_>>(),
        ["evaluation-scheduler:a"],
        "the Manager's claim on the item ends, the session's own hold stands"
    );
    assert_eq!(
        cancelled.try_recv().as_deref(),
        Ok("s"),
        "the session's evaluations end"
    );
    let refused = claims.claim("s@1", "evaluation-scheduler:a", NOW + 2_000);
    assert_eq!(
        refused.as_ref().map_err(|held| held.claimant.as_str()),
        Err(OPERATOR_CLAIMANT),
        "a Manager is refused, naming the operator"
    );
    assert_eq!(
        claims.holder("s@2", NOW + 2_000).map(|claim| claim.claimant),
        Some(OPERATOR_CLAIMANT.to_string()),
        "every item of the session"
    );
    assert!(
        claims.claim("other@1", "evaluation-scheduler:a", NOW + 2_000).is_ok(),
        "another session's item is untouched"
    );
    assert!(
        claims.claim("s@1", "evaluation-scheduler:a", NOW + 1_000 + LAPSE).is_ok(),
        "after one claim lifetime a Manager may claim it again"
    );

    let withdrawn = InboxClaims::default();
    withdrawn.operator_answers("s", NOW);
    withdrawn.operator_withdraws("s");
    assert!(
        withdrawn.claim("s@1", "m", NOW + 1).is_ok(),
        "a failed send gives it back"
    );
}

/// B35: the stop action ends the Manager's claim on one item and keeps the
/// item for the operator until its wait ends, past any claim lifetime; the
/// item's end frees the id.
///
/// @tag inbox-prioritization
/// @tag unit
/// @spec specs/REST-Service/API.md#stop-the-managers-activity-on-an-item
#[test]
fn a_stop_keeps_the_item_for_the_operator_until_its_wait_ends() {
    let claims = InboxClaims::default();
    let mut cancelled = claims.cancellations();
    claims.claim("s@1", "evaluation-scheduler:a", NOW).expect("claimed");
    let ended = claims.stop_manager("s@1", NOW + 1_000).expect("a Manager held it");
    assert_eq!(ended.claimant, "evaluation-scheduler:a");
    assert_eq!(cancelled.try_recv().as_deref(), Ok("s"));
    assert_eq!(
        claims.stop_manager("s@1", NOW + 2_000),
        None,
        "nothing left to end"
    );
    let held = claims.holder("s@1", NOW + 100 * LAPSE).expect("held");
    assert_eq!(held.claimant, OPERATOR_CLAIMANT);
    assert_eq!(held.taken_at_ms, NOW + 1_000);
    claims.prune_lapsed(NOW + 100 * LAPSE);
    assert!(
        claims.claim("s@1", "evaluation-scheduler:a", NOW + 100 * LAPSE).is_err(),
        "still the operator's"
    );
    assert!(
        claims.claim("s@2", "evaluation-scheduler:a", NOW).is_ok(),
        "only that item"
    );
    claims.end("s@1");
    assert!(claims.claim("s@1", "evaluation-scheduler:a", NOW + 100 * LAPSE).is_ok());
}
