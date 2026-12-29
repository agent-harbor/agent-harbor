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
        tags: Default::default(),
    }
}

/// `seen` with `tags` on the items named.
fn tagged(mut seen: Seen, tags: &[(&str, &[&str])]) -> Seen {
    for (id, list) in tags {
        seen.tags.insert(
            id.to_string(),
            list.iter().map(|tag| tag.to_string()).collect(),
        );
    }
    seen
}

#[test]
fn a_tag_change_on_a_listed_item_is_a_rank_frame() {
    // AFB-REQ8 / WINBOX-REQ4: an agent re-tags a waiting question; the open
    // inbox page must re-read it, though nothing entered, left or moved.
    let before = tagged(seen(&[("a@1", None), ("b@2", None)]), &[("a@1", &["bios"])]);
    let added = tagged(before.clone(), &[("a@1", &["bios", "release-gate"])]);
    let frame = diff(&before, &added, "e", 3).expect("a tag change is a change");
    assert_eq!(frame.reasons, vec![InboxChangeReason::Rank]);
    assert!(frame.entered.is_empty() && frame.left.is_empty() && frame.claims.is_empty());

    // Tags appearing on an untagged item, and all of them removed.
    let first = tagged(before.clone(), &[("b@2", &["bios"])]);
    assert!(diff(&before, &first, "e", 4).is_some());
    let mut cleared = before.clone();
    cleared.tags.clear();
    assert_eq!(
        diff(&before, &cleared, "e", 5).expect("removing tags is a change").reasons,
        vec![InboxChangeReason::Rank]
    );

    // Negative control: the same tags, re-read, send nothing.
    assert_eq!(diff(&before, &before.clone(), "e", 6), None);
    // An item that enters with tags is an `entered` frame, not also `rank`.
    let entering = tagged(
        seen(&[("a@1", None), ("b@2", None), ("c@3", None)]),
        &[("a@1", &["bios"]), ("c@3", &["x"])],
    );
    assert_eq!(
        diff(&before, &entering, "e", 7).expect("an entry").reasons,
        vec![InboxChangeReason::Entered]
    );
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
