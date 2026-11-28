// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Tests of the inbox stream's change detection (HHP-M3). The stream over a
//! real server is tested in `tests/inbox_events_stream.rs`.

use super::*;

fn seen(items: &[(&str, Option<(&str, u64)>)]) -> Seen {
    Seen {
        order: items.iter().map(|(id, _)| id.to_string()).collect(),
        claims: items
            .iter()
            .map(|(id, claim)| {
                (
                    id.to_string(),
                    claim.map(|(who, lapse)| (who.to_string(), lapse)),
                )
            })
            .collect(),
        next_change_at: None,
    }
}

#[test]
fn nothing_changed_sends_nothing() {
    let before = seen(&[("a@1", None), ("b@2", Some(("m", 10)))]);
    assert_eq!(diff(&before, &before.clone(), "e", 2), None);
}

#[test]
fn entered_left_and_claims_are_named() {
    let before = seen(&[("a@1", None), ("b@2", None), ("c@3", Some(("m", 10)))]);
    let after = seen(&[("a@1", Some(("m", 20))), ("c@3", None), ("d@4", None)]);
    let frame = diff(&before, &after, "e", 7).expect("a change");
    assert_eq!(frame.entered, vec!["d@4"]);
    assert_eq!(
        frame.left,
        vec!["b@2"],
        "an answered, dismissed or gone item leaves"
    );
    assert_eq!(
        frame.claims,
        vec!["a@1", "c@3"],
        "a claim taken and a claim released"
    );
    assert_eq!(
        frame.reasons,
        vec![
            InboxChangeReason::Entered,
            InboxChangeReason::Left,
            InboxChangeReason::Claim
        ]
    );
    assert_eq!((frame.epoch.as_str(), frame.seq), ("e", 7));
}

#[test]
fn a_new_wait_of_the_same_session_is_a_left_and_an_entered_item() {
    // The item id is the session and the start of its wait: an answered wait
    // followed by a new one is two items.
    let frame = diff(&seen(&[("s@1", None)]), &seen(&[("s@5", None)]), "e", 2).expect("a change");
    assert_eq!(
        (frame.left, frame.entered),
        (vec!["s@1".to_string()], vec!["s@5".to_string()])
    );
}

#[test]
fn an_order_change_or_a_new_next_change_is_a_rank_change() {
    let before = seen(&[("a@1", None), ("b@2", None)]);
    let after = seen(&[("b@2", None), ("a@1", None)]);
    let frame = diff(&before, &after, "e", 2).expect("a change");
    assert_eq!(frame.reasons, vec![InboxChangeReason::Rank]);

    // An item leaving does not by itself reorder the others.
    let frame = diff(
        &seen(&[("a@1", None), ("b@2", None), ("c@3", None)]),
        &seen(&[("a@1", None), ("c@3", None)]),
        "e",
        2,
    )
    .expect("a change");
    assert_eq!(frame.reasons, vec![InboxChangeReason::Left]);

    let mut later = before.clone();
    later.next_change_at = Some(Utc::now());
    let frame = diff(&before, &later, "e", 2).expect("a change");
    assert_eq!(frame.reasons, vec![InboxChangeReason::Rank]);
    assert_eq!(frame.next_change_at, later.next_change_at);
}
